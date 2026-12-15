//! Manual hardware comparisons. The session driver remains the only producer
//! of audio commands, even after the HTTP requester goes away.
use super::*;
use crate::web::AudioProbe;
use openlife_md::service as id;
use serde_json::Value;
use tokio::sync::oneshot;

type Reply = oneshot::Sender<AppResult<Value>>;
const PERIOD: Duration = Duration::from_millis(20);
const PACKETS: u32 = 150;

struct PhaseStats {
    name: &'static str,
    since: Instant,
    packets: u64,
    bytes: u64,
    squares: u64,
    last_ms: Option<u128>,
}
impl PhaseStats {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            since: Instant::now(),
            packets: 0,
            bytes: 0,
            squares: 0,
            last_ms: None,
        }
    }
    fn snapshot(&self) -> Value {
        let rms = (self.bytes != 0).then(|| (self.squares as f64 / (self.bytes / 2) as f64).sqrt());
        json!({"phase":self.name, "observation_ms":self.since.elapsed().as_millis(),
            "ch5_packets":self.packets,"ch5_bytes":self.bytes,"ch5_rms_s16":rms,
            "last_pcm_ms":self.last_ms})
    }
}

#[derive(PartialEq, Eq, Default)]
enum Control {
    #[default]
    Off,
    Starting,
    On,
    Stopping,
    Closed,
}

pub(super) struct Probe {
    mode: AudioProbe,
    probe_id: String,
    reply: Reply,
    monitor: Monitor,
    deadline: Instant,
    mic: Control,
    vr: Control,
    call: Control,
    finished: VecDeque<Prefix>,
    music: Option<Prefix>,
    prompt: Option<Prefix>,
    tone: Vec<u8>,
    next: Option<Instant>,
    queued: u32,
    written: u32,
    tts_ended: bool,
    phase: Option<PhaseStats>,
    phases: Vec<Value>,
    closing: bool,
    failure: Option<&'static str>,
}

impl Probe {
    fn new(mode: AudioProbe, probe_id: String, rate: u32, reply: Reply, monitor: Monitor) -> Self {
        let (rate, channels) = if mode == AudioProbe::MediaMic {
            CallMode::MediaMic
                .playback_format()
                .expect("MediaMic playback")
        } else {
            (rate, 1)
        };
        let tone = (0..rate / 50)
            .flat_map(|i| {
                let sample = ((i as f64 * std::f64::consts::TAU * 1000.0 / rate as f64).sin() * 4096.0).round() as i16;
                std::iter::repeat_n(sample.to_le_bytes(), channels as usize).flatten()
            })
            .collect();
        Self {
            mode,
            probe_id,
            reply,
            monitor,
            deadline: Instant::now() + Duration::from_secs(7),
            mic: Control::Off,
            vr: Control::Off,
            call: Control::Off,
            finished: VecDeque::new(),
            music: None,
            prompt: None,
            tone,
            next: None,
            queued: 0,
            written: 0,
            tts_ended: false,
            phase: None,
            phases: Vec::new(),
            closing: false,
            failure: None,
        }
    }
    fn finish_phase(&mut self) {
        if let Some(old) = self.phase.take() {
            self.phases.push(old.snapshot());
        }
    }
    fn observe(&mut self, name: &'static str) {
        self.finish_phase();
        self.phase = Some(PhaseStats::new(name));
    }
    fn pcm(&mut self, pcm: &[u8]) {
        if let Some(phase) = &mut self.phase {
            if pcm.len() < 2 {
                return;
            }
            phase.packets += 1;
            phase.bytes += pcm.len() as u64;
            phase.last_ms = Some(phase.since.elapsed().as_millis());
            for &pair in pcm.as_chunks::<2>().0 {
                let sample = i64::from(i16::from_le_bytes(pair));
                phase.squares += (sample * sample) as u64;
            }
        }
    }
    pub(super) fn microphone(&mut self, on: bool) {
        if on && self.mic == Control::Starting {
            self.mic = Control::On;
            if !self.closing {
                self.observe(match self.mode {
                    AudioProbe::ReleaseVr => "before_vr_idle",
                    AudioProbe::TtsFirst => "after_mic",
                    AudioProbe::MediaMic => "media_mic",
                });
            }
        } else if !on && self.mic == Control::Stopping {
            self.mic = Control::Closed;
        }
    }
    pub(super) fn idle_written(&mut self) {
        if self.vr == Control::Stopping {
            self.vr = Control::Closed;
            if !self.closing {
                self.observe("after_vr_idle");
            }
        }
    }
    pub(super) fn call_changed(&mut self, selection: Option<CallSelection>) {
        if let Some(selection) = selection {
            assert_eq!(selection.mode, CallMode::MediaMic);
            if self.call == Control::Starting {
                self.call = Control::On;
            }
        } else {
            self.call = Control::Closed;
        }
    }
    fn written(&mut self, service: u32) {
        if self.queued == 0 {
            return;
        }
        if service == id::NAVI_TTS_END && self.mode != AudioProbe::MediaMic {
            self.tts_ended = true;
        }
        let data = if self.mode == AudioProbe::MediaMic {
            id::MEDIA_DATA
        } else {
            id::NAVI_TTS_DATA
        };
        if service == data {
            if self.written == 0 && self.mode == AudioProbe::TtsFirst && !self.closing {
                self.observe("before_mic");
            }
            self.written += 1;
        }
    }
    pub(super) fn interrupt(&mut self, reason: &'static str) {
        self.failure.get_or_insert(reason);
    }
    fn step(&mut self, link: &CarManager, prompt_active: bool) -> AppResult<()> {
        let now = Instant::now();
        if self.mode == AudioProbe::MediaMic {
            if self.call == Control::Off {
                link.send_command(HostCommand::Call(CallCommand::Start {
                    mode: Some(CallMode::MediaMic),
                    microphone: true,
                }))?;
                self.call = Control::Starting;
                self.mic = Control::Starting;
            }
            if self.mic != Control::On {
                return Ok(());
            }
        } else {
            if self.tts_ended {
                self.interrupt("CH4 测试音提前结束");
                return Ok(());
            }
            if self.mode == AudioProbe::ReleaseVr || self.written >= 50 {
                if self.vr == Control::Off {
                    link.send_command(HostCommand::Audio(AudioCommand::ReportVrModule(VrStatus::Running)))?;
                    self.vr = Control::On;
                }
                if self.mic == Control::Off {
                    link.send_command(HostCommand::Audio(AudioCommand::MicStart))?;
                    self.mic = Control::Starting;
                }
            }
            if self.mode == AudioProbe::ReleaseVr && self.vr != Control::Closed {
                if self.vr == Control::On
                    && let Some(phase) = &self.phase
                {
                    if phase.packets == 0 && phase.since.elapsed() >= Duration::from_millis(1500) {
                        self.interrupt("等待首包 CH5 麦克风 PCM 超时");
                    } else if phase.packets > 0 && phase.since.elapsed() >= Duration::from_millis(750) {
                        link.send_command(HostCommand::Audio(AudioCommand::ReportVrModule(VrStatus::Idle)))?;
                        self.vr = Control::Stopping;
                    }
                }
                return Ok(());
            }
        }
        if self.mode != AudioProbe::MediaMic && self.queued == 0 {
            // Format uses a reserved control slot. Give the outlet a turn to
            // drain the preceding prompt before competing for a PCM slot.
            if self.next.is_none() {
                link.sink().navi(Navi::Format {
                    rate: link.config().ch4_sample_rate,
                    channels: 1,
                });
                self.next = Some(now + PERIOD);
                return Ok(());
            }
            if prompt_active {
                return Ok(());
            }
        }
        let next = *self.next.get_or_insert(now);
        if now < next {
            return Ok(());
        }
        if self.queued == PACKETS {
            if self.written == PACKETS && self.mic == Control::On {
                self.close(link);
            }
            return Ok(());
        }
        // Keep at most two packets outstanding. A blocked transport must not
        // turn the second half of the tone into a burst of queued data.
        if self.queued >= self.written + 2 || (self.written == 0 && self.queued != 0) {
            return Ok(());
        }
        let timestamp_ms = self.queued * 20;
        let data = self.tone.clone();
        if self.mode == AudioProbe::MediaMic {
            link.send_command(HostCommand::Call(CallCommand::Pcm { timestamp_ms, data }))?;
        } else {
            link.sink().navi(Navi::Pcm { timestamp_ms, data });
        }
        self.queued += 1;
        self.next = Some((next + PERIOD).max(now + PERIOD / 2));
        Ok(())
    }
    fn close(&mut self, link: &CarManager) {
        self.finish_phase();
        self.closing = true;
        self.deadline = Instant::now() + Duration::from_millis(1500);
        if self.mode != AudioProbe::MediaMic && self.queued != 0 && !self.tts_ended {
            link.sink().navi(Navi::Ended);
        }
    }
    fn drive(&mut self, link: &CarManager, prompt_active: bool) -> AppResult<bool> {
        if !self.closing {
            if self.reply.is_closed() {
                self.interrupt("测试请求已取消");
            }
            if Instant::now() >= self.deadline {
                self.interrupt("音频测试超时，未能确认写入");
            }
            if self.failure.is_none() {
                self.step(link, prompt_active)?;
            }
            if self.failure.is_some() {
                self.close(link);
            }
        }
        if !self.closing {
            return Ok(false);
        }
        if Instant::now() >= self.deadline {
            // Sink::navi can reject the first PCM without reporting it. An
            // unopened prompt produces no TTS_END. Do not reset the session
            // when all capture controls have already been released.
            if self.mode != AudioProbe::MediaMic
                && self.written == 0
                && !prompt_active
                && matches!(self.mic, Control::Off | Control::Closed)
                && matches!(self.vr, Control::Off | Control::Closed)
            {
                self.interrupt("未确认 CH4 测试音首包");
                return Ok(true);
            }
            return Err("audio probe release write timeout".into());
        }
        if self.mode == AudioProbe::MediaMic {
            if matches!(self.call, Control::Starting | Control::On) {
                link.send_command(HostCommand::Call(CallCommand::End))?;
                self.call = Control::Stopping;
            }
            return Ok(matches!(self.call, Control::Closed | Control::Off));
        }
        if matches!(self.mic, Control::Starting | Control::On) {
            link.send_command(HostCommand::Audio(AudioCommand::MicEnd))?;
            self.mic = Control::Stopping;
        }
        if self.vr == Control::On {
            link.send_command(HostCommand::Audio(AudioCommand::ReportVrModule(VrStatus::Idle)))?;
            self.vr = Control::Stopping;
        }
        Ok(self.mic != Control::Stopping && self.vr != Control::Stopping && (self.queued == 0 || self.tts_ended))
    }
    pub(super) fn report(mut self) {
        self.finish_phase();
        let value = json!({"mode":self.mode,"tone_hz":1000,"tone_ms":3000,
            "queued_packets":self.queued,"written_packets":self.written,
            "phases":self.phases,"peer_playback_confirmed":false,"error":self.failure});
        self.monitor
            .diagnostics()
            .set_status("audio_probe", value.clone());
        self.monitor
            .emit(json!({"event":"audio_probe","result":value}));
        let result = match self.failure {
            Some(reason) => Err(reason.into()),
            None => Ok(value),
        };
        if self.reply.send(result).is_err() {
            log::debug!("audio probe requester disconnected before result");
        }
    }
}

impl CarManager {
    pub(crate) fn begin_audio_probe(&self, mode: AudioProbe, probe_id: String, reply: Reply, monitor: Monitor) {
        let arb = self.arbiter();
        let mut state = arb.voice();
        let mut media = arb.media();
        let error = if !self.ready() || !self.voice_ready() {
            Some("车机尚未连接或未完成协商")
        } else if state.probe.is_some()
            || state.owner != 0
            || state.blocks_voice()
            || state.calls.busy()
            || state.wants_mic()
            || state.microphone_active
            || state.prompt_active
            || state.module_running
            || state.closing_mic
            || (media.playing.is_some() && !media.paused)
        {
            Some("音频正在使用，请暂停播放后重试")
        } else {
            None
        };
        if let Some(reason) = error {
            if reply.send(Err(reason.into())).is_err() {
                log::debug!("audio probe requester disconnected: {reason}");
            }
            return;
        }
        if media.playing.is_some() {
            media.retire(self);
            media.paused = false;
        }
        state.probe = Some(Box::new(Probe::new(mode, probe_id, self.config().ch4_sample_rate, reply, monitor)));
        arb.probing.store(true, Ordering::Release);
        arb.wake();
    }
    pub(crate) fn cancel_probe(&self, probe_id: &str) -> bool {
        let arb = self.arbiter();
        if let Some(probe) = &mut arb.voice().probe
            && probe.probe_id == probe_id
        {
            probe.interrupt("用户已停止测试");
            arb.wake();
            return true;
        }
        false
    }
    pub(crate) fn interrupt_probe(&self, reason: &'static str) -> bool {
        let arb = self.arbiter();
        if let Some(probe) = &mut arb.voice().probe {
            probe.interrupt(reason);
            arb.wake();
            return true;
        }
        false
    }
    pub(crate) fn probe_running(&self) -> bool {
        self.arbiter().probing.load(Ordering::Acquire)
    }
    pub(crate) fn probe_pcm(&self, pcm: &[u8]) {
        if let Some(probe) = &mut self.arbiter().voice().probe {
            probe.pcm(pcm);
        }
    }
    // Match the test payload and clock before counting a completed write.
    // A previous prompt may still have frames in the outlet after its Stop.
    pub(crate) fn probe_frame(&self, chunk: &openlife_md::Chunk) -> Option<u32> {
        let voice = self.arbiter().voice();
        let probe = voice.probe.as_ref()?;
        let end = openlife_md::frame::head_len(chunk.channel);
        let service = u32::from_be_bytes(chunk.body[end - 4..end].try_into().unwrap());
        if service == id::NAVI_TTS_END && probe.written > 0 && probe.mode != AudioProbe::MediaMic {
            return Some(service);
        }
        let expected = if probe.mode == AudioProbe::MediaMic {
            id::MEDIA_DATA
        } else {
            id::NAVI_TTS_DATA
        };
        (service == expected
            && probe.written < probe.queued
            && chunk.body[4..8] == (probe.written * 20).to_be_bytes()
            && chunk.body[end..] == probe.tone)
            .then_some(service)
    }
    pub(crate) fn probe_written(&self, service: u32) {
        if let Some(probe) = &mut self.arbiter().voice().probe {
            probe.written(service);
        }
    }
}
impl Voice {
    pub(super) fn drive_probe(&mut self, link: &CarManager) -> AppResult<()> {
        let probe = self.probe.as_mut().expect("active probe");
        if self.calls.busy() || self.requests != 0 || self.phase != Phase::Waiting || self.duplex.busy() {
            probe.interrupt("真实音频已抢占测试");
        }
        if probe.drive(link, self.prompt_active)? {
            let mut probe = self.probe.take().unwrap();
            let mut media = link.arbiter().media();
            let replay = probe.replay(link, self, &mut media);
            link.arbiter().probing.store(false, Ordering::Release);
            drop(media);
            probe.report();
            replay?;
            link.arbiter().wake();
        } else {
            self.retry = Some(Instant::now() + Duration::from_millis(5));
        }
        Ok(())
    }
}

// A short real prompt may deliver Start and Stop in the same turn. Hold its
// prefix until the diagnostic's END has reached the transport.
struct Prefix {
    stream: Playback,
    samples: Vec<i16>,
    stopped: bool,
}
impl Probe {
    pub(super) fn hold(&mut self, link: &CarManager, stream: Playback, player: &mut Player) {
        if player.readable() == 0 {
            return;
        }
        self.interrupt("真实音频已抢占测试");
        link.arbiter().wake();
        let slot = if matches!(stream.role, Role::Media) {
            &mut self.music
        } else {
            &mut self.prompt
        };
        if let Some(old) = slot
            && old.stream.id != stream.id
        {
            if old.stream.id > stream.id || (!matches!(stream.role, Role::Media) && (old.stream.token() & 7) > (stream.token() & 7)) {
                player.discard();
                return;
            }
            link.audio(old.stream.role)
                .dropped
                .fetch_add(old.samples.len() as u64, Ordering::Relaxed);
            *slot = None;
        }
        let prefix = slot.get_or_insert_with(|| Prefix {
            stream,
            samples: Vec::new(),
            stopped: false,
        });
        let cap = stream
            .format
            .bytes_for_ms(link.config().playback.voice_buffer_ms as usize)
            / 2;
        player.consume(false, |samples| {
            let n = samples.len().min(cap - prefix.samples.len());
            prefix.samples.extend_from_slice(&samples[..n]);
            link.audio(stream.role)
                .dropped
                .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        });
    }
    pub(super) fn finish_prefix(&mut self, link: &CarManager, stream: Playback, completed: bool) -> bool {
        let slot = if matches!(stream.role, Role::Media) {
            &mut self.music
        } else {
            &mut self.prompt
        };
        if let Some(prefix) = slot
            && prefix.stream.id == stream.id
            && prefix.stream.phone == stream.phone
        {
            let mut prefix = slot.take().unwrap();
            if completed {
                prefix.stopped = true;
                if self.finished.len() == 2 {
                    let old = self.finished.pop_front().unwrap();
                    link.audio(old.stream.role)
                        .dropped
                        .fetch_add(old.samples.len() as u64, Ordering::Relaxed);
                }
                self.finished.push_back(prefix);
            }
            return true;
        }
        false
    }
    fn replay(&mut self, link: &CarManager, state: &mut Voice, media: &mut Media) -> AppResult<()> {
        for prefix in self.finished.drain(..).chain(
            [self.music.take(), self.prompt.take()]
                .into_iter()
                .flatten(),
        ) {
            let stream = prefix.stream;
            let music = matches!(stream.role, Role::Media);
            if state.phone != Some(stream.phone) || prefix.samples.is_empty() || (if music { media.blocked } else { state.blocks_voice() })
            {
                link.audio(stream.role)
                    .dropped
                    .fetch_add(prefix.samples.len() as u64, Ordering::Relaxed);
                continue;
            }
            let mut writer = link.pcm_writer(if music { PcmRole::Media } else { PcmRole::Voice }, stream.format)?;
            crate::audio::audio_proxy::push_pcm(link, stream.role, &mut writer, &prefix.samples);
            if prefix.stopped {
                link.finish_pcm(writer, stream.role)?;
            } else if music {
                media.music = Some(stream.id);
                media.playing = Some((stream.id, writer));
            } else {
                state.owner = stream.token();
                state.prompt_writer = Some((stream.role, writer));
            }
        }
        Ok(())
    }
}
