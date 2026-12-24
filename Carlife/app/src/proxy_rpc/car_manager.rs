//! Binds incoming iPhones to one OpenLife head unit session.
use super::{car_to_iphone::Input, metadata::Metadata};
use crate::{AppResult, config::Config, monitor::Monitor, web::DiagnosticAction};
use crate::{audio::AudioArbiter, carlife_output::session::Host};
use crate::{
    connection_ui::{ConnectionUi, UiState, VideoSource, state_label},
    pairing::Pairing,
};
use catplay_carplay::{carplay_rx::sink::AirPlayServerShared, rtsp_frame::RtspError};
use openlife_md::{
    HostCommand, SessionHandle,
    outlet::{Outlet, Sink},
};
use serde_json::json;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch};

pub(crate) struct Inner {
    diagnostics: std::sync::OnceLock<Arc<crate::diagnostics::Diagnostics>>,
    pub(crate) trace: openlife_trace::Diagnostics,
    arbiter: AudioArbiter,
    config: Config,
    pub(crate) next_call: watch::Sender<crate::config::TelephonyMode>,
    renderer: Option<crate::connection_ui::RenderFrame>,
    pub(crate) outlet: Arc<Outlet>,
    pub(super) sink: Arc<Sink>,
    pub(crate) session: Mutex<Option<SessionHandle>>,
    control: Mutex<Option<(Control, catplay_util::AbortOnDropHandle<()>)>>,
    pub(super) idr_requested: AtomicBool,
    start: Instant,
    pub(crate) ready: AtomicBool,
    pub(crate) video_ready: AtomicBool,
    pub(crate) video_enabled: AtomicBool,
    pub(super) video_frames: AtomicU64,
    pub(super) video_bytes: AtomicU64,
    pub(super) video_rejected: AtomicU64,
    pub(super) video_source: Mutex<VideoSource>,
    pub(crate) input: Input,
    pub(super) pairing: Pairing,
    pub(crate) diagnostic_navigation_until_ms: AtomicU64,
    pub(crate) tbt_subscribed: AtomicBool,
    assistant_mode: std::sync::atomic::AtomicU8,
    pub(super) metadata: Mutex<Metadata>,
    main_audio_recovery: Mutex<Option<(u64, Option<Arc<AtomicBool>>, catplay_util::AbortOnDropHandle<()>)>>,
}
fn default_assistant_mode(channel: crate::config::SiriReplyChannel) -> openlife_md::AssistantMode {
    match channel {
        crate::config::SiriReplyChannel::Auto | crate::config::SiriReplyChannel::Ch4 => openlife_md::AssistantMode::TtsHalfDuplex,
        crate::config::SiriReplyChannel::Ch5 => openlife_md::AssistantMode::VrHalfDuplex,
        crate::config::SiriReplyChannel::Ch5Duplex => openlife_md::AssistantMode::VrFullDuplex,
    }
}

fn assistant_mode_code(mode: openlife_md::AssistantMode) -> u8 {
    match mode {
        openlife_md::AssistantMode::TtsHalfDuplex => 0,
        openlife_md::AssistantMode::VrHalfDuplex => 1,
        openlife_md::AssistantMode::VrFullDuplex => 2,
    }
}

#[derive(Clone)]
pub(crate) struct CarManager(pub(crate) Arc<Inner>);
impl CarManager {
    pub(crate) fn bind_diagnostics(&self, diagnostics: Arc<crate::diagnostics::Diagnostics>) {
        self.0.diagnostics.get_or_init(|| diagnostics);
    }
    pub(crate) fn trace_diagnostics(&self) -> Option<&Arc<crate::diagnostics::Diagnostics>> {
        self.0.diagnostics.get()
    }
    pub(crate) fn timeline(&self, direction: &'static str, event: &'static str, fields: impl FnOnce() -> serde_json::Value) {
        if let Some(d) = self.trace_diagnostics() {
            d.timeline(direction, event, fields);
        }
    }
    pub fn new(config: Config) -> Self {
        let outlet = Arc::new(Outlet::new());
        let assistant_mode = default_assistant_mode(config.siri_reply_channel);
        Self(Arc::new(Inner {
            diagnostics: Default::default(),
            trace: openlife_trace::Diagnostics::new(openlife_trace::Role::Md),
            arbiter: AudioArbiter::new(&config),
            sink: outlet.sink(),
            outlet,
            session: Mutex::default(),
            control: Mutex::default(),
            idr_requested: AtomicBool::new(false),
            renderer: None,
            next_call: watch::Sender::new(config.telephony_mode),
            config,
            start: Instant::now(),
            ready: AtomicBool::new(false),
            video_ready: AtomicBool::new(false),
            video_enabled: AtomicBool::new(false),
            video_frames: AtomicU64::new(0),
            video_bytes: AtomicU64::new(0),
            video_rejected: AtomicU64::new(0),
            video_source: Mutex::new(VideoSource::default()),
            input: Input::default(),
            pairing: Pairing::default(),
            diagnostic_navigation_until_ms: AtomicU64::new(0),
            tbt_subscribed: AtomicBool::new(false),
            assistant_mode: std::sync::atomic::AtomicU8::new(assistant_mode_code(assistant_mode)),
            metadata: Mutex::default(),
            main_audio_recovery: Mutex::default(),
        }))
    }
    pub(crate) fn arbiter(&self) -> &AudioArbiter {
        &self.0.arbiter
    }
    pub(crate) fn sink(&self) -> &Arc<Sink> {
        &self.0.sink
    }
    pub(crate) fn session(&self) -> Option<SessionHandle> {
        self.0
            .session
            .lock()
            .expect("session mutex poisoned")
            .clone()
    }
    pub fn with_renderer(config: Config, renderer: crate::connection_ui::RenderFrame) -> Self {
        let mut link = Self::new(config);
        Arc::get_mut(&mut link.0)
            .expect("new unshared link")
            .renderer = Some(renderer);
        link
    }
    pub fn config(&self) -> &Config {
        &self.0.config
    }
    pub(crate) fn assistant_mode(&self) -> openlife_md::AssistantMode {
        match self.0.assistant_mode.load(Ordering::Acquire) {
            1 => openlife_md::AssistantMode::VrHalfDuplex,
            2 => openlife_md::AssistantMode::VrFullDuplex,
            _ => openlife_md::AssistantMode::TtsHalfDuplex,
        }
    }
    pub(crate) fn set_channel_assistant_mode(&self, mode: openlife_md::AssistantMode) {
        if self.config().siri_reply_channel == crate::config::SiriReplyChannel::Auto {
            self.0
                .assistant_mode
                .store(assistant_mode_code(mode), Ordering::Release);
        }
    }
    pub(crate) fn send_command(&self, command: HostCommand) -> AppResult<()> {
        let trace = match &command {
            HostCommand::Assistant(openlife_md::AssistantCommand::Data { .. }) => None,
            HostCommand::Assistant(intent)
                if self
                    .trace_diagnostics()
                    .is_some_and(|d| d.timeline_enabled()) =>
            {
                Some(format!("{intent:?}"))
            }
            _ => None,
        };
        let result = self
            .0
            .session
            .lock()
            .expect("session mutex poisoned")
            .as_ref()
            .map(|session| session.try_send(command));
        if let Some(intent) = trace {
            use tokio::sync::mpsc::error::TrySendError;
            let stage = match &result {
                None => "offline",
                Some(Ok(())) => "queued",
                Some(Err(TrySendError::Full(_))) => "full",
                Some(Err(TrySendError::Closed(_))) => "closed",
            };
            self.timeline("app->MD", "assistant.command", || json!({"intent":intent,"stage":stage}));
        }
        result.ok_or("OpenLife session unavailable")??;
        Ok(())
    }
    pub fn start(&self) -> Instant {
        self.0.start
    }
    pub fn ready(&self) -> bool {
        self.0.ready.load(Ordering::Acquire)
    }
    // C2A requires the car's display information before admitting an iPhone.
    // CarLife supplies it during encoder initialization, before VIDEO_START.
    pub(crate) fn carplay_ready(&self) -> bool {
        self.ready() && self.0.video_ready.load(Ordering::Acquire)
    }
    pub(crate) fn voice_ready(&self) -> bool {
        self.0.video_ready.load(Ordering::Acquire)
    }
    pub fn pairing(&self) -> Pairing {
        self.0.pairing.clone()
    }
    pub fn record_phone(&self, owner: u64) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.owner != Some(owner) {
            self.switch_phone_audio(Some(owner));
            self.record_metadata(owner);
            if source.receiver != Some(owner) {
                source.receiver = Some(owner);
                source.stream = None;
            }
            source.owner = Some(owner);
            self.retire_phone_video(&mut source);
        }
    }
    pub fn release_phone(&self, owner: u64) -> bool {
        {
            let mut slot = self
                .0
                .main_audio_recovery
                .lock()
                .expect("main audio recovery mutex poisoned");
            if slot.as_ref().is_some_and(|(phone, _, _)| *phone == owner) {
                *slot = None;
            }
        }
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        self.release_metadata(owner);
        if source.receiver == Some(owner) {
            source.receiver = None;
            source.stream = None;
            self.0.sink.stream(false);
        }
        if source.owner != Some(owner) {
            return false;
        }
        self.switch_phone_audio(None);
        source.owner = None;
        self.retire_phone_video(&mut source);
        true
    }
    pub fn open_phone(&self, owner: u64) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.receiver != Some(owner) {
            source.receiver = Some(owner);
            source.stream = None;
            self.retire_phone_video(&mut source);
        }
    }
    pub(crate) fn hu_sample(&self) -> Option<serde_json::Value> {
        self.0.trace.handshake()
    }
    pub async fn run(
        &self,
        shared: AirPlayServerShared,
        monitor: Monitor,
        actions: mpsc::Receiver<DiagnosticAction>,
        mut shutdown: watch::Receiver<bool>,
    ) -> AppResult<()> {
        self.bind_diagnostics(monitor.diagnostics().clone());
        let weak = Arc::downgrade(&self.0);
        let _projection_led = crate::projection_led::ProjectionLed::start(move || {
            let car = CarManager(weak.upgrade()?);
            Some(crate::projection_led::LedState {
                // reset_session clears readiness before retiring the phone video.
                projecting: car.phone_projection_active(),
                car_ready: car.carplay_ready(),
            })
        });
        let host = Host {
            link: self.clone(),
            shared: shared.clone(),
            monitor: monitor.clone(),
        };
        let mut session = std::pin::pin!(host.serve(false));
        let mut connection_ui = ConnectionUi::spawn(
            self.config().playback.max_video_fps,
            self.0
                .renderer
                .clone()
                .expect("c2a supplies the official renderer"),
        )?;
        let mut input = self.0.input.spawn(monitor.clone());
        let diagnostic = tokio::spawn(self.clone().diagnostics(actions, monitor.clone()));
        let mut next_ui = Instant::now();
        let mut next_request = next_ui;
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_status = Instant::now();
        let mut last_status_video_frames = 0;

        let outcome: AppResult<()> = async {
            loop {
                let result = tokio::select! {
                    result = &mut session => Some(result),
                    changed = shutdown.changed() => {
                        changed?;
                        if *shutdown.borrow() {
                            if !self.ready() {
                                return Ok(());
                            }
                            // The session must keep polling while the recorder closes.
                            return tokio::select! {
                                result = &mut session => result,
                                release = tokio::time::timeout(Duration::from_millis(250), self.release_recorder()) => {
                                    release.map_err(|e| format!("CarLife microphone release write deadline: {e}"))?
                                }
                            };
                        }
                        None
                    }
                    result = &mut input => {
                        result??;
                        return Err("CarLife input worker stopped".into());
                    }
                    _ = self.arbiter().changed() => self.drive_audio().err().map(Err),
                    _ = tick.tick() => None,
                };
                if let Some(result) = result {
                    match result {
                        Ok(()) => log::warn!("CarLife HU disconnected, waiting for a new connection"),
                        Err(error) => monitor.error("CarLife HU connection failed, retrying", &error),
                    }
                    // Drop the old transport and its OpenLife feeds before resetting the host.
                    session.set(host.serve(true));
                    self.reset_session();

                    next_request = Instant::now();
                }
                self.drive_metadata()?;
                if let Err(error) = self.expire_diagnostic_hud() {
                    monitor.error("expire CarLife HUD diagnostic", &error);
                    self.0
                        .diagnostic_navigation_until_ms
                        .store(0, Ordering::Release);
                }
                let now = Instant::now();
                if now >= next_ui {
                    next_ui = now + Duration::from_millis(100);
                    connection_ui.select(self.ui_state());
                    if let Some(error) = connection_ui.poll().await? {
                        monitor.error("connection UI", &error);
                    }
                    if connection_ui.state() != &UiState::Hidden
                        && self.0.video_enabled.load(Ordering::Acquire)
                        && let Some(frame) = connection_ui.frame()
                    {
                        self.ui_video(frame, self.start().elapsed().as_millis() as u32);
                    }
                    if self.0.idr_requested.load(Ordering::Acquire) && now >= next_request {
                        self.request_idr(&shared);
                        next_request = now + Duration::from_millis(1500);
                    }
                }
                let window = now.duration_since(last_status);
                if window >= Duration::from_secs(1) {
                    let frames = self.0.video_frames.load(Ordering::Relaxed);
                    let fps = (frames - last_status_video_frames) as f64 / window.as_secs_f64();
                    self.publish_status(&monitor, &connection_ui, frames, fps);
                    last_status_video_frames = frames;
                    last_status = now;
                }
            }
        }
        .await;
        self.reset_session();
        input.abort();
        diagnostic.abort();
        if let Err(error) = diagnostic.await {
            if !error.is_cancelled() {
                monitor.error("stop CarLife diagnostic worker", &error);
            }
        }
        if let Err(error) = &outcome {
            log::error!("CarLife session stopped: {error:#?}");
        }
        if let Err(error) = connection_ui.shutdown().await {
            monitor.error("connection UI shutdown", &error);
        }
        outcome
    }

    pub(crate) fn reset_session(&self) {
        let inner = &self.0;
        inner.ready.store(false, Ordering::Release);
        if inner
            .session
            .lock()
            .expect("session mutex poisoned")
            .take()
            .is_none()
        {
            return;
        }
        inner.video_ready.store(false, Ordering::Release);
        inner.video_enabled.store(false, Ordering::Release);
        inner.tbt_subscribed.store(false, Ordering::Release);
        inner
            .diagnostic_navigation_until_ms
            .store(0, Ordering::Release);
        inner.assistant_mode.store(
            assistant_mode_code(default_assistant_mode(self.config().siri_reply_channel)),
            Ordering::Release,
        );

        if let Some((control, _worker)) = inner.control.lock().expect("control mutex poisoned").take() {
            // Serialize retirement with SETUP/RECORD and stream creation, including
            // requests already queued when the transport went away.
            let phones = control
                .phones
                .lock()
                .expect("phone sessions mutex poisoned")
                .take()
                .expect("active HU");
            for (phone, session) in phones {
                session.close(RtspError::UnexpectedState("CarLife session disconnected".into()));
                self.release_phone(phone);
            }
        }
        self.reset_speech();
        let mut source = inner
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        *source = VideoSource::default();
        inner.idr_requested.store(false, Ordering::Release);
        inner.input.retire();
    }

    fn publish_status(&self, monitor: &Monitor, ui: &ConnectionUi, frames: u64, fps: f64) {
        let diagnostics = monitor.diagnostics();

        let rejected = self.0.video_rejected.load(Ordering::Relaxed);
        let state = if self.0.video_enabled.load(Ordering::Acquire) {
            "Streaming"
        } else if self.ready() {
            "Ready"
        } else {
            "Connecting"
        };
        diagnostics.set_status("carlife_transport", self.0.trace.status(self.trace_mode()));
        diagnostics.set_status(
            "connection_ui",
            json!({
                "state": state_label(ui.state()),
                "cached_frame_bytes": ui.frame().map(|f| f.len()).unwrap_or(0),
                "renderer": "CatPlay UiRenderer/catplay_fb",
            }),
        );
        diagnostics.set_status(
            "video_queue",
            json!({
                "rejected": rejected,
                "awaiting_idr": self.0.idr_requested.load(Ordering::Relaxed),
            }),
        );
        diagnostics.set_status(
            "carlife",
            json!({
                "attached": self.ready(),
                "physical_hu_playback_confirmed": false,
                "state": state,
                "video_frames": frames,
                "video_queued_fps": (fps * 10.0).round() / 10.0,
                "video_bytes": self.0.video_bytes.load(Ordering::Relaxed),
                "video_rejected": rejected,
            }),
        );
        self.publish_audio_status(monitor);
    }
}
use super::{
    nav::NavSession,
    proxy_screen::Screen,
    tx_adapter::{Control, Request, TxAdapterOp},
};
use crate::audio::{
    Role,
    audio_proxy::{Player, Recorder},
};

impl CarManager {
    pub(crate) fn cancel_auto_main_audio_recovery(&self, owner: u64, monitor: &Monitor) {
        let mut slot = self
            .0
            .main_audio_recovery
            .lock()
            .expect("main audio recovery mutex poisoned");
        let cancel = slot.as_ref().is_some_and(|(phone, waiting, handle)| {
            *phone == owner
                && !handle.is_finished()
                && waiting
                    .as_ref()
                    .is_some_and(|flag| flag.swap(false, Ordering::AcqRel))
        });
        if cancel {
            *slot = None;
            monitor.diagnostics().timeline("app", "main_audio.recovery", || {
                serde_json::json!({"source":"hangup","mode":"borrow","step":"cancelled"})
            });
        }
    }

    pub(crate) fn start_main_audio_recovery(
        &self,
        phone: u64,
        session: catplay_carplay::carplay_rx::AirPlayReceiverHandleRef,
        monitor: &Monitor,
        mode: crate::proxy_rpc::rx_bridge::RecoveryMode,
        source: &'static str,
        delay: Duration,
    ) -> AppResult<tokio::sync::oneshot::Receiver<AppResult<serde_json::Value>>> {
        let mut slot = self
            .0
            .main_audio_recovery
            .lock()
            .expect("main audio recovery mutex poisoned");
        if slot.as_ref().is_some_and(|(_, _, handle)| !handle.is_finished()) {
            return Err("已有 CarPlay 主音频恢复正在运行".into());
        }
        let waiting = (!delay.is_zero()).then(|| Arc::new(AtomicBool::new(true)));
        let task_waiting = waiting.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let monitor = monitor.clone();
        let link = self.clone();
        monitor.diagnostics().timeline("app", "main_audio.recovery", || {
            serde_json::json!({"source":source,"mode":mode.as_str(),"step":"scheduled","delay_ms":delay.as_millis() as u64})
        });
        let handle = catplay_util::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                let still_waiting = task_waiting
                    .as_ref()
                    .is_some_and(|flag| flag.compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire).is_ok());
                if !still_waiting || link.active_carplay_phone().ok() != Some(phone) {
                    monitor.diagnostics().timeline("app", "main_audio.recovery", || {
                        serde_json::json!({"source":source,"mode":mode.as_str(),"step":"skipped"})
                    });
                    let _ = tx.send(Err("CarPlay 会话已变化或处于通话中，跳过自动恢复".into()));
                    return;
                }
            }
            let result = crate::proxy_rpc::rx_bridge::recover_main_audio(session, &monitor, mode, source)
                .await
                .map(|state| {
                    serde_json::json!({
                        "ok": true,
                        "action": "recover_main_audio",
                        "mode": mode.as_str(),
                        "main_audio": format!("{:?}", state.main_audio),
                    })
                });
            let _ = tx.send(result);
        });
        *slot = Some((phone, waiting, handle));
        Ok(rx)
    }

    pub(crate) fn phone_session(&self, phone: u64) -> Option<catplay_carplay::carplay_rx::AirPlayReceiverHandleRef> {
        let control = self.0.control.lock().expect("control mutex poisoned");
        let (control, _) = control.as_ref()?;
        let phones = control.phones.lock().expect("phone sessions mutex poisoned");
        phones.as_ref()?.get(&phone).cloned()
    }

    pub(crate) fn control(&self) -> Option<Control> {
        let control = self.0.control.lock().expect("control mutex poisoned");
        if self.carplay_ready() {
            control.as_ref().map(|(channel, _)| channel.clone())
        } else {
            None
        }
    }

    pub(crate) fn start_control(&self, monitor: Monitor) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Request>();
        let control = Control {
            tx,
            phones: Arc::new(Mutex::new(Some(Default::default()))),
        };
        let phones = control.phones.clone();
        let weak = Arc::downgrade(&self.0);
        let worker = catplay_util::spawn(async move {
            while let Some(Request { phone, op, done }) = rx.recv().await {
                let Some(inner) = weak.upgrade() else { break };
                let link = CarManager(inner);
                let mut active = phones.lock().expect("phone sessions mutex poisoned");
                let Some(phones) = active.as_mut() else { break };
                match op {
                    TxAdapterOp::Setup => link.open_phone(phone),
                    TxAdapterOp::Record => link.record_phone(phone),
                    TxAdapterOp::Release => {
                        if phones.remove(&phone).is_some() {
                            link.release_phone(phone);
                        }
                    }
                    TxAdapterOp::Modes { speech, phone_call } => {
                        link.speech_mode(phone, speech);
                        if phone_call {
                            link.cancel_auto_main_audio_recovery(phone, &monitor);
                        }
                        if link.phone_call_mode(phone, phone_call)
                            && let Some(session) = phones.get(&phone).cloned()
                            && let Err(error) = link.start_main_audio_recovery(
                                phone,
                                session,
                                &monitor,
                                crate::proxy_rpc::rx_bridge::RecoveryMode::Borrow,
                                "hangup",
                                Duration::from_millis(100),
                            )
                        {
                            monitor.diagnostics().timeline("app", "main_audio.recovery", || {
                                serde_json::json!({"source":"hangup","mode":"borrow","step":"skipped","error":error.to_string()})
                            });
                        }
                    }
                    TxAdapterOp::Screen(reply) => respond(phone, reply, Box::new(Screen::new(link.clone(), monitor.clone(), phone))),
                    TxAdapterOp::Audio {
                        id,
                        role,
                        pcm,
                        duplex,
                        reply,
                    } => {
                        let mut player = Player::new(link.clone(), phone, id, role, pcm, monitor.clone());
                        if duplex && matches!(role, Role::Speech) {
                            player.enable_duplex_speech(phone);
                        }
                        respond(phone, reply, Box::new(player));
                    }
                    TxAdapterOp::Microphone { id, role, session, reply } => respond(
                        phone,
                        reply,
                        Box::new(Recorder::new(link.clone(), phone, id, role, session, monitor.clone())),
                    ),
                    TxAdapterOp::Iap2(mfi, reply) => {
                        respond(phone, reply, Box::new(NavSession::new(mfi, monitor.clone(), link.clone(), phone)))
                    }
                }
                if let Some(done) = done {
                    respond(phone, done, ());
                }
            }
        });
        *self.0.control.lock().expect("control mutex poisoned") = Some((control, worker));
    }
}
fn respond<T>(phone: u64, reply: tokio::sync::oneshot::Sender<T>, value: T) {
    if reply.send(value).is_err() {
        log::debug!("phone {phone} cancelled control request before reply");
    }
}

#[cfg(test)]
use {
    bytes::Bytes,
    openlife_md::{Message, link::Delegate, service as id},
};
#[cfg(test)]
#[path = "../../tests/carlife_identity.rs"]
mod carlife_identity_tests;

#[cfg(test)]
#[path = "../../tests/microphone_lifecycle.rs"]
mod microphone_lifecycle_tests;

#[cfg(test)]
#[path = "../../tests/connection_video.rs"]
mod connection_video_tests;

#[cfg(test)]
#[path = "../../tests/video_limit.rs"]
mod video_limit_tests;

#[cfg(test)]
#[path = "../../tests/carlife_trace.rs"]
mod carlife_trace_tests;
#[cfg(test)]
#[path = "../../tests/peer.rs"]
pub(crate) mod peer;

#[cfg(test)]
#[path = "../../tests/reconnect.rs"]
mod reconnect_tests;

#[cfg(test)]
#[path = "../../tests/call_selection.rs"]
mod call_selection_tests;
