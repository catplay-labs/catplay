use super::*;

#[derive(Default)]
pub(super) struct Mic {
    pub(super) requests: usize,
    pub(super) diagnostic: bool,
    pub(super) closing_mic: bool,
    pub(super) external_recording: bool,
    pub(super) recording: bool,
    pub(super) microphone_active: bool,
    pub(super) releasing: bool,
    pub(super) releases: u64,
    pub(super) idle_packets: u64,
}

impl Mic {
    pub(super) fn external_mic(&self) -> bool {
        self.requests != 0 || self.diagnostic
    }

    pub(super) fn reconnect(&self) -> Self {
        Self {
            requests: self.requests,
            releases: self.releases,
            idle_packets: self.idle_packets,
            ..Default::default()
        }
    }
}

impl CarManager {
    pub(crate) fn voice_released(&self) {
        let mut state = self.arbiter().voice();
        state.mic.releases += 1;
        state.mic.releasing = false;
        self.arbiter().wake();
    }

    pub(crate) fn voice_releases(&self) -> u64 {
        self.arbiter().voice().mic.releases
    }

    pub(crate) fn microphone_active(&self) -> bool {
        self.arbiter().voice().mic.microphone_active
    }

    #[cfg(test)]
    pub(crate) fn recording(&self) -> bool {
        let state = self.arbiter().voice();
        state.mic.recording || state.calls.recording()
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
        self.arbiter().voice().mic.requests += 1;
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
        if state.mic.diagnostic {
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
            state.mic.idle_packets += 1;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn diagnostic_mic(&self) -> bool {
        self.arbiter().voice().mic.diagnostic
    }

    pub(crate) fn begin_diagnostic_capture(&self) -> AppResult<()> {
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        if state.probe.is_some() || state.owner != 0 || state.speech.phase != Phase::Waiting || state.calls.blocks() || state.duplex.busy() {
            return Err("CarLife diagnostic busy: a voice session is active".into());
        }
        if state.wants_mic()
            || state.mic.microphone_active
            || state.mic.external_recording
            || state.mic.releasing
            || state.speech.ending_assistant
        {
            return Err("CarLife diagnostic busy: microphone is in use or releasing".into());
        }
        while arbiter.mic_capture.pop().is_some() {}
        arbiter.diagnostic_stats.reset();
        state.owner = DIAGNOSTIC_VOICE;
        state.mic.diagnostic = true;
        arbiter.wake();
        Ok(())
    }

    pub(crate) fn check_diagnostic_capture(&self) -> AppResult<()> {
        let state = self.arbiter().voice();
        if state.owner != DIAGNOSTIC_VOICE
            || state.mic.requests != 0
            || state.calls.blocks()
            || state.speech.phase != Phase::Waiting
            || state.duplex.playing()
        {
            return Err("CarLife diagnostic interrupted by a phone voice/microphone session".into());
        }
        Ok(())
    }

    pub(crate) fn stop_diagnostic_capture(&self) {
        let mut state = self.arbiter().voice();
        if state.mic.diagnostic {
            state.mic.diagnostic = false;
            state.retire_microphone(self.arbiter());
            self.arbiter().wake();
        }
    }

    pub(crate) fn call_microphone(&self, phone: u64, samples: &mut [i16]) -> bool {
        let state = self.arbiter().voice();
        if state.phone != Some(phone) || !state.calls.recording() || !state.mic.microphone_active {
            return false;
        }
        self.microphone().fill(samples);
        true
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
            if state.speech.ending_assistant || state.speech.ch4_finished || state.speech.assistant != Phase::Waiting || state.duplex.active {
                (
                    true,
                    state.speech.assistant_releases,
                    (!state.speech.ending_assistant).then_some(HostCommand::Assistant(AssistantCommand::End)),
                )
            } else if state.mic.releasing || state.mic.external_recording {
                (false, state.mic.releases, (!state.mic.releasing).then_some(HostCommand::Microphone(false)))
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
                let completed = if assistant {
                    state.speech.assistant_releases
                } else {
                    state.mic.releases
                };
                if completed != before && !state.mic.microphone_active {
                    break;
                }
            }
            notified.await;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) struct MicrophoneRequest(pub(super) CarManager);
#[cfg(test)]
impl Drop for MicrophoneRequest {
    fn drop(&mut self) {
        self.0.arbiter().voice().mic.requests -= 1;
        self.0.arbiter().wake();
    }
}

// A paused, failed or cancelled RTP producer releases only its own request.
pub(in crate::audio) struct RecorderRequest<'a> {
    link: &'a CarManager,
    phone: u64,
    id: u64,
    role: Role,
    armed: bool,
}
impl<'a> RecorderRequest<'a> {
    pub(in crate::audio) fn new(link: &'a CarManager, phone: u64, id: u64, role: Role) -> Self {
        Self {
            link,
            phone,
            id,
            role,
            armed: false,
        }
    }
    pub(in crate::audio) fn read(&mut self, elapsed: Duration, samples: &mut [i16]) -> bool {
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
                state.mic.requests += 1;
            }
            self.armed = true;
            self.link.arbiter().wake();
        }
        if matches!(self.role, Role::Telephony) {
            return self.link.call_microphone(self.phone, samples);
        }
        let state = self.link.arbiter().voice();
        if state.phone == Some(self.phone) && state.mic.external_recording && state.capturing() {
            self.link.microphone().fill(samples);
            return true;
        }
        false
    }
    pub(in crate::audio) fn pause(&mut self) {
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
                    state.mic.requests -= 1;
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
    pub(super) fn retire_microphone(&mut self, arbiter: &AudioArbiter) {
        self.mic.closing_mic |= self.mic.external_recording || self.speech.assistant != Phase::Waiting || self.duplex.active;
        arbiter.microphone.clear();
    }

    pub(super) fn external_mic(&self) -> bool {
        self.mic.external_mic()
    }

    pub(super) fn wants_mic(&self) -> bool {
        self.external_mic() || self.speech.listening() || self.calls.requested()
    }

    pub(super) fn capturing(&self) -> bool {
        if !self.mic.microphone_active {
            return false;
        }
        if self.calls.blocks() {
            return self.calls.recording();
        }
        self.mic.recording
            && !self.mic.closing_mic
            && if self.duplex.active {
                self.speech.listening() && !self.external_mic()
            } else {
                self.speech.assistant != Phase::Listen || self.speech.listening()
            }
    }

    pub(super) fn record(&mut self, link: &CarManager, active: bool) -> AppResult<()> {
        if active != self.mic.external_recording {
            link.send_command(HostCommand::Microphone(active))?;
            self.speech.ch4_finished = false;
            self.mic.external_recording = active;
            self.mic.recording = active;
            if !active {
                self.mic.releasing = true;
                link.microphone().clear();
            }
        }
        Ok(())
    }
}
