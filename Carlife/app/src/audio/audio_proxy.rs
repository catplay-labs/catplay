//! CatPlay PCM ring adapters. Codec work remains in the upstream RTP workers;
//! the independent CarLife PCM crate owns packet sizing and resampling.
use crate::{
    audio::{
        Role,
        audio_arbiter::{Playback, RecorderRequest},
    },
    diagnostics::monitor::Monitor,
    proxy_rpc::car_manager::CarManager,
};
use catplay_carplay::{
    audio::{
        AudioPlayer, AudioPlayerEvent, AudioRecorder, AudioRecorderControl, AudioRecorderEvent, AudioStreamBasicDescription, RingConsumer,
        RingProducer, RingSegment, WriteReport,
    },
    carplay_rx::AirPlayReceiverHandleRef,
    rtsp_frame::{RtspError, RtspResult},
};
use catplay_util::AbortOnDropHandle;
use lycarplay_carlife_audio::PcmFormat;
use lycarplay_carlife_audio::{PcmWriter, Resampler};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub fn format_json(f: AudioStreamBasicDescription) -> Value {
    json!({"codec":format!("{:?}",f.format),"sample_rate":f.sample_rate,"channels":f.channels_per_frame,"bits_per_channel":f.bits_per_channel,"frames_per_packet":f.frames_per_packet,"bytes_per_packet":f.bytes_per_packet})
}
fn pcm(f: AudioStreamBasicDescription) -> PcmFormat {
    PcmFormat {
        sample_rate: f.sample_rate,
        channels: f.channels_per_frame as u8,
        sample_bits: 16,
    }
}
pub struct Player {
    link: CarManager,
    stream: Playback,
    ring: Option<RingConsumer<i16>>,
    pending_prefix: Option<(u64, usize)>,
    running: bool,
    started: bool,
    monitor: Monitor,
}
impl Player {
    pub fn new(link: CarManager, phone: u64, id: u64, role: Role, format: AudioStreamBasicDescription, monitor: Monitor) -> Self {
        Self {
            stream: Playback::new(phone, id, role, pcm(format)),
            link,
            ring: None,
            pending_prefix: None,
            running: false,
            started: false,
            monitor,
        }
    }
    pub fn enable_duplex_speech(&mut self, phone: u64) {
        self.stream.enable_duplex_speech(&self.link, phone);
    }
    pub(super) fn running(&self) -> bool {
        self.running
    }
    pub(super) fn readable(&mut self) -> usize {
        self.ring
            .as_mut()
            .expect("player initialized")
            .stat()
            .readable
    }
    // An entire Siri turn or call can fit between a pre-start notification
    // and Start. Drop only the prefix that predates the interruption.
    pub(super) fn discard_old_prefix(&mut self, epoch: u64) {
        if let Some((previous, count)) = self.pending_prefix.take() {
            if previous != epoch {
                self.discard_prefix(count);
            }
        }
    }
    pub(super) fn remember_prefix(&mut self, epoch: u64, blocked: bool) {
        self.discard_old_prefix(epoch);
        let count = self.readable();
        if blocked {
            self.discard_prefix(count);
        } else {
            self.pending_prefix = Some((epoch, count));
        }
    }
    fn discard_prefix(&mut self, count: usize) {
        self.ring
            .as_ref()
            .expect("player initialized")
            .read_commit(count);
        self.link
            .audio(self.stream.role)
            .dropped
            .fetch_add(count as u64, Ordering::Relaxed);
    }
    fn drain(&mut self) {
        let link = self.link.clone();
        let stream = self.stream;
        let result = link.arbiter().play(&link, stream, self);
        if let Err(error) = result {
            self.monitor.error("open CarLife PCM writer", &error);
            self.discard();
        }
    }
    pub(super) fn discard(&mut self) {
        self.pending_prefix = None;
        let count = self.readable();
        self.discard_prefix(count);
    }
    pub(super) fn play(&mut self, writer: &mut PcmWriter) {
        let link = self.link.clone();
        let role = self.stream.role;
        self.consume(false, |samples| push_pcm(&link, role, writer, samples));
    }
    pub(super) fn consume(&mut self, skip_gap: bool, push: impl FnMut(&[i16])) {
        let ring = self.ring.as_mut().expect("player init precedes events");
        drain_ring(ring, &self.link, self.stream.role, skip_gap, push);
    }
    fn finish(&mut self, completed: bool) {
        if (self.ring.take().is_some() || self.stream.duplex_speech)
            && let Err(error) = self
                .link
                .arbiter()
                .finish(&self.link, self.stream, completed)
        {
            self.monitor.error("finish CarLife audio tail", &error);
        }
        self.stream.duplex_speech = false;
    }
}
impl AudioPlayer for Player {
    type Sample = i16;
    fn init(&mut self, ring: RingConsumer<i16>, _: AudioStreamBasicDescription) -> RtspResult<()> {
        self.ring = Some(ring);
        Ok(())
    }
    fn on_event(&mut self, event: AudioPlayerEvent) {
        match event {
            AudioPlayerEvent::Anchor => {}
            AudioPlayerEvent::Start => {
                self.started = true;
                self.running = true;
                self.drain();
            }
            AudioPlayerEvent::AddedDataToRing if self.running => self.drain(),
            AudioPlayerEvent::Pause => {
                self.running = false;
                if matches!(self.stream.role, Role::Media) {
                    self.link.arbiter().note_media_pause(self.stream);
                }
            }
            AudioPlayerEvent::Stop => {
                // A short completed stream may end before its first startup
                // deadline. Preserve its PCM; an explicitly paused stream
                // that previously played still discards its paused remainder.
                if self.running || !self.started {
                    self.drain();
                }
                self.running = false;
                self.finish(true);
            }
            AudioPlayerEvent::AddedDataToRing => {
                let link = self.link.clone();
                link.arbiter().before_start(&link, self.stream, self);
            }
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.finish(false);
    }
}

pub(super) fn push_pcm(link: &CarManager, role: Role, writer: &mut PcmWriter, samples: &[i16]) {
    match writer.push(samples) {
        Ok(report) => link.account(role, report),
        Err(error) if error.full() => {
            link.account(role, error.report());
            log::debug!("CarLife {role:?} PCM queue pressure: {error:#?}");
        }
        Err(error) => panic!("validated CarPlay PCM handoff: {error}"),
    }
}

fn drain_ring(ring: &mut RingConsumer<i16>, link: &CarManager, role: Role, skip_gap: bool, mut push: impl FnMut(&[i16])) {
    loop {
        let count = ring.stat().readable;
        if count == 0 {
            break;
        }
        for segment in ring.iter_segments(count, false) {
            match segment {
                RingSegment::Data(samples) => push(samples),
                RingSegment::Gap(mut count) | RingSegment::Underflow(mut count) => {
                    link.audio(role)
                        .gaps
                        .fetch_add(count as u64, Ordering::Relaxed);
                    // Before CH4 starts, missing RTP time need not occupy the
                    // bounded reply prefix. Decoded silence remains real PCM.
                    if skip_gap {
                        continue;
                    }
                    let zeros = [0i16; 960];
                    while count != 0 {
                        let n = count.min(zeros.len());
                        push(&zeros[..n]);
                        count -= n;
                    }
                }
                RingSegment::Overflow(samples) => {
                    link.audio(role)
                        .dropped
                        .fetch_add(samples as u64, Ordering::Relaxed);
                }
            }
        }
    }
}

pub struct Recorder {
    phone: u64,
    id: u64,
    link: CarManager,
    role: Role,
    session: AirPlayReceiverHandleRef,
    monitor: Monitor,
    state: Option<(RingProducer<i16>, AudioStreamBasicDescription, AudioRecorderControl)>,
    control: Option<AudioRecorderControl>,
    task: Option<AbortOnDropHandle<()>>,
}
impl Recorder {
    pub fn new(link: CarManager, phone: u64, id: u64, role: Role, session: AirPlayReceiverHandleRef, monitor: Monitor) -> Self {
        Self {
            phone,
            id,
            link,
            role,
            session,
            monitor,
            state: None,
            control: None,
            task: None,
        }
    }
    fn start(&mut self) {
        if let Some(control) = &self.control {
            control.start();
            return;
        }
        let (ring, format, control) = self.state.take().expect("recorder init precedes start");
        self.control = Some(control.clone());
        let link = self.link.clone();
        let role = self.role;
        let session = self.session.clone();
        let id = self.id;
        let phone = self.phone;
        let monitor = self.monitor.clone();
        self.task = Some(catplay_util::spawn(async move {
            let result = record_microphone(link, phone, id, role, format, control, ring).await;
            if let Err(error) = result {
                monitor.error("CarLife Ch5 to CarPlay microphone", &error);
                session.close(RtspError::UnexpectedState(error.to_string().into()));
            }
        }));
    }
}
impl AudioRecorder for Recorder {
    type Sample = i16;
    fn init(&mut self, ring: RingProducer<i16>, format: AudioStreamBasicDescription, control: AudioRecorderControl) -> RtspResult<()> {
        self.state = Some((ring, format, control));
        Ok(())
    }
    fn on_event(&mut self, event: AudioRecorderEvent) {
        match event {
            AudioRecorderEvent::Start => self.start(),
            AudioRecorderEvent::Pause => {
                if let Some(c) = &self.control {
                    c.pause();
                }
            }
            AudioRecorderEvent::Stop => {
                if let Some(c) = &self.control {
                    c.pause();
                }
                self.task = None;
            }
            AudioRecorderEvent::DrainedDataFromRing => {}
        }
    }
}
async fn record_microphone(
    link: CarManager,
    phone: u64,
    id: u64,
    role: Role,
    format: AudioStreamBasicDescription,
    control: AudioRecorderControl,
    mut ring: RingProducer<i16>,
) -> crate::AppResult<()> {
    let mut resampler = Resampler::new(PcmFormat::MICROPHONE, pcm(format))?;
    let mut converted = Vec::with_capacity(format.sample_rate as usize / 50 * format.channels_per_frame as usize);
    let mut source = [0i16; 160];
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let start = Instant::now();
    let mut microphone = RecorderRequest::new(&link, phone, id, role);
    control.start();
    loop {
        tick.tick().await;
        if !control.is_running() {
            microphone.pause();
            continue;
        }
        let real = microphone.read(start.elapsed(), &mut source);
        if !real {
            source.fill(0);
        }
        resampler.process_into(&source, &mut converted)?;
        if !real {
            converted.fill(0);
        }
        if !matches!(ring.write(&converted), WriteReport::Ok) {
            return Err("upstream microphone ring rejected a complete 10 ms PCM block".into());
        }
        control.added_data_to_ring();
    }
}

#[cfg(test)]
#[path = "../../tests/recorder_lifecycle.rs"]
mod recorder_lifecycle_tests;

#[cfg(test)]
#[path = "../../tests/ch5_tcp.rs"]
mod ch5_tcp;
