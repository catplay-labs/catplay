//! The phone requests streams. OpenLife reports actual microphone and prompt
//! activity, and separately acknowledges the end of a voice turn.
mod call;
mod duplex;
mod probe;
use super::{AudioMetrics, Role, audio_proxy::Player, pcm::AssistantWriter};
#[cfg(test)]
use crate::config::SiriReplyChannel;
use crate::{
    AppResult,
    config::Config,
    diagnostics::{monitor::Monitor, probes::MicMeasurements},
    proxy_rpc::car_manager::CarManager,
};
use bytes::Bytes;
use call::Calls;
use catplay_carplay::modes::{EntityEnum, SpeechMode, SpeechState};
use crossbeam_queue::ArrayQueue;
use duplex::Duplex;
use lycarplay_carlife_audio::{MicrophoneInput, PcmFormat, PcmWriter, Role as PcmRole};
use openlife_md::{AssistantCommand, AssistantMode, CallCommand, CallMode, HostCommand, Media as Music, Navi, PhoneState};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{Notify, mpsc},
    time::Instant,
};

pub(crate) struct AudioArbiter {
    voice: Mutex<Voice>,
    // The music worker never takes the voice lock. Calls lock voice first.
    media: Mutex<Media>,
    microphone: MicrophoneInput,
    metrics: [AudioMetrics; 5],
    pub(crate) diagnostic_stats: MicMeasurements,
    pub(crate) mic_capture: ArrayQueue<Bytes>,
    probing: std::sync::atomic::AtomicBool,
    changed: Notify,
}

impl AudioArbiter {
    pub(crate) fn new(config: &Config) -> Self {
        Self {
            voice: Mutex::default(),
            media: Mutex::default(),
            microphone: MicrophoneInput::with_capacity_samples(config.playback.mic_buffer_ms as usize * 16),
            metrics: std::array::from_fn(|_| AudioMetrics::default()),
            diagnostic_stats: MicMeasurements::default(),
            mic_capture: ArrayQueue::new(8),
            probing: Default::default(),
            changed: Notify::new(),
        }
    }
    fn voice(&self) -> MutexGuard<'_, Voice> {
        self.voice.lock().expect("audio arbiter mutex poisoned")
    }
    fn media(&self) -> MutexGuard<'_, Media> {
        self.media.lock().expect("media owner mutex poisoned")
    }
    pub(crate) fn wake(&self) {
        self.changed.notify_one();
    }
    pub(crate) async fn changed(&self) {
        let retry = {
            let voice = self.voice();
            voice.retry.into_iter().chain(voice.ch4_tail_deadline).min()
        };
        if let Some(deadline) = retry {
            tokio::select! {
                _ = self.changed.notified() => (),
                _ = tokio::time::sleep_until(deadline) => (),
            }
        } else {
            self.changed.notified().await;
        }
    }
}

// Ordinary prompts share a priority-ordered CH4 FIFO. Diagnostic audio
// yields to all phone prompts. Siri and calls have their own handoff rules.
pub(crate) const DIAGNOSTIC_VOICE: u64 = u64::MAX & !7;
// Bound a missing player Stop by the existing CH4 inactivity interval.
// Continuous PCM extends the deadline, regardless of reply length.
const CH4_TAIL_IDLE: Duration = Duration::from_millis(700);
const SIRI: u64 = u64::MAX - 4;

#[derive(Clone, Copy)]
pub(super) struct Playback {
    phone: u64,
    id: u64,
    pub(super) role: Role,
    format: PcmFormat,
    pub(super) duplex_speech: bool,
}
impl Playback {
    pub(super) fn new(phone: u64, id: u64, role: Role, format: PcmFormat) -> Self {
        Self {
            phone,
            id,
            role,
            format,
            duplex_speech: false,
        }
    }
    pub(super) fn enable_duplex_speech(&mut self, link: &CarManager, phone: u64) {
        self.duplex_speech = true;
        link.open_speech(phone, self.id, self.format);
    }
    fn direct_vr(self, link: &CarManager) -> bool {
        matches!(self.role, Role::Speech) && link.assistant_mode() == AssistantMode::VrFullDuplex
    }
    fn token(self) -> u64 {
        let priority = match self.role {
            Role::Nav => 1,
            Role::Alert => 2,
            Role::Speech => 3,
            Role::Telephony | Role::Media => unreachable!("only prompts have voice tokens"),
        };
        self.id << 3 | priority
    }
}

#[derive(Default)]
struct Media {
    phone: Option<u64>,
    music: Option<u64>,
    paused: bool,
    blocked: bool,
    playing: Option<(u64, PcmWriter)>,
    generation: u64,
}
impl Media {
    fn discard(&mut self, link: &CarManager) {
        if let Some((_, writer)) = self.playing.take() {
            link.audio(Role::Media)
                .dropped
                .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
        }
        self.generation += 1;
    }
    fn retire(&mut self, link: &CarManager) {
        if self.playing.is_some() {
            link.sink().media(Music::Ended);
        }
        self.discard(link);
    }
    fn play(&mut self, link: &CarManager, stream: Playback, player: &mut Player) -> AppResult<()> {
        player.discard_old_prefix(self.generation);
        if self.blocked || self.phone != Some(stream.phone) || self.music.is_some_and(|id| id > stream.id) || !link.ready() {
            player.discard();
            return Ok(());
        }
        self.paused = false;
        if let Some((id, writer)) = &mut self.playing
            && *id == stream.id
        {
            player.play(writer);
            return Ok(());
        }
        if player.readable() == 0 {
            return Ok(());
        }
        self.music = Some(stream.id);
        if self.playing.is_some() {
            self.retire(link);
        }
        let mut writer = link.pcm_writer(PcmRole::Media, stream.format)?;
        player.play(&mut writer);
        self.playing = Some((stream.id, writer));
        Ok(())
    }
}

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
enum Phase {
    #[default]
    Waiting,
    Listen,
    Reply,
}

struct Stream {
    id: u64,
    format: PcmFormat,
    recorder: bool,
    duplex: bool,
    stopped: bool,
    pcm: VecDeque<i16>,
}

#[derive(Default)]
struct Voice {
    phone: Option<u64>,
    owner: u64,
    prompt_writer: Option<(Role, PcmWriter)>,
    calls: Calls,
    probe: Option<Box<probe::Probe>>,
    duplex: Duplex,
    requests: usize,
    diagnostic: bool,
    closing_mic: bool,
    mode: SpeechState,
    phone_call: bool,
    phone_states: VecDeque<PhoneState>,
    phone_md_dirty: bool,
    // MainAudio can reopen in the middle of one answer. Carry only the turn.
    resume_reply: bool,
    ch4_tail_deadline: Option<Instant>,
    // Finish is queued. Allow continuation even before MD writes the first TTS frame.
    ch4_finished: bool,
    stream: Option<Stream>,
    phase: Phase,
    listen_epoch: u64,
    session_epoch: u64,
    writer: Option<AssistantWriter>,
    previous: Option<(Stream, Option<AssistantWriter>)>,
    assistant: Phase,
    external_recording: bool,
    recording: bool,
    microphone_active: bool,
    prompt_active: bool,
    ending_assistant: bool,
    assistant_releases: u64,
    releasing: bool,
    releases: u64,
    idle_packets: u64,
    retry: Option<Instant>,
}

impl AudioArbiter {
    // Pause retains the PCM writer. Only manual diagnostics need to distinguish
    // it from an actively playing stream.
    pub(super) fn note_media_pause(&self, stream: Playback) {
        let mut media = self.media();
        if media.phone == Some(stream.phone) && media.music == Some(stream.id) {
            media.paused = true;
        }
    }
    pub(super) fn before_start(&self, link: &CarManager, stream: Playback, player: &mut Player) {
        if !link.ready() {
            player.discard();
        } else if matches!(stream.role, Role::Media) {
            let media = self.media();
            player.remember_prefix(media.generation, media.blocked);
        } else {
            let state = self.voice();
            if matches!(stream.role, Role::Telephony) {
                player.remember_prefix(state.session_epoch, false);
            } else if stream.direct_vr(link) {
                player.remember_prefix(state.listen_epoch, !link.voice_ready() || state.calls.blocks());
            } else if stream.duplex_speech && (state.phase == Phase::Waiting || state.stream.as_ref().is_none_or(|s| s.id != stream.id)) {
                player.discard();
            } else if matches!(stream.role, Role::Nav | Role::Alert) {
                player.remember_prefix(state.listen_epoch, state.blocks_voice());
            }
        }
    }
    pub(super) fn play(&self, link: &CarManager, stream: Playback, player: &mut Player) -> AppResult<()> {
        if matches!(stream.role, Role::Media) {
            let mut media = self.media();
            if link.probe_running() {
                drop(media);
                let mut state = self.voice();
                if state.phone == Some(stream.phone)
                    && let Some(probe) = &mut state.probe
                {
                    probe.hold(link, stream, player);
                    return Ok(());
                }
                media = self.media();
            }
            return media.play(link, stream, player);
        }
        let mut state = self.voice();
        let epoch = if matches!(stream.role, Role::Telephony) {
            state.session_epoch
        } else {
            state.listen_epoch
        };
        player.discard_old_prefix(epoch);
        if state.phone != Some(stream.phone) || !link.ready() {
            player.discard();
            return Ok(());
        }
        if let Some(probe) = &mut state.probe {
            if !stream.duplex_speech && !stream.direct_vr(link) && !matches!(stream.role, Role::Telephony) {
                probe.hold(link, stream, player);
                return Ok(());
            }
            probe.interrupt("真实音频已抢占测试");
            self.wake();
        }
        if stream.duplex_speech {
            let skip_gap = state.writer.is_none() && !state.duplex.open;
            player.consume(skip_gap, |samples| state.push(link, stream.id, samples));
            return Ok(());
        }
        if matches!(stream.role, Role::Telephony) {
            let started = player.running() || player.readable() != 0;
            if started {
                state.play_call(link, stream, player);
            }
            drop(state);
            if started {
                link.cancel_waiting_main_audio_recovery(Some(stream.phone), "call active");
            }
            return Ok(());
        }
        if !link.voice_ready() {
            player.discard();
            return Ok(());
        }
        if stream.direct_vr(link) {
            if state.requests != 0 || state.calls.blocks() {
                player.discard();
            } else if player.readable() != 0 {
                player.consume(false, |samples| state.duplex.push(link, stream, samples));
            }
            return Ok(());
        }
        let token = stream.token();
        if state.blocks_voice() || (token & 7) < (state.owner & 7) {
            player.discard();
            return Ok(());
        }
        if state.owner != token {
            if player.readable() == 0 {
                return Ok(());
            }
            state.end_prompt(link, "replacement");
            link.timeline("phone->app", "prompt.start", || json!({"role":format!("{:?}",stream.role)}));
            let pcm_role = match stream.role {
                Role::Nav => PcmRole::Navi,
                _ => PcmRole::Voice,
            };
            let writer = link.pcm_writer(pcm_role, stream.format)?;
            state.ch4_finished = false;
            state.prompt_writer = Some((stream.role, writer));
            state.owner = token;
        }
        player.play(
            &mut state
                .prompt_writer
                .as_mut()
                .expect("active prompt writer")
                .1,
        );
        Ok(())
    }
    pub(super) fn finish(&self, link: &CarManager, stream: Playback, completed: bool) -> AppResult<()> {
        if link.probe_running()
            && let Some(probe) = &mut self.voice().probe
            && probe.finish_prefix(link, stream, completed)
        {
            return Ok(());
        }
        if stream.duplex_speech {
            link.stop_speech(stream.id, completed);
        } else if matches!(stream.role, Role::Media) {
            let mut media = self.media();
            if media.phone == Some(stream.phone)
                && media
                    .playing
                    .as_ref()
                    .is_some_and(|(id, _)| *id == stream.id)
            {
                let (_, writer) = media.playing.take().expect("active CH3 writer");
                link.finish_pcm(writer, stream.role)?;
            }
        } else {
            let mut state = self.voice();
            if state.phone != Some(stream.phone) {
                return Ok(());
            }
            if matches!(stream.role, Role::Telephony) {
                state.calls.finish(link, stream.id, completed);
                return Ok(());
            }
            if stream.direct_vr(link) {
                state.duplex.finish(link, stream.id, completed);
                return Ok(());
            }
            if state.owner == stream.token() {
                state.owner = 0;
                link.timeline(
                    "phone->app",
                    "prompt.stop",
                    || json!({"role":format!("{:?}",stream.role),"reason":if completed{"completed"}else{"cancelled"}}),
                );
                let (_, writer) = state.prompt_writer.take().expect("active CH4 writer");
                link.finish_pcm(writer, stream.role)?;
            }
        }
        Ok(())
    }
}

impl CarManager {
    pub(crate) fn audio(&self, role: Role) -> &AudioMetrics {
        &self.arbiter().metrics[role.index()]
    }
    pub(crate) fn switch_phone_audio(&self, phone: Option<u64>) {
        self.cancel_waiting_main_audio_recovery(None, "phone switched");
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        let mut media = arbiter.media();
        if let Some(probe) = &mut state.probe {
            probe.interrupt("手机连接已变更");
        }
        if state.phone.is_some() {
            media.retire(self);
            state.calls.retire(self);
            state.requests = 0;
            state.closing_mic |= state.ch4_finished;
            state.duplex.discard(self);
            if !state.diagnostic {
                state.retire_microphone(arbiter);
            }
            if state.owner != SIRI && state.owner != DIAGNOSTIC_VOICE {
                state.end_prompt(self, "phone_changed");
            }
        }
        *media = Media {
            phone,
            generation: media.generation,
            blocked: state.calls.blocks(),
            ..Default::default()
        };
        state.cancel(self);
        state.stream = None;
        state.phone = phone;
        state.mode = SpeechState::default();
        state.phone_call = false;
        state.phone_states.retain(|cmd| *cmd == PhoneState::Reset);
        if state.phone_md_dirty && state.phone_states.is_empty() {
            state.phone_states.push_back(PhoneState::Reset);
        }
        state.phone_md_dirty = false;
        arbiter.wake();
    }
    fn prompt_interrupted(&self, reason: &'static str) {
        if let Some(d) = self.trace_diagnostics() {
            d.audio_boundary(crate::diagnostics::AudioPath::Navi, reason);
            d.timeline("app", "prompt.interrupted", || json!({"reason":reason}));
        }
    }
    pub(crate) fn reset_speech(&self) {
        self.cancel_waiting_main_audio_recovery(None, "session reset");
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        arbiter.microphone.clear();
        if let Some(mut probe) = state.probe.take() {
            arbiter.probing.store(false, Ordering::Release);
            probe.interrupt("车机连接已断开");
            probe.report();
        }
        // The phone may keep listening without sending another mode change.
        let resume_listen = state
            .stream
            .as_ref()
            .is_some_and(|stream| !stream.stopped && (state.phase == Phase::Listen || (stream.duplex && state.phase == Phase::Reply)));
        let phase = state.phase;
        state.duplex.discard(self);
        state.cancel(self);
        let mut phone_states = VecDeque::new();
        if state.phone_call {
            phone_states.push_back(PhoneState::Active);
        }
        // Live recorders retain their requests across an HU reconnect.
        *state = Voice {
            phone: state.phone,
            mode: if resume_listen { state.mode } else { SpeechState::default() },
            phone_call: state.phone_call,
            phone_states,
            phone_md_dirty: false,
            phase: if resume_listen { phase } else { Phase::Waiting },
            calls: state.calls.reconnect(self),
            requests: state.requests,
            stream: state.stream.take().filter(|stream| !stream.stopped),
            listen_epoch: state.listen_epoch + 1,
            session_epoch: state.session_epoch + 1,
            releases: state.releases,
            assistant_releases: state.assistant_releases,
            idle_packets: state.idle_packets,
            ..Default::default()
        };
        let mut media = arbiter.media();
        media.blocked = state.calls.blocks();
        media.discard(self);
    }
    pub(crate) fn audio_state(&self, microphone_active: bool, prompt_active: bool) {
        let mut state = self.arbiter().voice();
        if let Some(probe) = &mut state.probe {
            probe.microphone(microphone_active);
        }
        state.microphone_active = microphone_active;
        state.prompt_active = prompt_active;
        self.arbiter().wake();
    }
    // A TTS reply may release the VR module mid-turn. Only MD's final
    // assistant callback completes a requested assistant shutdown.
    pub(crate) fn assistant_released(&self) {
        let mut state = self.arbiter().voice();
        state.assistant_releases += 1;
        state.ch4_finished = false;
        state.ending_assistant = false;
        self.arbiter().wake();
    }
    pub(crate) fn voice_released(&self) {
        let mut state = self.arbiter().voice();
        state.releases += 1;
        state.releasing = false;
        self.arbiter().wake();
    }
    pub(crate) fn voice_releases(&self) -> u64 {
        self.arbiter().voice().releases
    }
    pub(crate) fn microphone_active(&self) -> bool {
        self.arbiter().voice().microphone_active
    }
    #[cfg(test)]
    pub(crate) fn recording(&self) -> bool {
        let state = self.arbiter().voice();
        state.recording || state.calls.recording()
    }
    pub(crate) fn microphone(&self) -> &MicrophoneInput {
        &self.arbiter().microphone
    }
    #[cfg(test)]
    pub(crate) fn microphone_requested(&self) -> bool {
        self.arbiter().voice().wants_mic()
    }
    #[cfg(test)]
    pub(crate) fn request_microphone(&self) -> MicrophoneRequest {
        self.arbiter().voice().requests += 1;
        self.arbiter().wake();
        MicrophoneRequest(self.clone())
    }
    pub(crate) fn receive_microphone(&self, pcm: &[u8]) -> AppResult<()> {
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        if state.probe.is_some() {
            // The transport observer already measured these samples.
            return Ok(());
        }
        if state.diagnostic {
            arbiter.diagnostic_stats.record(pcm);
            if let Some(old) = arbiter.mic_capture.force_push(Bytes::copy_from_slice(pcm)) {
                arbiter
                    .diagnostic_stats
                    .dropped_bytes
                    .fetch_add(old.len() as u64, Ordering::Relaxed);
            }
        } else if state.capturing() {
            arbiter.microphone.push(pcm)?;
        } else {
            state.idle_packets += 1;
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn diagnostic_mic(&self) -> bool {
        self.arbiter().voice().diagnostic
    }
    pub(crate) fn begin_diagnostic_capture(&self) -> AppResult<()> {
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        if state.probe.is_some() || state.owner != 0 || state.phase != Phase::Waiting || state.calls.blocks() || state.duplex.busy() {
            return Err("CarLife diagnostic busy: a voice session is active".into());
        }
        if state.wants_mic() || state.microphone_active || state.external_recording || state.releasing || state.ending_assistant {
            return Err("CarLife diagnostic busy: microphone is in use or releasing".into());
        }
        while arbiter.mic_capture.pop().is_some() {}
        arbiter.diagnostic_stats.reset();
        state.owner = DIAGNOSTIC_VOICE;
        state.diagnostic = true;
        arbiter.wake();
        Ok(())
    }
    pub(crate) fn check_diagnostic_capture(&self) -> AppResult<()> {
        let state = self.arbiter().voice();
        if state.owner != DIAGNOSTIC_VOICE
            || state.requests != 0
            || state.calls.blocks()
            || state.phase != Phase::Waiting
            || state.duplex.playing()
        {
            return Err("CarLife diagnostic interrupted by a phone voice/microphone session".into());
        }
        Ok(())
    }
    pub(crate) fn stop_diagnostic_capture(&self) {
        let mut state = self.arbiter().voice();
        if state.diagnostic {
            state.diagnostic = false;
            state.retire_microphone(self.arbiter());
            self.arbiter().wake();
        }
    }
    pub(crate) fn owns_voice(&self, token: u64) -> bool {
        self.arbiter().voice().owner == token
    }
    #[cfg(test)]
    pub(crate) fn claim_voice(&self, token: u64) -> bool {
        let mut state = self.arbiter().voice();
        if state.blocks_voice() || (token & 7) < (state.owner & 7) {
            return false;
        }
        if state.owner != token {
            state.end_prompt(self, "test");
            state.owner = token;
        }
        true
    }
    pub(crate) fn release_voice(&self, token: u64) -> bool {
        let mut state = self.arbiter().voice();
        if state.owner != token {
            return false;
        }
        state.owner = 0;
        self.arbiter().wake();
        true
    }
    pub(crate) fn finish_audio(&self, writer: PcmWriter, token: u64, role: Role) -> AppResult<()> {
        let mut state = self.arbiter().voice();
        if state.owner == token {
            self.finish_pcm(writer, role)?;
            state.owner = 0;
            self.arbiter().wake();
        }
        Ok(())
    }
    pub(crate) fn active_carplay_phone(&self) -> AppResult<u64> {
        let state = self.arbiter().voice();
        let Some(phone) = state.phone else {
            return Err("当前未连接 CarPlay 会话，无法恢复主音频".into());
        };
        if state.phone_call || state.calls.blocks() {
            return Err("当前处于通话中，请挂断后再恢复 CarPlay 主音频".into());
        }
        Ok(phone)
    }

    pub(crate) fn can_auto_recover_main_audio(&self, phone: u64) -> bool {
        let state = self.arbiter().voice();
        state.phone == Some(phone)
            && !state.phone_call
            && !state.calls.blocks()
            && state.mode.mode == SpeechMode::None
    }

    pub(crate) fn open_speech(&self, phone: u64, id: u64, format: PcmFormat) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) {
            return;
        }
        self.timeline(
            "phone->app",
            "speech.open",
            || json!({"rate":format.sample_rate,"resume":state.resume_reply}),
        );
        let resume_reply = state.resume_reply;
        if resume_reply
            && state
                .stream
                .as_ref()
                .is_some_and(|stream| stream.stopped && !stream.duplex)
        {
            // Keep one completed segment ahead of the replacement player.
            if state.previous.is_none() {
                state.previous = Some((state.stream.take().expect("completed reply"), state.writer.take()));
            } else {
                state.discard_current(self);
            }
        } else {
            if state.assistant == Phase::Reply {
                state.closing_mic = true;
            }
            if !state.duplex.stopped() {
                state.cancel(self);
            }
        }
        state.resume_reply = false;
        state.stream = Some(Stream {
            id,
            format,
            recorder: false,
            duplex: self.assistant_mode() == AssistantMode::VrFullDuplex,
            stopped: false,
            pcm: VecDeque::new(),
        });
        if resume_reply
            || ((self.assistant_mode() == AssistantMode::VrFullDuplex || state.can_resume_ch4())
                && state.mode.entity == EntityEnum::Controller
                && state.mode.mode == SpeechMode::Speaking)
        {
            state.phase = Phase::Reply;
        } else if state.mode.entity == EntityEnum::Controller && state.mode.mode == SpeechMode::RecognizingSpeech {
            state.enter_listen();
        }
        self.arbiter().wake();
    }

    pub(crate) fn phone_call_mode(&self, phone: u64, active: bool) -> bool {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) || state.phone_call == active {
            return false;
        }
        let hangup = state.phone_call && !active;
        self.timeline("phone->app", "phone.call", || json!({"active":active}));
        state.phone_call = active;
        let next = if active { PhoneState::Active } else { PhoneState::Idle };
        if state.phone_states.back() != Some(&next) {
            state.phone_states.push_back(next);
        }
        self.arbiter().wake();
        hangup
    }

    pub(crate) fn speech_mode(&self, phone: u64, mode: SpeechState) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) || state.mode == mode {
            return;
        }
        self.timeline(
            "phone->app",
            "speech.mode",
            || json!({"mode":format!("{:?}",mode.mode),"entity":format!("{:?}",mode.entity)}),
        );
        state.mode = mode;
        state.resume_reply = false;
        if self.assistant_mode() == AssistantMode::VrFullDuplex {
            match (mode.entity, mode.mode) {
                (EntityEnum::Controller, SpeechMode::RecognizingSpeech | SpeechMode::Speaking) => {
                    // A one-way SpeechRecognition player can also be playing.
                    // A direction change does not invalidate its queued audio.
                    if state.stream.is_some() {
                        state.phase = if mode.mode == SpeechMode::Speaking {
                            Phase::Reply
                        } else {
                            Phase::Listen
                        };
                    }
                }
                // A completed producer has already committed its final samples to the arbiter.
                (_, SpeechMode::None) if state.duplex.stopped() => state.phase = Phase::Waiting,
                _ => state.cancel(self),
            }
            self.arbiter().wake();
            return;
        }
        if state.stream.is_none() {
            return;
        }
        match (mode.entity, mode.mode) {
            (EntityEnum::Controller, SpeechMode::RecognizingSpeech) => {
                state.cancel(self);
                if state.stream.as_ref().is_some_and(|s| !s.stopped) {
                    state.enter_listen();
                }
            }
            // Speaking before recognition is the opening prompt. Give the
            // microphone priority and retain only the listening window.
            (EntityEnum::Controller, SpeechMode::Speaking) if state.phase == Phase::Listen || state.can_resume_ch4() => {
                state.phase = Phase::Reply;
            }
            // On CH4 the mode update can precede the last MainAudio packets.
            // Keep this player only. Stop still owns the normal PCM finish.
            (_, SpeechMode::None)
                if self.assistant_mode() == AssistantMode::TtsHalfDuplex
                    && state.phase == Phase::Reply
                    && state.stream.as_ref().is_some_and(|s| !s.stopped) =>
            {
                state
                    .ch4_tail_deadline
                    .get_or_insert_with(|| Instant::now() + CH4_TAIL_IDLE);
            }
            // A completed player has already handed its final samples to
            // the session. Preserve that bounded tail across a trailing None.
            (_, SpeechMode::None) if state.phase == Phase::Reply && state.stream.as_ref().is_some_and(|s| s.stopped) => {}
            _ => state.cancel(self),
        }
        self.arbiter().wake();
    }

    pub(crate) fn stop_speech(&self, id: u64, completed: bool) {
        let mut state = self.arbiter().voice();
        if let Some(stream) = state.stream.as_mut().filter(|s| s.id == id) {
            if stream.duplex {
                state.duplex.finish(self, id, completed);
                state.stream = None;
                state.phase = Phase::Waiting;
                self.arbiter().wake();
                return;
            }
            self.timeline("phone->app", "speech.stop", || json!({"completed":completed}));
            stream.stopped = true;
            state.ch4_tail_deadline = None;
            if !completed || state.phase != Phase::Reply {
                state.cancel(self);
                state.stream = None;
            } else {
                // Speaking alone can also be an opening prompt. Only resume
                // after a genuine Listen -> Reply transition in this turn.
                state.resume_reply = state.mode.mode == SpeechMode::Speaking;
            }
        }
        self.arbiter().wake();
    }

    #[cfg(test)]
    pub(crate) fn push_speech(&self, id: u64, samples: &[i16]) {
        self.arbiter().voice().push(self, id, samples);
    }
    pub(crate) fn speech_microphone(&self, id: u64, output: Option<&mut [i16]>) -> bool {
        let mut state = self.arbiter().voice();
        let Some(stream) = state.stream.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        if stream.recorder != output.is_some() {
            stream.recorder = output.is_some();
            self.arbiter().wake();
        }
        if let Some(samples) = output
            && !state.calls.blocks()
            && (state.assistant == Phase::Listen || state.duplex.active)
            && state.capturing()
        {
            self.microphone().fill(samples);
            return true;
        }
        false
    }
    pub(crate) fn call_microphone(&self, phone: u64, samples: &mut [i16]) -> bool {
        let state = self.arbiter().voice();
        if state.phone != Some(phone) || !state.calls.recording() || !state.microphone_active {
            return false;
        }
        self.microphone().fill(samples);
        true
    }
    pub(crate) fn drive_audio(&self) -> AppResult<()> {
        let cancel = {
            let state = self.arbiter().voice();
            if state.phone_call {
                Some((state.phone, "call active"))
            } else if state.calls.blocks() {
                Some((state.phone, "call active"))
            } else if state.mode.mode != SpeechMode::None {
                Some((state.phone, "speech active"))
            } else {
                None
            }
        };
        if let Some((phone, reason)) = cancel {
            self.cancel_waiting_main_audio_recovery(phone, reason);
        }
        let mut state = self.arbiter().voice();
        state.retry = None;
        state.expire_ch4_tail();
        if !self.ready() || state.releasing || state.ending_assistant {
            return Ok(());
        }
        match state.drive(self) {
            Err(error)
                if matches!(
                    error.downcast_ref::<mpsc::error::TrySendError<HostCommand>>(),
                    Some(mpsc::error::TrySendError::Full(_))
                ) =>
            {
                let role = if state.calls.busy() { Role::Telephony } else { Role::Speech };
                self.audio(role).full.fetch_add(1, Ordering::Relaxed);
                log::debug!("retry OpenLife audio transition: {error:#?}");
                state.retry = Some(Instant::now() + Duration::from_millis(5));
                Ok(())
            }
            result => result,
        }
    }
    pub(crate) async fn release_recorder(&self) -> AppResult<()> {
        let handle = self
            .session()
            .ok_or("OpenLife session unavailable during recorder release")?;
        if self.interrupt_probe("主程序正在停止") {
            while self.probe_running() {
                self.drive_audio()?;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        self.shutdown_call(&handle).await?;
        let (assistant, before, command) = {
            let state = self.arbiter().voice();
            if state.ending_assistant || state.ch4_finished || state.assistant != Phase::Waiting || state.duplex.active {
                (
                    true,
                    state.assistant_releases,
                    (!state.ending_assistant).then_some(HostCommand::Assistant(AssistantCommand::End)),
                )
            } else if state.releasing || state.external_recording {
                (false, state.releases, (!state.releasing).then_some(HostCommand::Microphone(false)))
            } else {
                return Ok(());
            }
        };
        if let Some(cmd) = command {
            handle.send(cmd).await?;
        }
        loop {
            let notified = self.arbiter().changed.notified();
            {
                let state = self.arbiter().voice();
                let completed = if assistant { state.assistant_releases } else { state.releases };
                if completed != before && !state.microphone_active {
                    break;
                }
            }
            notified.await;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) struct MicrophoneRequest(CarManager);
#[cfg(test)]
impl Drop for MicrophoneRequest {
    fn drop(&mut self) {
        self.0.arbiter().voice().requests -= 1;
        self.0.arbiter().wake();
    }
}

// A paused, failed or cancelled RTP producer releases only its own request.
pub(super) struct RecorderRequest<'a> {
    link: &'a CarManager,
    phone: u64,
    id: u64,
    role: Role,
    armed: bool,
}
impl<'a> RecorderRequest<'a> {
    pub(super) fn new(link: &'a CarManager, phone: u64, id: u64, role: Role) -> Self {
        Self {
            link,
            phone,
            id,
            role,
            armed: false,
        }
    }
    pub(super) fn read(&mut self, elapsed: Duration, samples: &mut [i16]) -> bool {
        if elapsed < Duration::from_millis(self.link.config().mic_after_tips_ms.into()) {
            return false;
        }
        if matches!(self.role, Role::Speech) {
            self.armed = true;
            return self.link.speech_microphone(self.id, Some(samples));
        }
        if !self.armed {
            let mut state = self.link.arbiter().voice();
            if state.phone != Some(self.phone) {
                return false;
            }
            if matches!(self.role, Role::Telephony) {
                state.request_call_mic(self.link);
            } else {
                state.requests += 1;
            }
            self.armed = true;
            self.link.arbiter().wake();
        }
        if matches!(self.role, Role::Telephony) {
            return self.link.call_microphone(self.phone, samples);
        }
        let state = self.link.arbiter().voice();
        if state.phone == Some(self.phone) && state.external_recording && state.capturing() {
            self.link.microphone().fill(samples);
            return true;
        }
        false
    }
    pub(super) fn pause(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if matches!(self.role, Role::Speech) {
            self.link.speech_microphone(self.id, None);
        } else {
            let mut state = self.link.arbiter().voice();
            if state.phone == Some(self.phone) {
                if matches!(self.role, Role::Telephony) {
                    state.calls.pause(self.link);
                } else {
                    state.requests -= 1;
                }
                self.link.arbiter().wake();
            }
        }
    }
}
impl Drop for RecorderRequest<'_> {
    fn drop(&mut self) {
        self.pause();
    }
}

impl Voice {
    fn can_resume_ch4(&self) -> bool {
        self.ch4_finished && !self.closing_mic
    }
    fn enter_listen(&mut self) {
        self.listen_epoch += 1;
        self.phase = Phase::Listen;
    }
    fn retire_microphone(&mut self, arbiter: &AudioArbiter) {
        self.closing_mic |= self.external_recording || self.assistant != Phase::Waiting || self.duplex.active;
        arbiter.microphone.clear();
    }
    fn external_mic(&self) -> bool {
        self.requests != 0 || self.diagnostic
    }
    fn listening(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|s| s.recorder && (self.phase == Phase::Listen || (s.duplex && self.phase == Phase::Reply)))
    }
    fn wants_mic(&self) -> bool {
        self.external_mic() || self.listening() || self.calls.requested()
    }
    fn capturing(&self) -> bool {
        if !self.microphone_active {
            return false;
        }
        if self.calls.blocks() {
            return self.calls.recording();
        }
        self.recording
            && !self.closing_mic
            && if self.duplex.active {
                self.listening() && !self.external_mic()
            } else {
                self.assistant != Phase::Listen || self.listening()
            }
    }
    fn blocks_voice(&self) -> bool {
        self.phase != Phase::Waiting
            || self.releasing
            || self.ending_assistant
            || self.owner == SIRI
            || self.calls.blocks()
            || self.duplex.busy()
    }
    fn end_prompt(&mut self, link: &CarManager, reason: &'static str) {
        if self.owner != 0 && self.owner != SIRI {
            link.prompt_interrupted(reason);
            link.sink().navi(Navi::Ended);
            link.timeline("app->MD", "navi.ended", || json!({"reason":reason,"stage":"submitted"}));
            if let Some((role, writer)) = self.prompt_writer.take() {
                link.audio(role)
                    .dropped
                    .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
            }
            self.owner = 0;
        }
    }
    fn expire_ch4_tail(&mut self) {
        if self
            .ch4_tail_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.ch4_tail_deadline = None;
            self.stream.as_mut().expect("CH4 reply player").stopped = true;
        }
    }
    fn cancel(&mut self, link: &CarManager) {
        self.ch4_tail_deadline = None;
        self.resume_reply = false;
        if self.duplex.playing() {
            self.duplex.discard(link);
        }
        if let Some((stream, writer)) = self.previous.take() {
            let n = stream.pcm.len() + writer.map_or(0, |w| w.buffered_samples());
            link.audio(Role::Speech)
                .dropped
                .fetch_add(n as u64, Ordering::Relaxed);
        }
        self.discard_current(link);
        self.phase = Phase::Waiting;
    }
    fn discard_current(&mut self, link: &CarManager) {
        let mut dropped = 0;
        if let Some(stream) = &mut self.stream {
            dropped += stream.pcm.len();
            stream.pcm.clear();
        }
        if let Some(writer) = self.writer.take() {
            dropped += writer.buffered_samples();
        }
        link.audio(Role::Speech)
            .dropped
            .fetch_add(dropped as u64, Ordering::Relaxed);
    }

    fn push(&mut self, link: &CarManager, id: u64, samples: &[i16]) {
        let mut dropped = samples.len();
        if !self.calls.live()
            && let Some(stream) = self.stream.as_mut().filter(|s| s.id == id && !s.stopped)
        {
            if stream.duplex {
                let playback = Playback {
                    phone: self.phone.expect("active speech phone"),
                    id,
                    role: Role::Speech,
                    format: stream.format,
                    duplex_speech: true,
                };
                if self.phase != Phase::Waiting && self.requests == 0 {
                    self.duplex.push(link, playback, samples);
                    return;
                }
            } else {
                // Retain one configured voice window before the edge. After it,
                // preserve that prefix and one more window through the write barrier.
                let frames = stream.format.sample_rate * link.config().playback.voice_buffer_ms / 1000;
                let window = frames as usize * usize::from(stream.format.channels);
                match self.phase {
                    Phase::Waiting => {}
                    Phase::Listen => {
                        dropped = (stream.pcm.len() + samples.len()).saturating_sub(window);
                        let old = dropped.min(stream.pcm.len());
                        stream.pcm.drain(..old);
                        stream.pcm.extend(&samples[dropped - old..]);
                    }
                    Phase::Reply => {
                        if let Some(deadline) = &mut self.ch4_tail_deadline {
                            let now = Instant::now();
                            if now >= *deadline {
                                link.audio(Role::Speech)
                                    .dropped
                                    .fetch_add(samples.len() as u64, Ordering::Relaxed);
                                return;
                            }
                            *deadline = now + CH4_TAIL_IDLE;
                        }
                        let n = samples.len().min(2 * window - stream.pcm.len());
                        stream.pcm.extend(&samples[..n]);
                        dropped -= n;
                        link.arbiter().wake();
                    }
                }
            }
        }
        link.audio(Role::Speech)
            .dropped
            .fetch_add(dropped as u64, Ordering::Relaxed);
    }

    fn start_assistant(&mut self, link: &CarManager, microphone: bool) -> AppResult<()> {
        link.send_command(HostCommand::Assistant(AssistantCommand::Start { microphone }))?;
        self.ch4_finished = false;
        self.recording = microphone;
        Ok(())
    }

    fn end_assistant(&mut self, link: &CarManager) -> AppResult<()> {
        if self.assistant != Phase::Waiting || self.duplex.active {
            link.send_command(HostCommand::Assistant(AssistantCommand::End))?;
            self.assistant = Phase::Waiting;
            self.duplex.active = false;
            self.duplex.open = false;
            self.ending_assistant = true;
            self.recording = false;
            link.microphone().clear();
        }
        Ok(())
    }

    fn assistant(&mut self, link: &CarManager, next: Phase) -> AppResult<()> {
        if next == Phase::Waiting {
            return self.end_assistant(link);
        }
        if self.assistant == Phase::Waiting {
            self.start_assistant(link, next == Phase::Listen)?;
            // Start and Reply can be separated by FIFO backpressure.
            self.assistant = Phase::Listen;
        }
        if next == Phase::Listen && !self.recording {
            link.send_command(HostCommand::Assistant(AssistantCommand::Microphone(true)))?;
            self.recording = true;
        } else if next == Phase::Reply && self.assistant != Phase::Reply {
            let reply = if link.assistant_mode() == AssistantMode::TtsHalfDuplex {
                AssistantCommand::ReplyAt {
                    rate: link.config().ch4_sample_rate,
                }
            } else {
                AssistantCommand::Reply
            };
            link.send_command(HostCommand::Assistant(reply))?;
            self.recording = false;
            link.microphone().clear();
        }
        self.assistant = next;
        Ok(())
    }

    fn record(&mut self, link: &CarManager, active: bool) -> AppResult<()> {
        if active != self.external_recording {
            link.send_command(HostCommand::Microphone(active))?;
            self.ch4_finished = false;
            self.external_recording = active;
            self.recording = active;
            if !active {
                self.releasing = true;
                link.microphone().clear();
            }
        }
        Ok(())
    }
    fn drive_phone_states(&mut self, link: &CarManager, allow_idle: bool) -> AppResult<()> {
        while let Some(&next) = self.phone_states.front() {
            if next == PhoneState::Idle && (!allow_idle || self.calls.pending_start()) {
                break;
            }
            link.send_command(HostCommand::PhoneState(next))?;
            self.phone_states.pop_front();
            self.phone_md_dirty = next != PhoneState::Reset;
        }
        Ok(())
    }

    fn drive(&mut self, link: &CarManager) -> AppResult<()> {
        if self.probe.is_some() {
            return self.drive_probe(link);
        }
        let negotiated = link.voice_ready();
        if negotiated {
            self.drive_phone_states(link, false)?;
        }
        if self.calls.busy() {
            self.drive_call(link)?;
        }
        if negotiated {
            self.drive_phone_states(link, true)?;
        }
        if self.calls.blocks() {
            return Ok(());
        }
        if self.closing_mic {
            if self.ch4_finished {
                // A phone change cancels even a tail that MD may have already released.
                link.send_command(HostCommand::Assistant(AssistantCommand::End))?;
                self.ch4_finished = false;
            }
            self.end_assistant(link)?;
            self.record(link, false)?;
            self.closing_mic = false;
            if self.owner == SIRI {
                self.owner = 0;
            }
            link.arbiter().wake();
            return Ok(());
        }
        // DiagnosticCapture checks this same intent and drops its writer
        // and microphone before we take over. Keep the phone's single edge.
        if self.owner == DIAGNOSTIC_VOICE && (self.phase != Phase::Waiting || self.duplex.playing()) {
            return Ok(());
        }
        let external = self.external_mic();
        if (self.phase != Phase::Waiting || self.duplex.playing()) && external {
            self.cancel(link);
        }
        if !negotiated {
            self.duplex.discard(link);
        }
        let target = negotiated && self.duplex_target(link);
        if self.duplex.active && !target {
            self.end_assistant(link)?;
            return Ok(());
        }
        if self.external_recording && (!negotiated || !external) {
            self.record(link, false)?;
            return Ok(());
        }
        if target {
            return self.drive_duplex(link);
        }
        if self.phase != Phase::Waiting && self.owner != SIRI && link.assistant_mode() != AssistantMode::VrFullDuplex {
            self.end_prompt(link, "assistant");
            self.owner = SIRI;
        }
        if self.owner == SIRI {
            let target = if !negotiated {
                Phase::Waiting
            } else if self.listening() {
                Phase::Listen
            } else if self.phase == Phase::Reply {
                Phase::Reply
            } else {
                Phase::Waiting
            };
            // MD serializes TTS_END before opening the mic, even during the navigation tail.
            self.assistant(link, target)?;
            if self.phase == Phase::Waiting {
                self.owner = 0;
            }
            if self.ending_assistant {
                return Ok(());
            }
            if negotiated && self.owner == SIRI && self.phase == Phase::Reply {
                self.drain_reply(link)?;
                if self.phase == Phase::Waiting && self.owner == SIRI {
                    self.end_assistant(link)?;
                    self.owner = 0;
                }
                return Ok(());
            }
        }
        if self.owner != SIRI && negotiated {
            self.record(link, external)?;
        }
        Ok(())
    }
    fn drain_reply(&mut self, link: &CarManager) -> AppResult<()> {
        if let Some((stream, writer)) = &mut self.previous {
            if writer.is_none() {
                *writer = Some(link.assistant_writer(stream.format)?);
            }
            if drain_pcm(
                link,
                Role::Speech,
                writer.as_mut().expect("previous writer"),
                &mut stream.pcm,
                stream.format,
                true,
                &mut self.retry,
            )? {
                link.send_command(HostCommand::Assistant(AssistantCommand::ReplyEnded))?;
                self.previous = None;
                self.assistant = Phase::Listen;
                link.arbiter().wake();
            }
            return Ok(());
        }
        if self.writer.is_none() {
            let stream = self.stream.as_ref().expect("active speech stream");
            if stream.pcm.is_empty() {
                if stream.stopped {
                    self.finish_reply(link)?;
                }
                return Ok(());
            }
            self.writer = Some(link.assistant_writer(stream.format)?);
        }
        let stream = self.stream.as_mut().expect("reply stream");
        let writer = self.writer.as_mut().expect("reply writer");
        if drain_pcm(
            link,
            Role::Speech,
            writer,
            &mut stream.pcm,
            stream.format,
            stream.stopped,
            &mut self.retry,
        )? {
            self.finish_reply(link)?;
        }
        Ok(())
    }

    fn finish_reply(&mut self, link: &CarManager) -> AppResult<()> {
        if link.assistant_mode() == AssistantMode::TtsHalfDuplex {
            // Keep the writer until Finish is admitted, including for an empty reply.
            link.send_command(HostCommand::Assistant(AssistantCommand::Finish))?;
            self.assistant = Phase::Waiting;
            self.ch4_finished = true;
            self.owner = 0;
        }
        self.writer = None;
        self.stream = None;
        self.phase = Phase::Waiting;
        link.arbiter().wake();
        Ok(())
    }
}

// Bound work per tick so control edges can still make progress.
fn drain_pcm(
    link: &CarManager,
    role: Role,
    writer: &mut AssistantWriter,
    pcm: &mut VecDeque<i16>,
    format: PcmFormat,
    stopped: bool,
    retry: &mut Option<Instant>,
) -> AppResult<bool> {
    let mut flush = |writer: &mut AssistantWriter| -> AppResult<bool> {
        let ready = writer.flush(link, role)?;
        if !ready {
            *retry = Some(Instant::now() + Duration::from_millis(5));
        }
        Ok(ready)
    };
    if !flush(writer)? {
        return Ok(false);
    }
    let packet = format.bytes_for_ms(20) / 2;
    for _ in 0..2 {
        if pcm.is_empty() {
            break;
        }
        let n = packet.min(pcm.len());
        writer.writer.push(&pcm.make_contiguous()[..n])?;
        pcm.drain(..n);
        if !flush(writer)? {
            return Ok(false);
        }
    }
    if !pcm.is_empty() {
        *retry = Some(Instant::now() + Duration::from_millis(5));
        return Ok(false);
    }
    if !stopped {
        return Ok(false);
    }
    if writer.writer.stats().partial_input_samples != 0 {
        log::warn!("CarLife {role:?} ended with a split stereo frame, padding right channel with silence");
        writer.writer.push(&[0])?;
    }
    let report = writer.writer.finish()?;
    link.audio(role)
        .padded
        .fetch_add(report.padded_samples, Ordering::Relaxed);
    flush(writer)
}

impl CarManager {
    pub(crate) fn publish_audio_status(&self, monitor: &Monitor) {
        let diagnostics = monitor.diagnostics();
        let mic = self.microphone().status();
        let state = self.arbiter().voice();
        diagnostics.set_status(
            "microphone",
            json!({
                "siri_reply_channel": self.config().siri_reply_channel,
                "vr_reply_active": state.assistant == Phase::Reply || (state.duplex.active && state.duplex.open),
                "requested": state.wants_mic(),
                "commanded": state.recording || state.calls.recording(),
                "start_written": state.microphone_active,
                "prompt_active": state.prompt_active,
                "voice_releases": state.releases,
                "idle_packets": state.idle_packets,
                "queued_samples": mic.queued_samples,
                "capacity_samples": mic.capacity_samples,
                "provided_samples": mic.provided_samples,
                "silence_samples": mic.silence_samples,
                "overwritten_samples": mic.overwritten_samples,
            }),
        );
        drop(state);
        for role in [Role::Media, Role::Nav, Role::Speech, Role::Telephony, Role::Alert] {
            let stats = self.audio(role);
            diagnostics.set_status(
                &format!("audio_{role:?}"),
                json!({
                    "samples": stats.samples.load(Ordering::Relaxed),
                    "dropped_samples": stats.dropped.load(Ordering::Relaxed),
                    "padded_samples": stats.padded.load(Ordering::Relaxed),
                    "gap_samples": stats.gaps.load(Ordering::Relaxed),
                    "queue_full": stats.full.load(Ordering::Relaxed),
                }),
            );
        }
    }
}

#[cfg(test)]
#[path = "../../tests/audio_handoff.rs"]
mod audio_handoff;
#[cfg(test)]
#[path = "../../tests/audio_stop.rs"]
mod audio_stop_tests;
#[cfg(test)]
#[path = "../../tests/siri_half_duplex.rs"]
mod siri_half_duplex;
