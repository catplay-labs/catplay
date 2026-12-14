//! The phone requests streams. OpenLife reports actual microphone and prompt
//! activity, and separately acknowledges the end of a voice turn.
use super::{AudioMetrics, Role, audio_proxy::Player};
use crate::{
    AppResult,
    config::{Config, SiriReplyChannel, TelephonyMode},
    diagnostics::{monitor::Monitor, probes::MicMeasurements},
    proxy_rpc::car_manager::CarManager,
};
use bytes::Bytes;
use catplay_carplay::modes::{EntityEnum, SpeechMode, SpeechState};
use crossbeam_queue::ArrayQueue;
use lycarplay_carlife_audio::{MicrophoneInput, PcmError, PcmFormat, PcmWriter, Role as PcmRole};
use openlife_md::{AssistantCommand, AudioCommand, HostCommand, Media as Music, Navi, VrStatus};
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
        let retry = self.voice().retry;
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
    fn media(self, link: &CarManager) -> bool {
        matches!(self.role, Role::Media)
            || (matches!(self.role, Role::Telephony) && link.config().telephony_mode == TelephonyMode::DuplexCh3Ch5)
    }
    fn token(self) -> u64 {
        let priority = match self.role {
            Role::Nav => 1,
            Role::Alert => 2,
            Role::Speech => 3,
            Role::Telephony => 4,
            Role::Media => unreachable!("CH3 has no voice token"),
        };
        self.id << 3 | priority
    }
}

#[derive(Default)]
struct Media {
    phone: Option<u64>,
    music: Option<u64>,
    call: Option<u64>,
    playing: Option<(u64, PcmWriter)>,
    generation: u64,
}
impl Media {
    fn call_active(&self) -> bool {
        self.playing
            .as_ref()
            .is_some_and(|(id, _)| self.call == Some(*id))
    }
    fn retire(&mut self, link: &CarManager) {
        if let Some((id, writer)) = self.playing.take() {
            let role = if self.call == Some(id) { Role::Telephony } else { Role::Media };
            link.audio(role)
                .dropped
                .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
            link.sink().media(Music::Ended);
        }
        self.generation += 1;
    }
    fn play(&mut self, link: &CarManager, stream: Playback, player: &mut Player) -> AppResult<()> {
        player.discard_old_prefix(self.generation);
        let call = matches!(stream.role, Role::Telephony);
        let latest = if call { self.call } else { self.music };
        if self.phone != Some(stream.phone) || latest.is_some_and(|id| id > stream.id) || !link.ready() {
            player.discard();
            return Ok(());
        }
        if let Some((id, writer)) = &mut self.playing
            && *id == stream.id
        {
            player.play(writer);
            return Ok(());
        }
        if player.readable() == 0 {
            return Ok(());
        }
        if !call {
            self.music = Some(stream.id);
            if self.call_active() {
                player.discard();
                return Ok(());
            }
        }
        if call || self.playing.is_some() {
            self.retire(link);
        }
        if call {
            self.call = Some(stream.id);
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
    stopped: bool,
    pcm: VecDeque<i16>,
}

struct CallStart {
    stream: Playback,
    pcm: Vec<i16>,
    stopped: bool,
}

#[derive(Default)]
struct Voice {
    phone: Option<u64>,
    owner: u64,
    prompt_writer: Option<(Role, PcmWriter)>,
    call: Option<CallStart>,
    call_mics: usize,
    requests: usize,
    diagnostic: bool,
    closing_mic: bool,
    mode: SpeechState,
    // MainAudio can reopen in the middle of one answer. Carry only the turn.
    resume_reply: bool,
    stream: Option<Stream>,
    phase: Phase,
    listen_epoch: u64,
    writer: Option<PcmWriter>,
    assistant: Phase,
    module_running: bool,
    recording: bool,
    microphone_active: bool,
    prompt_active: bool,
    prompt: bool,
    releasing: bool,
    releases: u64,
    idle_packets: u64,
    retry: Option<Instant>,
}

impl AudioArbiter {
    pub(super) fn before_start(&self, link: &CarManager, stream: Playback, player: &mut Player) {
        if !link.ready() {
            player.discard();
        } else if matches!(stream.role, Role::Media) {
            let media = self.media();
            player.remember_prefix(media.generation, media.call_active());
        } else {
            let state = self.voice();
            if stream.duplex_speech && (state.phase == Phase::Waiting || state.stream.as_ref().is_none_or(|s| s.id != stream.id)) {
                player.discard();
            } else if matches!(stream.role, Role::Nav | Role::Alert) {
                player.remember_prefix(state.listen_epoch, state.blocks_voice());
            }
        }
    }
    pub(super) fn play(&self, link: &CarManager, stream: Playback, player: &mut Player) -> AppResult<()> {
        if matches!(stream.role, Role::Media) {
            return self.media().play(link, stream, player);
        }
        let mut state = self.voice();
        player.discard_old_prefix(state.listen_epoch);
        if state.phone != Some(stream.phone) || !link.ready() {
            player.discard();
            return Ok(());
        }
        if stream.duplex_speech {
            player.consume(state.writer.is_none(), |samples| state.push(link, stream.id, samples));
            return Ok(());
        }
        let call = matches!(stream.role, Role::Telephony);
        if call && link.config().telephony_mode == TelephonyMode::Muted {
            player.discard();
            return Ok(());
        }
        if call && player.readable() != 0 {
            state.resume_reply = false;
            if state.phase != Phase::Waiting {
                state.cancel(link);
                self.wake();
            }
        }
        if stream.media(link) {
            return self.media().play(link, stream, player);
        }
        if !link.voice_ready() {
            player.discard();
            return Ok(());
        }
        let token = stream.token();
        if call && (state.blocks_voice() || (state.owner != 0 && state.owner != token)) {
            if player.readable() != 0 {
                state.buffer_call(link, stream, player);
                self.wake();
            }
            return Ok(());
        }
        if state.blocks_voice() || (token & 7) < (state.owner & 7) {
            player.discard();
            return Ok(());
        }
        if state.owner != token {
            if player.readable() == 0 {
                return Ok(());
            }
            state.end_prompt(link);
            let writer = link.pcm_writer(PcmRole::Voice, stream.format)?;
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
        if stream.duplex_speech {
            link.stop_speech(stream.id, completed);
        } else if stream.media(link) {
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
            if let Some(call) = state.call.as_mut().filter(|c| c.stream.id == stream.id) {
                call.stopped = true;
                self.wake();
            }
            if state.owner == stream.token() {
                state.owner = 0;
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
        if state.phone.is_some() {
            media.retire(self);
            state.call = None;
            state.call_mics = 0;
            if !state.diagnostic {
                state.retire_microphone(arbiter);
            }
            if state.owner != SIRI && state.owner != DIAGNOSTIC_VOICE {
                state.end_prompt(self);
            }
        }
        *media = Media {
            phone,
            generation: media.generation,
            ..Default::default()
        };
        state.cancel(self);
        state.stream = None;
        state.phone = phone;
        state.mode = SpeechState::default();
        arbiter.wake();
    }
    pub(crate) fn reset_speech(&self) {
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        arbiter.microphone.clear();
        // The phone may keep listening without sending another mode change.
        let resume_listen = state.phase == Phase::Listen && state.stream.as_ref().is_some_and(|stream| !stream.stopped);
        state.cancel(self);
        // Live recorders retain their requests across an HU reconnect.
        *state = Voice {
            phone: state.phone,
            mode: if resume_listen { state.mode } else { SpeechState::default() },
            phase: if resume_listen { Phase::Listen } else { Phase::Waiting },
            call_mics: state.call_mics,
            requests: state.requests,
            stream: state.stream.take().filter(|stream| !stream.stopped),
            listen_epoch: state.listen_epoch + 1,
            releases: state.releases,
            idle_packets: state.idle_packets,
            ..Default::default()
        };
        let mut media = arbiter.media();
        media.playing = None;
        media.generation += 1;
    }
    pub(crate) fn audio_state(&self, microphone_active: bool, prompt_active: bool) {
        let mut state = self.arbiter().voice();
        state.microphone_active = microphone_active;
        state.prompt_active = prompt_active;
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
        self.arbiter().voice().recording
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
        if state.owner != 0 || state.phase != Phase::Waiting || state.call.is_some() {
            return Err("CarLife diagnostic busy: a voice session owns Ch4".into());
        }
        if state.wants_mic() || state.microphone_active || state.module_running || state.releasing {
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
        if state.owner != DIAGNOSTIC_VOICE || state.requests != 0 || state.call_mics != 0 {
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
            state.end_prompt(self);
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
    pub(crate) fn open_speech(&self, phone: u64, id: u64, format: PcmFormat) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) {
            return;
        }
        let resume_reply = state.resume_reply;
        state.cancel(self);
        state.stream = Some(Stream {
            id,
            format,
            recorder: false,
            stopped: false,
            pcm: VecDeque::new(),
        });
        if resume_reply {
            state.phase = Phase::Reply;
        } else if state.mode.entity == EntityEnum::Controller && state.mode.mode == SpeechMode::RecognizingSpeech {
            state.enter_listen();
        }
        self.arbiter().wake();
    }

    pub(crate) fn speech_mode(&self, phone: u64, mode: SpeechState) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) || state.mode == mode {
            return;
        }
        state.mode = mode;
        state.resume_reply = false;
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
            (EntityEnum::Controller, SpeechMode::Speaking) if state.phase == Phase::Listen => {
                state.phase = Phase::Reply;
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
            stream.stopped = true;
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
            && state.assistant == Phase::Listen
            && state.capturing()
        {
            self.microphone().fill(samples);
            return true;
        }
        false
    }
    pub(crate) fn call_microphone(&self, phone: u64, samples: &mut [i16]) -> bool {
        let state = self.arbiter().voice();
        if state.phone != Some(phone) || state.assistant != Phase::Waiting || state.diagnostic || !state.capturing() {
            return false;
        }
        self.microphone().fill(samples);
        true
    }
    pub(crate) fn drive_audio(&self) -> AppResult<()> {
        let mut state = self.arbiter().voice();
        state.retry = None;
        if !self.ready() || state.releasing {
            return Ok(());
        }
        match state.drive(self) {
            Err(error)
                if matches!(
                    error.downcast_ref::<mpsc::error::TrySendError<HostCommand>>(),
                    Some(mpsc::error::TrySendError::Full(_))
                ) =>
            {
                self.audio(Role::Speech)
                    .full
                    .fetch_add(1, Ordering::Relaxed);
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
        let (before, releasing, assistant, module) = {
            let state = self.arbiter().voice();
            (state.releases, state.releasing, state.assistant, state.module_running)
        };
        if !releasing {
            if assistant != Phase::Waiting {
                handle
                    .send(HostCommand::Assistant(AssistantCommand::End))
                    .await?;
            } else if module {
                handle
                    .send(HostCommand::Audio(AudioCommand::MicEnd))
                    .await?;
                handle
                    .send(HostCommand::Audio(AudioCommand::ReportVrModule(VrStatus::Idle)))
                    .await?;
            } else {
                return Ok(());
            }
        }
        while self.voice_releases() == before || self.microphone_active() {
            self.arbiter().changed.notified().await;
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
    speech: bool,
    enabled: bool,
    armed: bool,
}
impl<'a> RecorderRequest<'a> {
    pub(super) fn new(link: &'a CarManager, phone: u64, id: u64, role: Role) -> Self {
        let enabled = !matches!(role, Role::Telephony)
            || matches!(
                link.config().telephony_mode,
                TelephonyMode::DuplexCh3Ch5 | TelephonyMode::DuplexCh4Ch5
            );
        Self {
            link,
            phone,
            id,
            speech: matches!(role, Role::Speech),
            enabled,
            armed: false,
        }
    }
    pub(super) fn read(&mut self, elapsed: Duration, samples: &mut [i16]) -> bool {
        if !self.enabled || elapsed < Duration::from_millis(self.link.config().mic_after_tips_ms.into()) {
            return false;
        }
        if self.speech {
            self.armed = true;
            return self.link.speech_microphone(self.id, Some(samples));
        }
        if !self.armed {
            let mut state = self.link.arbiter().voice();
            if state.phone != Some(self.phone) {
                return false;
            }
            state.call_mics += 1;
            self.armed = true;
            self.link.arbiter().wake();
        }
        self.link.call_microphone(self.phone, samples)
    }
    pub(super) fn pause(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if self.speech {
            self.link.speech_microphone(self.id, None);
        } else {
            let mut state = self.link.arbiter().voice();
            if state.phone == Some(self.phone) {
                state.call_mics -= 1;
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
    fn enter_listen(&mut self) {
        self.listen_epoch += 1;
        self.phase = Phase::Listen;
    }
    fn retire_microphone(&mut self, arbiter: &AudioArbiter) {
        self.closing_mic |= self.recording || self.module_running || self.assistant != Phase::Waiting;
        arbiter.microphone.clear();
    }
    fn external_mic(&self) -> bool {
        self.call_mics != 0 || self.requests != 0 || self.diagnostic
    }
    fn listening(&self) -> bool {
        self.phase == Phase::Listen && self.stream.as_ref().is_some_and(|s| s.recorder)
    }
    fn wants_mic(&self) -> bool {
        self.external_mic() || self.listening()
    }
    fn capturing(&self) -> bool {
        self.recording && self.microphone_active && !self.closing_mic && (self.assistant != Phase::Listen || self.listening())
    }
    fn blocks_voice(&self) -> bool {
        self.phase != Phase::Waiting || self.releasing || self.owner == SIRI || self.call.is_some()
    }
    fn end_prompt(&mut self, link: &CarManager) {
        if self.owner != 0 && self.owner != SIRI {
            link.sink().navi(Navi::Ended);
            if let Some((role, writer)) = self.prompt_writer.take() {
                link.audio(role)
                    .dropped
                    .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
            }
            self.owner = 0;
        }
    }
    fn buffer_call(&mut self, link: &CarManager, stream: Playback, player: &mut Player) {
        self.end_prompt(link);
        let call = self.call.get_or_insert_with(|| CallStart {
            stream,
            pcm: Vec::new(),
            stopped: false,
        });
        // Preserve the prefix through release, including room for a padded tail.
        let capacity = stream
            .format
            .bytes_for_ms((link.config().playback.voice_buffer_ms / 20 * 20) as usize)
            / 2;
        player.consume(false, |samples| {
            let n = if call.stream.id == stream.id {
                samples.len().min(capacity - call.pcm.len())
            } else {
                0
            };
            call.pcm.extend_from_slice(&samples[..n]);
            link.audio(Role::Telephony)
                .dropped
                .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        });
    }
    fn start_call(&mut self, link: &CarManager, call: CallStart) -> AppResult<()> {
        let mut writer = link.pcm_writer(PcmRole::Voice, call.stream.format)?;
        link.account(Role::Telephony, writer.push(&call.pcm)?);
        if call.stopped {
            link.finish_pcm(writer, Role::Telephony)?;
            link.arbiter().wake();
        } else {
            self.owner = call.stream.token();
            self.prompt_writer = Some((Role::Telephony, writer));
        }
        Ok(())
    }
    fn cancel(&mut self, link: &CarManager) {
        self.resume_reply = false;
        let mut dropped = 0;
        if let Some(stream) = &mut self.stream {
            dropped += stream.pcm.len();
            stream.pcm.clear();
        }
        if let Some(writer) = self.writer.take() {
            dropped += writer.stats().buffered_samples;
        }
        link.audio(Role::Speech)
            .dropped
            .fetch_add(dropped as u64, Ordering::Relaxed);
        self.phase = Phase::Waiting;
        if self.prompt {
            link.sink().navi(Navi::Ended);
            self.prompt = false;
        }
    }

    fn push(&mut self, link: &CarManager, id: u64, samples: &[i16]) {
        let mut dropped = samples.len();
        if let Some(stream) = self.stream.as_mut().filter(|s| s.id == id && !s.stopped) {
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
                    let n = samples.len().min(2 * window - stream.pcm.len());
                    stream.pcm.extend(&samples[..n]);
                    dropped -= n;
                    link.arbiter().wake();
                }
            }
        }
        link.audio(Role::Speech)
            .dropped
            .fetch_add(dropped as u64, Ordering::Relaxed);
    }

    // Commit each transition only after admission to the OpenLife command FIFO.
    fn assistant(&mut self, link: &CarManager, next: Phase) -> AppResult<()> {
        if self.assistant == next {
            return Ok(());
        }
        link.send_command(HostCommand::Assistant(match next {
            Phase::Listen => AssistantCommand::Listen,
            Phase::Reply => AssistantCommand::Reply,
            Phase::Waiting => AssistantCommand::End,
        }))?;
        self.assistant = next;
        self.recording = next == Phase::Listen;
        if !self.recording {
            link.microphone().clear();
        }
        self.releasing = next == Phase::Waiting;
        Ok(())
    }
    fn record(&mut self, link: &CarManager, active: bool) -> AppResult<()> {
        if !active && self.recording {
            link.send_command(HostCommand::Audio(AudioCommand::MicEnd))?;
            self.recording = false;
            link.microphone().clear();
        }
        if self.module_running != active {
            link.send_command(HostCommand::Audio(AudioCommand::ReportVrModule(if active {
                VrStatus::Running
            } else {
                VrStatus::Idle
            })))?;
            self.module_running = active;
            self.releasing = !active;
        }
        if active && !self.recording {
            link.send_command(HostCommand::Audio(AudioCommand::MicStart))?;
            self.recording = true;
        }
        Ok(())
    }
    fn drive(&mut self, link: &CarManager) -> AppResult<()> {
        let negotiated = link.voice_ready();
        if self.closing_mic {
            if self.assistant != Phase::Waiting {
                self.assistant(link, Phase::Waiting)?;
            } else {
                self.record(link, false)?;
            }
            self.closing_mic = false;
            if !self.releasing {
                link.arbiter().wake();
            }
            return Ok(());
        }
        // A stopped call drains before a pending recognition edge. The phone
        // may never repeat that edge, so only a live call cancels the turn.
        let external = self.external_mic();
        if self.phase != Phase::Waiting
            && (external
                || self.call.as_ref().is_some_and(|c| !c.stopped)
                || link.arbiter().media().call_active()
                || matches!(self.prompt_writer, Some((Role::Telephony, _))))
        {
            self.cancel(link);
        }
        if self.module_running && (!negotiated || !external) {
            self.record(link, false)?;
            return Ok(());
        }
        if self.phase != Phase::Waiting && self.owner != SIRI && self.call.is_none() {
            if self.owner == DIAGNOSTIC_VOICE {
                self.cancel(link);
            } else {
                self.end_prompt(link);
                self.owner = SIRI;
            }
        }
        if self.owner == SIRI {
            let target = if !negotiated || self.call.is_some() {
                Phase::Waiting
            } else if self.listening() {
                Phase::Listen
            } else if self.phase == Phase::Reply && link.config().siri_reply_channel == SiriReplyChannel::Ch5 {
                Phase::Reply
            } else {
                Phase::Waiting
            };
            if target != Phase::Waiting && self.prompt_active {
                return Ok(());
            }
            self.assistant(link, target)?;
            if self.phase == Phase::Waiting || self.call.is_some() {
                self.owner = 0;
            }
            if self.releasing {
                return Ok(());
            }
            if negotiated && self.owner == SIRI && self.phase == Phase::Reply {
                return self.drain_reply(link, target == Phase::Reply);
            }
        }
        if self.owner != SIRI && negotiated {
            if let Some(call) = self.call.take() {
                self.start_call(link, call)?;
            }
            self.record(link, external)?;
        }
        Ok(())
    }
    fn drain_reply(&mut self, link: &CarManager, reply: bool) -> AppResult<()> {
        if self.writer.is_none() {
            let stream = self.stream.as_ref().expect("active speech stream");
            if stream.pcm.is_empty() {
                if stream.stopped {
                    self.phase = Phase::Waiting;
                    self.stream = None;
                    link.arbiter().wake();
                }
                return Ok(());
            }
            let role = if reply { PcmRole::Vr } else { PcmRole::Voice };
            self.writer = Some(link.pcm_writer(role, stream.format)?);
            self.prompt = !reply;
        }
        let stream = self.stream.as_mut().expect("reply stream");
        let writer = self.writer.as_mut().expect("reply writer");
        let packet = stream.format.bytes_for_ms(20) / 2;
        // Leave command capacity for control edges while draining the existing prefix.
        for _ in 0..2 {
            if stream.pcm.is_empty() {
                break;
            }
            let n = packet.min(stream.pcm.len());
            let result = writer.push(&stream.pcm.make_contiguous()[..n]);
            stream.pcm.drain(..n); // push consumes even on queue rejection
            match result {
                Ok(report) => link.account(Role::Speech, report),
                Err(error) => return self.pcm_error(link, error),
            }
        }
        if stream.stopped && stream.pcm.is_empty() {
            link.pad_split_frame(writer, Role::Speech)?;
            match writer.finish() {
                Ok(report) => link.account(Role::Speech, report),
                Err(error) => return self.pcm_error(link, error),
            }
            self.writer = None;
            self.prompt = false;
            self.stream = None;
            self.phase = Phase::Waiting;
            link.arbiter().wake();
        } else if !stream.pcm.is_empty() {
            self.retry = Some(Instant::now() + Duration::from_millis(5));
        }
        Ok(())
    }

    fn pcm_error(&mut self, link: &CarManager, error: PcmError) -> AppResult<()> {
        if error.full() {
            link.account(Role::Speech, error.report());
            self.retry = Some(Instant::now() + Duration::from_millis(5));
            log::debug!("Siri PCM queue pressure: {error:#?}");
            return Ok(());
        }
        Err(error.into())
    }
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
                "vr_reply_active": state.assistant == Phase::Reply,
                "requested": state.wants_mic(),
                "commanded": state.recording,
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
