use catplay_tokio::TcpHelper;
use catplay_util::{AsyncShutdown, Deadline, EventReconciler, EventSleeper, mpsc, spawn_fork};
use futures::{FutureExt, StreamExt};
use log::{debug, info};
use std::time::{Duration, Instant};

use crate::{
    audio::{AudioPlayerBox, AudioRecorderBox, codec::AudioEncoder},
    carplay_tx::{
        AirPlayTransmitterBootstrap, AirPlayTransmitterBootstrapError, AirPlayTransmitterBootstrapSession, AirPlayTransmitterSessionError,
        StreamState, TeardownGuard, transmitter::AirPlayTransmitterBootstrapStreams,
    },
    cipher::AirPlayStreamEncryption,
    events::CommandPending,
    msg::{AudioFormat, AudioType, Command, Setup, StreamDescriptionAudio, StreamDescriptionScreen, StreamType},
    rtp::RtpReceiver,
    rtsp_frame::{RtspError, RtspFuture, RtspResult},
    screen::tx::{ScreenTransmitProxy, ScreenTransmitSession},
};

#[derive(EventSleeper, EventReconciler, AsyncShutdown)]
#[reconcile_error(AirPlayTransmitterSessionError)]
#[reconcile_func(reconcile)]
pub struct AirPlayTransmitterImpl {
    #[sleep]
    #[reconcile]
    #[shutdown]
    streams: AirPlayTransmitterBootstrapStreams,
    #[sleep]
    #[reconcile]
    #[shutdown]
    media: MediaStreams,

    #[sleep]
    teardown_queue: mpsc::UnboundedReceiver<StreamType>,
    teardown_queue_tx: mpsc::UnboundedSender<StreamType>,
    teardown_error: Option<RtspError>,

    last_feedback: Instant,
    #[sleep]
    next_feedback: Deadline,
}

#[derive(EventSleeper, EventReconciler, AsyncShutdown)]
#[reconcile_error(AirPlayTransmitterSessionError)]
struct MediaStreams {
    command_pending: Option<CommandPending>,

    #[sleep]
    #[reconcile(|err| AirPlayTransmitterSessionError::StreamDisconnected(self.screen.stream_type(), err))]
    #[shutdown]
    screen: StreamState<TcpHelper<ScreenTransmitSession>>,
    #[sleep]
    #[reconcile(|err| AirPlayTransmitterSessionError::StreamDisconnected(self.alt_screen.stream_type(), err))]
    #[shutdown]
    alt_screen: StreamState<TcpHelper<ScreenTransmitSession>>,

    #[sleep]
    #[reconcile(|err| AirPlayTransmitterSessionError::StreamDisconnected(self.main_audio.stream_type(), err))]
    #[shutdown]
    main_audio: StreamState<RtpReceiver>,
    #[sleep]
    #[reconcile(|err| AirPlayTransmitterSessionError::StreamDisconnected(self.alt_audio.stream_type(), err))]
    #[shutdown]
    alt_audio: StreamState<RtpReceiver>,
}

impl MediaStreams {
    fn is_idle(&self) -> bool {
        !self.main_audio.is_connected() && !self.alt_audio.is_connected() && !self.screen.is_connected() && !self.alt_screen.is_connected()
    }
}

impl Default for MediaStreams {
    fn default() -> Self {
        Self {
            command_pending: Default::default(),
            main_audio: StreamState::new(StreamType::MainAudio),
            alt_audio: StreamState::new(StreamType::AltAudio),
            screen: StreamState::new(StreamType::Screen),
            alt_screen: StreamState::new(StreamType::AltScreen),
        }
    }
}

impl AirPlayTransmitterImpl {
    const TCP_CONN_TIMEOUT_SCREEN: Duration = Duration::from_millis(2000);
    const ACTIVE_FEEDBACK_INTERVAL: Duration = Duration::from_secs(1);
    const IDLE_FEEDBACK_INTERVAL: Duration = Duration::from_secs(10);

    pub fn new(streams: AirPlayTransmitterBootstrapStreams) -> Self {
        let (teardown_queue_tx, teardown_queue) = mpsc::unbounded();

        let now = Instant::now();
        let next_feedback = if streams.keep_alive.is_some() {
            Deadline::Never
        } else {
            Deadline::SleepUntil(now + Self::IDLE_FEEDBACK_INTERVAL)
        };
        Self {
            streams,
            media: MediaStreams::default(),
            teardown_queue,
            teardown_queue_tx,
            teardown_error: Default::default(),
            last_feedback: now,
            next_feedback,
        }
    }

    pub async fn connect(bootstrap: AirPlayTransmitterBootstrap) -> Result<Self, AirPlayTransmitterBootstrapError> {
        let b = AirPlayTransmitterBootstrapSession::connect(bootstrap).await?;
        Ok(Self::new(b))
    }

    pub fn raw_streams(&mut self) -> &mut AirPlayTransmitterBootstrapStreams {
        &mut self.streams
    }

    pub fn pop_command(&mut self) -> Option<CommandPending> {
        self.media.command_pending.take()
    }

    pub async fn drain_teardown_queue(&mut self) -> RtspResult<()> {
        // This method is cancel-safe
        let media = &mut self.media;

        loop {
            let client = self.streams.client.clone().unwrap();

            while let Some(stream_type) = self.teardown_queue.next().now_or_never().flatten() {
                debug!("Received from TEARDOWN queue: {stream_type:?}");
                if let Some(stream) = Self::find_audio_stream(media, stream_type) {
                    stream.teardown_audio(client.clone(), false);
                } else if let Some(stream) = Self::find_screen_stream(media, stream_type) {
                    stream.teardown_screen(client.clone(), true);
                } else {
                    debug!("Unknown stream? {stream_type:?}");
                }
            }

            let mut drained = false;

            if let Some(result) = media.main_audio.drain_teardown().await {
                result?;
                drained = true;
            }
            if let Some(result) = media.alt_audio.drain_teardown().await {
                result?;
                drained = true;
            }
            if let Some(result) = media.screen.drain_teardown().await {
                result?;
                drained = true;
            }
            if let Some(result) = media.alt_screen.drain_teardown().await {
                result?;
                drained = true;
            }

            if !drained {
                return Ok(());
            }
        }
    }

    pub async fn is_idle(&mut self) -> bool {
        self.media.is_idle()
    }

    fn find_audio_stream(s: &mut MediaStreams, stream_type: StreamType) -> Option<&mut StreamState<RtpReceiver>> {
        Some(match stream_type {
            StreamType::MainAudio | StreamType::MainHighAudio => &mut s.main_audio,
            StreamType::AltAudio => &mut s.alt_audio,
            _ => return None,
        })
    }

    fn find_screen_stream(s: &mut MediaStreams, stream_type: StreamType) -> Option<&mut StreamState<TcpHelper<ScreenTransmitSession>>> {
        Some(match stream_type {
            StreamType::Screen => &mut s.screen,
            StreamType::AltScreen => &mut s.alt_screen,
            _ => return None,
        })
    }

    pub fn command(&mut self, cmd: &Command, timeout: Duration) -> RtspResult<RtspFuture> {
        let client = self.streams.client.as_ref().unwrap();
        client.with_timeout(timeout).command_unchecked(cmd)
    }

    pub async fn do_record(&mut self) -> RtspResult<()> {
        let client = self.streams.client.as_ref().unwrap();
        client.record().await
    }

    pub async fn do_setup_audio(
        &mut self,
        mut latency: Duration,
        stream_type: StreamType,
        audio_format: AudioFormat,
        audio_type: AudioType,
        // Player (optional)
        player: Option<AudioPlayerBox<i16>>,
        // Recorder (required)
        recorder: AudioRecorderBox<i16>,
    ) -> RtspResult<TeardownGuard<StreamType>> {
        // Sanity: clamp to 32..2000ms to prevent insane memory allocations
        latency = latency.clamp(Duration::from_millis(32), Duration::from_millis(2000));

        let stream = Self::find_audio_stream(&mut self.media, stream_type).ok_or(RtspError::ProtocolViolationGeneric)?;
        match stream {
            StreamState::Unconnected { .. } => {}
            StreamState::Stream { stream_type, .. } => return Err(RtspError::StreamConflict(*stream_type)),
            StreamState::Teardown { .. } => {
                if let Some(Err(err)) = stream.drain_teardown().await {
                    return Err(err);
                }
            }
        }

        let id = match self.streams.cipher {
            AirPlayStreamEncryption::ChaCha { .. } => rand::random::<u64>().saturating_add(1),
            _ => 0,
        };
        let client = self.streams.client.as_ref().ok_or(RtspError::Unknown)?;

        let mut desc = StreamDescriptionAudio::new(
            id,
            latency,
            stream_type,
            audio_format,
            audio_type,
            None,
            None,
            player.is_some(),
            false,
            true,
        );

        let encoder = RtpReceiver::init_codec_record(&desc)?;
        let _sample_rate = encoder.output_type().sample_rate;

        let mut player_pair = None;
        if let Some(player) = player {
            let decoder = RtpReceiver::init_codec(&desc)?;
            player_pair.replace((decoder, player));
        }

        let mut rtp = RtpReceiver::new_tx(
            self.streams.bind_ip,
            self.streams.peer_ip,
            self.streams.cipher,
            &mut desc,
            player_pair,
        )
        .unwrap();
        let setup = Setup::new(&[desc.into()]);

        let guard = Self::create_guard(stream_type, stream_type, self.teardown_queue_tx.clone());

        info!("Audio setup request to send: {setup:?}");

        let resp = client.setup(setup).await?;
        let resp = resp
            .streams
            .first()
            .ok_or(RtspError::ProtocolViolationGeneric)?;
        if resp.stream_type != stream_type {
            return Err(RtspError::ProtocolViolationGeneric);
        }

        info!("Audio setup response received: {resp:?}");
        // self.feedback_drift.register_stream(resp.stream_connection_id, stream_type, sample_rate);

        rtp.finish_tx(
            self.streams.bind_ip,
            self.streams.peer_ip,
            self.streams.cipher,
            resp,
            (encoder, recorder),
        )?;

        stream.connect(rtp, latency);
        self.schedule_active_feedback();
        Ok(guard)
    }

    fn create_guard<T>(stream: T, stream_type: StreamType, teardown_queue: mpsc::UnboundedSender<StreamType>) -> TeardownGuard<T> {
        TeardownGuard::new(stream, move || {
            debug!("TeardownGuard dropped at {stream_type:?}");
            debug!("Adding TEARDOWN to queue: {stream_type:?}");
            if teardown_queue.unbounded_send(stream_type).is_err() {
                debug!("Failed to add TEARDOWN to queue: {stream_type:?}");
            }
        })
    }

    /// Setup a screen stream of type `Screen` or `AltScreen`.
    ///
    /// The `Screen` stream always targets the first display. The `AltScreen` stream targets the display with the given `uuid`, or the
    /// second display if no `uuid` is given.
    pub async fn do_setup_video(
        &mut self,
        stream_type: StreamType,
        latency: Duration,
        uuid: Option<String>,
    ) -> RtspResult<TeardownGuard<ScreenTransmitProxy>> {
        self.drain_teardown_queue().await?;

        loop {
            let stream =
                Self::find_screen_stream(&mut self.media, stream_type).ok_or(RtspError::ProtocolViolation("not a screen stream type"))?;

            match &mut *stream {
                StreamState::Unconnected { .. } => break,
                StreamState::Stream { .. } => {
                    let client = self
                        .streams
                        .client
                        .as_ref()
                        .ok_or(RtspError::ProtocolViolation("client missing"))?;
                    stream.teardown_screen(client.clone(), true);
                }
                StreamState::Teardown { .. } => {
                    if let Some(result) = stream.drain_teardown().await {
                        result?;
                    }
                }
            }
        }

        let info = self
            .streams
            .info
            .as_ref()
            .ok_or(RtspError::ProtocolViolation("missing info"))?;
        let display = match (stream_type, uuid.as_deref()) {
            (StreamType::AltScreen, Some(uuid)) => info.displays.iter().find(|display| display.uuid == uuid),
            (StreamType::AltScreen, None) => info.displays.get(1),
            _ => info.displays.first(),
        }
        .ok_or(RtspError::ProtocolViolation("missing display"))?;
        let media_clock = self
            .streams
            .media_clock
            .as_ref()
            .ok_or(RtspError::ProtocolViolation("missing clock"))?;
        let client = self
            .streams
            .client
            .as_ref()
            .ok_or(RtspError::ProtocolViolation("client missing"))?;
        let id = rand::random::<u64>().saturating_add(1);

        let (session, sink) = ScreenTransmitSession::new(
            self.streams.cipher,
            id,
            media_clock.boxed(),
            ScreenTransmitSession::DEFAULT_MAX_PENDING_FRAMES,
            ScreenTransmitSession::DEFAULT_KEEP_ALIVE,
            info.keep_alive_send_stats_as_body,
            latency,
        );

        let display_uuid = display.uuid.clone();
        let setup = Setup::new(&[StreamDescriptionScreen::new(id, stream_type, latency, &display_uuid).into()]);
        let guard = Self::create_guard(sink, stream_type, self.teardown_queue_tx.clone());

        info!("Sending screen SETUP: {setup:?}");
        let resp = client.setup(setup).await?;
        let resp = resp
            .streams
            .first()
            .ok_or(RtspError::ProtocolViolation("invalid SETUP response"))?;
        if resp.stream_type != stream_type {
            return Err(RtspError::ProtocolViolation("invalid SETUP response #2"));
        }
        info!("Screen setup response received: {resp:?}");

        let mut video_ip = self.streams.peer_ip;
        video_ip.set_port(resp.data_port);

        // TODO: await connection and reconcile it with media stream state lifecycle.
        let socket = spawn_fork("screen_tx", move || TcpHelper::connect_timeout(video_ip, Self::TCP_CONN_TIMEOUT_SCREEN, session))?;
        Self::find_screen_stream(&mut self.media, stream_type)
            .ok_or(RtspError::ProtocolViolation("not a screen stream type"))?
            .connect_with_uuid(socket, latency, display_uuid);
        self.schedule_active_feedback();

        Ok(guard)
    }

    fn schedule_active_feedback(&mut self) {
        self.next_feedback = Deadline::SleepUntil(self.last_feedback + Self::ACTIVE_FEEDBACK_INTERVAL);
    }

    fn feedback_due(&mut self, now: Instant) -> bool {
        let interval = if !self.media.is_idle() {
            Self::ACTIVE_FEEDBACK_INTERVAL
        } else if self.streams.keep_alive.is_some() {
            self.next_feedback = Deadline::Never;
            return false;
        } else {
            Self::IDLE_FEEDBACK_INTERVAL
        };
        let due = now >= self.last_feedback + interval;
        if due {
            self.last_feedback = now;
        }
        self.next_feedback = Deadline::SleepUntil(self.last_feedback + interval);
        due
    }

    fn send_feedback(&mut self) {
        if self.feedback_due(Instant::now()) {
            debug!("Sending /feedback");
            self.streams.client.as_ref().unwrap().feedback_throwaway();
        }
    }

    async fn reconcile(&mut self) -> Result<(), AirPlayTransmitterSessionError> {
        if let Some(err) = self.teardown_error.as_ref() {
            return Err(AirPlayTransmitterSessionError::Teardown(err.clone()));
        }

        if let Some(Err(err)) = self.drain_teardown_queue().now_or_never() {
            self.teardown_error.replace(err.clone());
            return Err(AirPlayTransmitterSessionError::Teardown(err));
        }

        self.send_feedback();

        // Only consume one command per reconcile() to ensure fairness
        if self.media.command_pending.is_none()
            && let Some(cmd) = self.streams.cmd_drain.as_mut().unwrap().pop()
        {
            debug!("Saving command for pickup: {cmd:?}");
            self.media.command_pending.replace(cmd);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn feedback_deadline_tracks_stream_activity() {
        for keep_alive_low_power in [false, true] {
            let streams = AirPlayTransmitterBootstrapStreams {
                info: Some(crate::msg::InfoMessageResponse {
                    keep_alive_low_power,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut tx = AirPlayTransmitterImpl::new(streams);
            let addr = "127.0.0.1:0".parse().unwrap();
            let audio = RtpReceiver::new_tx(addr, addr, AirPlayStreamEncryption::Unconfigured, &mut Default::default(), None).unwrap();

            let start = tx.last_feedback;
            tx.media.alt_audio.connect(audio, Duration::ZERO);
            assert!(tx.feedback_due(start + Duration::from_secs(1)));

            let (audio, latency, _) = tx.media.alt_audio.take().unwrap();
            for seconds in [11, 21, 31, 41] {
                let due = start + Duration::from_secs(seconds);
                assert!(!tx.feedback_due(due - Duration::from_millis(1)));
                assert!(matches!(tx.next_feedback, Deadline::SleepUntil(next) if next == due));
                assert!(tx.feedback_due(due));
            }

            tx.media.alt_audio.connect(audio, latency);
            assert!(tx.feedback_due(start + Duration::from_secs(42)));
            assert!(matches!(tx.next_feedback, Deadline::SleepUntil(next) if next == start + Duration::from_secs(43)));
            assert!(!tx.feedback_due(start + Duration::from_secs(42)));
        }
    }

    #[tokio::test]
    async fn udp_keep_alive_suppresses_feedback_only_while_idle() {
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = peer.local_addr().unwrap();
        for keep_alive_low_power in [false, true] {
            let (udp, _, _) = catplay_tokio::UdpHelper::connect(addr, crate::keep_alive::KeepAliveClient::new()).unwrap();
            let streams = AirPlayTransmitterBootstrapStreams {
                keep_alive: Some(udp),
                info: Some(crate::msg::InfoMessageResponse {
                    keep_alive_low_power,
                    ..Default::default()
                }),
                ..Default::default()
            };
            let mut tx = AirPlayTransmitterImpl::new(streams);
            let active = tx.last_feedback + Duration::from_secs(60);
            assert!(matches!(tx.next_feedback, Deadline::Never));
            assert!(!tx.feedback_due(active));

            let audio = || RtpReceiver::new_tx(addr, addr, AirPlayStreamEncryption::Unconfigured, &mut Default::default(), None).unwrap();
            tx.media.main_audio.connect(audio(), Duration::ZERO);
            tx.schedule_active_feedback();
            assert!(matches!(tx.next_feedback, Deadline::SleepUntil(_)));
            assert!(tx.feedback_due(active));

            tx.media.alt_audio.connect(audio(), Duration::ZERO);
            tx.schedule_active_feedback();
            tx.media.main_audio.take().unwrap();
            assert!(!tx.feedback_due(active + Duration::from_millis(999)));
            assert!(tx.feedback_due(active + Duration::from_secs(1)));

            let (stream, latency, _) = tx.media.alt_audio.take().unwrap();
            assert!(!tx.feedback_due(active + Duration::from_secs(2)));
            assert!(matches!(tx.next_feedback, Deadline::Never));

            tx.media.alt_audio.connect(stream, latency);
            tx.schedule_active_feedback();
            assert!(tx.feedback_due(active + Duration::from_secs(3)));
        }
    }
}
