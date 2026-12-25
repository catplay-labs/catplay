//! The phone requests streams. OpenLife reports actual microphone and prompt
//! activity, and separately acknowledges the end of a voice turn.
mod call;
mod duplex;
mod media;
mod mic;
mod probe;
mod speech;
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
use media::Media;
use mic::Mic;
pub(super) use mic::RecorderRequest;
use openlife_md::{AssistantCommand, AssistantMode, CallCommand, CallMode, HostCommand, Media as Music, Navi};
use serde_json::json;
use speech::{Phase, SIRI, Speech, drain_pcm};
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
    // Lock order: voice -> media, voice -> main_audio_recovery.inner.
    // Neither media nor main_audio_recovery ever locks voice.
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
            voice.retry.into_iter().chain(voice.speech.ch4_tail_deadline).min()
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
    fn direct_vr(self, mode: AssistantMode) -> bool {
        matches!(self.role, Role::Speech) && mode == AssistantMode::VrFullDuplex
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
struct Voice {
    phone: Option<u64>,
    owner: u64,
    prompt_writer: Option<(Role, PcmWriter)>,
    calls: Calls,
    probe: Option<Box<probe::Probe>>,
    duplex: Duplex,
    speech: Speech,
    mic: Mic,
    phone_call: bool,
    phone_active_sent: bool,
    prompt_active: bool,
    session_epoch: u64,
    retry: Option<Instant>,
}

impl AudioArbiter {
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
            } else if stream.direct_vr(state.active_assistant_mode(link)) {
                player.remember_prefix(state.speech.listen_epoch, !link.voice_ready() || state.calls.blocks());
            } else if stream.duplex_speech && (state.speech.phase == Phase::Waiting || state.speech.stream.as_ref().is_none_or(|s| s.id != stream.id)) {
                player.discard();
            } else if matches!(stream.role, Role::Nav | Role::Alert) {
                player.remember_prefix(state.speech.listen_epoch, state.blocks_voice());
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
            state.speech.listen_epoch
        };
        player.discard_old_prefix(epoch);
        if state.phone != Some(stream.phone) || !link.ready() {
            player.discard();
            return Ok(());
        }
        let assistant_mode = state.active_assistant_mode(link);
        if let Some(probe) = &mut state.probe {
            if !stream.duplex_speech && !stream.direct_vr(assistant_mode) && !matches!(stream.role, Role::Telephony) {
                probe.hold(link, stream, player);
                return Ok(());
            }
            probe.interrupt("真实音频已抢占测试");
            self.wake();
        }
        if stream.duplex_speech {
            let skip_gap = state.speech.writer.is_none() && !state.duplex.open;
            player.consume(skip_gap, |samples| state.push(link, stream.id, samples));
            return Ok(());
        }
        if matches!(stream.role, Role::Telephony) {
            let started = player.running() || player.readable() != 0;
            let cancelled = if started {
                state.play_call(link, stream, player);
                link.0.main_audio_recovery.take_waiting_locked(Some(stream.phone))
            } else {
                None
            };
            drop(state);
            if let Some(cancelled) = cancelled {
                cancelled.finish("call active");
            }
            return Ok(());
        }
        if !link.voice_ready() {
            player.discard();
            return Ok(());
        }
        if stream.direct_vr(assistant_mode) {
            if state.mic.requests != 0 || state.calls.blocks() {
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
            state.speech.ch4_finished = false;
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
            if stream.direct_vr(state.active_assistant_mode(link)) {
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
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        let mut media = arbiter.media();
        if let Some(probe) = &mut state.probe {
            probe.interrupt("手机连接已变更");
        }
        if state.phone.is_some() {
            media.retire(self);
            state.calls.retire(self);
            state.mic.requests = 0;
            state.mic.closing_mic |= state.speech.ch4_finished;
            state.duplex.discard(self);
            if !state.mic.diagnostic {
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
        state.speech.stream = None;
        state.phone = phone;
        state.speech.mode = SpeechState::default();
        state.phone_call = false;
        drop(media);
        let cancelled = self.0.main_audio_recovery.take_waiting_locked(None);
        drop(state);
        if let Some(cancelled) = cancelled {
            cancelled.finish(if phone.is_none() {
                "phone disconnected"
            } else {
                "phone switched"
            });
        }
        arbiter.wake();
    }
    fn prompt_interrupted(&self, reason: &'static str) {
        if let Some(d) = self.trace_diagnostics() {
            d.audio_boundary(crate::diagnostics::AudioPath::Navi, reason);
            d.timeline("app", "prompt.interrupted", || json!({"reason":reason}));
        }
    }
    pub(crate) fn reset_speech(&self) {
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
            .speech
            .stream
            .as_ref()
            .is_some_and(|stream| !stream.stopped && (state.speech.phase == Phase::Listen || (stream.duplex && state.speech.phase == Phase::Reply)));
        let phase = state.speech.phase;
        state.duplex.discard(self);
        state.cancel(self);
        // Live recorders retain their requests across an HU reconnect.
        *state = Voice {
            phone: state.phone,
            phone_call: state.phone_call,
            calls: state.calls.reconnect(self),
            speech: state.speech.reconnect(resume_listen, phase),
            mic: state.mic.reconnect(),
            session_epoch: state.session_epoch + 1,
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
        state.mic.microphone_active = microphone_active;
        state.prompt_active = prompt_active;
        self.arbiter().wake();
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

    pub(crate) fn with_auto_recovery_gate<R>(&self, phone: u64, f: impl FnOnce(bool) -> R) -> R {
        let state = self.arbiter().voice();
        let allowed = state.phone == Some(phone)
            && !state.phone_call
            && !state.calls.blocks()
            && state.speech.mode.mode == SpeechMode::None;
        f(allowed)
    }

    pub(crate) fn phone_call_mode(&self, phone: u64, active: bool) -> bool {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) || state.phone_call == active {
            return false;
        }
        let hangup = state.phone_call && !active;
        self.timeline("phone->app", "phone.call", || json!({"active":active}));
        state.phone_call = active;
        self.arbiter().wake();
        hangup
    }

    pub(crate) fn drive_audio(&self) -> AppResult<()> {
        let mut state = self.arbiter().voice();
        state.retry = None;
        state.speech.expire_ch4_tail();
        if !self.ready() || state.mic.releasing || state.speech.ending_assistant {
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

    pub(crate) fn publish_audio_status(&self, monitor: &Monitor) {
        let diagnostics = monitor.diagnostics();
        let mic = self.microphone().status();
        let state = self.arbiter().voice();
        diagnostics.set_status(
            "microphone",
            json!({
                "siri_reply_channel": self.config().siri_reply_channel,
                "vr_reply_active": state.speech.assistant == Phase::Reply || (state.duplex.active && state.duplex.open),
                "requested": state.wants_mic(),
                "commanded": state.mic.recording || state.calls.recording(),
                "start_written": state.mic.microphone_active,
                "prompt_active": state.prompt_active,
                "voice_releases": state.mic.releases,
                "idle_packets": state.mic.idle_packets,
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

impl Voice {
    fn blocks_voice(&self) -> bool {
        self.speech.phase != Phase::Waiting
            || self.mic.releasing
            || self.speech.ending_assistant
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

    fn drive(&mut self, link: &CarManager) -> AppResult<()> {
        if self.probe.is_some() {
            return self.drive_probe(link);
        }
        if link.ready() && self.phone_active_sent != self.phone_call {
            link.send_command(HostCommand::PhoneActive(self.phone_call))?;
            self.phone_active_sent = self.phone_call;
        }
        let negotiated = link.voice_ready();
        if self.calls.busy() {
            self.drive_call(link)?;
        }
        if self.calls.blocks() {
            return Ok(());
        }
        if self.mic.closing_mic {
            if self.speech.ch4_finished {
                // A phone change cancels even a tail that MD may have already released.
                link.send_command(HostCommand::Assistant(AssistantCommand::End))?;
                self.speech.ch4_finished = false;
            }
            self.end_assistant(link)?;
            self.record(link, false)?;
            self.mic.closing_mic = false;
            if self.owner == SIRI {
                self.owner = 0;
            }
            link.arbiter().wake();
            return Ok(());
        }
        // DiagnosticCapture checks this same intent and drops its writer
        // and microphone before we take over. Keep the phone's single edge.
        if self.owner == DIAGNOSTIC_VOICE && (self.speech.phase != Phase::Waiting || self.duplex.playing()) {
            return Ok(());
        }
        let external = self.external_mic();
        if (self.speech.phase != Phase::Waiting || self.duplex.playing()) && external {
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
        if self.mic.external_recording && (!negotiated || !external) {
            self.record(link, false)?;
            return Ok(());
        }
        if target {
            return self.drive_duplex(link);
        }
        if self.speech.phase != Phase::Waiting && self.owner != SIRI && self.active_assistant_mode(link) != AssistantMode::VrFullDuplex {
            self.end_prompt(link, "assistant");
            self.owner = SIRI;
        }
        if self.owner == SIRI {
            let target = if !negotiated {
                Phase::Waiting
            } else if self.speech.listening() {
                Phase::Listen
            } else if self.speech.phase == Phase::Reply {
                Phase::Reply
            } else {
                Phase::Waiting
            };
            // MD serializes TTS_END before opening the mic, even during the navigation tail.
            self.assistant(link, target)?;
            if self.speech.phase == Phase::Waiting {
                self.owner = 0;
            }
            if self.speech.ending_assistant {
                return Ok(());
            }
            if negotiated && self.owner == SIRI && self.speech.phase == Phase::Reply {
                self.drain_reply(link)?;
                if self.speech.phase == Phase::Waiting && self.owner == SIRI {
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
