use super::*;

// Bound a missing player Stop by the existing CH4 inactivity interval.
// Continuous PCM extends the deadline, regardless of reply length.
const CH4_TAIL_IDLE: Duration = Duration::from_millis(700);
pub(super) const SIRI: u64 = u64::MAX - 4;

#[derive(Default, PartialEq, Eq, Clone, Copy, Debug)]
pub(super) enum Phase {
    #[default]
    Waiting,
    Listen,
    Reply,
}

pub(super) struct Stream {
    pub(super) id: u64,
    pub(super) format: PcmFormat,
    pub(super) recorder: bool,
    pub(super) duplex: bool,
    pub(super) stopped: bool,
    pub(super) pcm: VecDeque<i16>,
}

#[derive(Default)]
pub(super) struct Speech {
    pub(super) mode: SpeechState,
    // MainAudio can reopen in the middle of one answer. Carry only the turn.
    pub(super) resume_reply: bool,
    pub(super) ch4_tail_deadline: Option<Instant>,
    // Finish is queued. Allow continuation even before MD writes the first TTS frame.
    pub(super) ch4_finished: bool,
    pub(super) stream: Option<Stream>,
    pub(super) phase: Phase,
    pub(super) listen_epoch: u64,
    pub(super) writer: Option<AssistantWriter>,
    pub(super) previous: Option<(Stream, Option<AssistantWriter>)>,
    pub(super) assistant: Phase,
    // Frozen per assistant turn so a late Auto channel_id only affects the next turn.
    pub(super) turn_mode: Option<AssistantMode>,
    pub(super) ending_assistant: bool,
    pub(super) assistant_releases: u64,
}

impl Speech {
    pub(super) fn active_assistant_mode(&self, link: &CarManager) -> AssistantMode {
        self.turn_mode.unwrap_or_else(|| link.assistant_mode())
    }

    pub(super) fn enter_listen(&mut self) {
        self.listen_epoch += 1;
        self.phase = Phase::Listen;
    }

    pub(super) fn listening(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|s| s.recorder && (self.phase == Phase::Listen || (s.duplex && self.phase == Phase::Reply)))
    }

    pub(super) fn expire_ch4_tail(&mut self) {
        if self
            .ch4_tail_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.ch4_tail_deadline = None;
            if let Some(stream) = self.stream.as_mut() {
                stream.stopped = true;
            }
        }
    }

    pub(super) fn discard_current(&mut self, link: &CarManager) {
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

    pub(super) fn reconnect(&mut self, resume_listen: bool, phase: Phase) -> Self {
        Self {
            mode: if resume_listen { self.mode } else { SpeechState::default() },
            phase: if resume_listen { phase } else { Phase::Waiting },
            stream: self.stream.take().filter(|stream| !stream.stopped),
            listen_epoch: self.listen_epoch + 1,
            assistant_releases: self.assistant_releases,
            ..Default::default()
        }
    }
}

impl CarManager {
    // A TTS reply may release the VR module mid-turn. Only MD's final
    // assistant callback completes a requested assistant shutdown.
    pub(crate) fn assistant_changed(&self, mode: Option<AssistantMode>) {
        let mut state = self.arbiter().voice();
        if let Some(mode) = mode {
            state.speech.turn_mode = Some(mode);
        } else {
            state.speech.turn_mode = None;
            state.speech.assistant_releases += 1;
            state.speech.ch4_finished = false;
            state.speech.ending_assistant = false;
        }
        self.arbiter().wake();
    }

    pub(crate) fn open_speech(&self, phone: u64, id: u64, format: PcmFormat) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) {
            return;
        }
        self.timeline(
            "phone->app",
            "speech.open",
            || json!({"rate":format.sample_rate,"resume":state.speech.resume_reply}),
        );
        let resume_reply = state.speech.resume_reply;
        if resume_reply
            && state
                .speech
                .stream
                .as_ref()
                .is_some_and(|stream| stream.stopped && !stream.duplex)
        {
            // Keep one completed segment ahead of the replacement player.
            if state.speech.previous.is_none() {
                state.speech.previous = Some((state.speech.stream.take().expect("completed reply"), state.speech.writer.take()));
            } else {
                state.speech.discard_current(self);
            }
        } else {
            if state.speech.assistant == Phase::Reply {
                state.mic.closing_mic = true;
            }
            if !state.duplex.stopped() {
                state.cancel(self);
            }
        }
        state.speech.resume_reply = false;
        let assistant_mode = state.speech.active_assistant_mode(self);
        state.speech.stream = Some(Stream {
            id,
            format,
            recorder: false,
            duplex: assistant_mode == AssistantMode::VrFullDuplex,
            stopped: false,
            pcm: VecDeque::new(),
        });
        if resume_reply
            || ((assistant_mode == AssistantMode::VrFullDuplex || state.can_resume_ch4())
                && state.speech.mode.entity == EntityEnum::Controller
                && state.speech.mode.mode == SpeechMode::Speaking)
        {
            state.speech.phase = Phase::Reply;
        } else if state.speech.mode.entity == EntityEnum::Controller && state.speech.mode.mode == SpeechMode::RecognizingSpeech {
            state.speech.enter_listen();
        }
        self.arbiter().wake();
    }

    pub(crate) fn speech_mode(&self, phone: u64, mode: SpeechState) {
        let mut state = self.arbiter().voice();
        if state.phone != Some(phone) || state.speech.mode == mode {
            return;
        }
        self.timeline(
            "phone->app",
            "speech.mode",
            || json!({"mode":format!("{:?}",mode.mode),"entity":format!("{:?}",mode.entity)}),
        );
        state.speech.mode = mode;
        state.speech.resume_reply = false;
        let assistant_mode = state.speech.active_assistant_mode(self);
        if assistant_mode == AssistantMode::VrFullDuplex {
            match (mode.entity, mode.mode) {
                (EntityEnum::Controller, SpeechMode::RecognizingSpeech | SpeechMode::Speaking) => {
                    // A one-way SpeechRecognition player can also be playing.
                    // A direction change does not invalidate its queued audio.
                    if state.speech.stream.is_some() {
                        state.speech.phase = if mode.mode == SpeechMode::Speaking {
                            Phase::Reply
                        } else {
                            Phase::Listen
                        };
                    }
                }
                // A completed producer has already committed its final samples to the arbiter.
                (_, SpeechMode::None) if state.duplex.stopped() => state.speech.phase = Phase::Waiting,
                _ => state.cancel(self),
            }
            self.arbiter().wake();
            return;
        }
        if state.speech.stream.is_none() {
            return;
        }
        match (mode.entity, mode.mode) {
            (EntityEnum::Controller, SpeechMode::RecognizingSpeech) => {
                state.cancel(self);
                if state.speech.stream.as_ref().is_some_and(|s| !s.stopped) {
                    state.speech.enter_listen();
                }
            }
            // Speaking before recognition is the opening prompt. Give the
            // microphone priority and retain only the listening window.
            (EntityEnum::Controller, SpeechMode::Speaking) if state.speech.phase == Phase::Listen || state.can_resume_ch4() => {
                state.speech.phase = Phase::Reply;
            }
            // On CH4 the mode update can precede the last MainAudio packets.
            // Keep this player only. Stop still owns the normal PCM finish.
            (_, SpeechMode::None)
                if assistant_mode == AssistantMode::TtsHalfDuplex
                    && state.speech.phase == Phase::Reply
                    && state.speech.stream.as_ref().is_some_and(|s| !s.stopped) =>
            {
                state
                    .speech
                    .ch4_tail_deadline
                    .get_or_insert_with(|| Instant::now() + CH4_TAIL_IDLE);
            }
            // A completed player has already handed its final samples to
            // the session. Preserve that bounded tail across a trailing None.
            (_, SpeechMode::None) if state.speech.phase == Phase::Reply && state.speech.stream.as_ref().is_some_and(|s| s.stopped) => {}
            _ => state.cancel(self),
        }
        self.arbiter().wake();
    }

    pub(crate) fn stop_speech(&self, id: u64, completed: bool) {
        let mut state = self.arbiter().voice();
        if let Some(stream) = state.speech.stream.as_mut().filter(|s| s.id == id) {
            if stream.duplex {
                state.duplex.finish(self, id, completed);
                state.speech.stream = None;
                state.speech.phase = Phase::Waiting;
                self.arbiter().wake();
                return;
            }
            self.timeline("phone->app", "speech.stop", || json!({"completed":completed}));
            stream.stopped = true;
            state.speech.ch4_tail_deadline = None;
            if !completed || state.speech.phase != Phase::Reply {
                state.cancel(self);
                state.speech.stream = None;
            } else {
                // Speaking alone can also be an opening prompt. Only resume
                // after a genuine Listen -> Reply transition in this turn.
                state.speech.resume_reply = state.speech.mode.mode == SpeechMode::Speaking;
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
        let Some(stream) = state.speech.stream.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        if stream.recorder != output.is_some() {
            stream.recorder = output.is_some();
            self.arbiter().wake();
        }
        if let Some(samples) = output
            && !state.calls.blocks()
            && (state.speech.assistant == Phase::Listen || state.duplex.active)
            && state.capturing()
        {
            self.microphone().fill(samples);
            return true;
        }
        false
    }
}

impl Voice {
    pub(super) fn active_assistant_mode(&self, link: &CarManager) -> AssistantMode {
        self.speech.active_assistant_mode(link)
    }

    pub(super) fn can_resume_ch4(&self) -> bool {
        self.speech.ch4_finished && !self.mic.closing_mic
    }

    pub(super) fn cancel(&mut self, link: &CarManager) {
        self.speech.ch4_tail_deadline = None;
        self.speech.resume_reply = false;
        if self.duplex.playing() {
            self.duplex.discard(link);
        }
        if let Some((stream, writer)) = self.speech.previous.take() {
            let n = stream.pcm.len() + writer.map_or(0, |w| w.buffered_samples());
            link.audio(Role::Speech)
                .dropped
                .fetch_add(n as u64, Ordering::Relaxed);
        }
        self.speech.discard_current(link);
        self.speech.phase = Phase::Waiting;
    }

    pub(super) fn push(&mut self, link: &CarManager, id: u64, samples: &[i16]) {
        let mut dropped = samples.len();
        if !self.calls.live()
            && let Some(stream) = self.speech.stream.as_mut().filter(|s| s.id == id && !s.stopped)
        {
            if stream.duplex {
                let playback = Playback {
                    phone: self.phone.expect("active speech phone"),
                    id,
                    role: Role::Speech,
                    format: stream.format,
                    duplex_speech: true,
                };
                if self.speech.phase != Phase::Waiting && self.mic.requests == 0 {
                    self.duplex.push(link, playback, samples);
                    return;
                }
            } else {
                // Retain one configured voice window before the edge. After it,
                // preserve that prefix and one more window through the write barrier.
                let frames = stream.format.sample_rate * link.config().playback.voice_buffer_ms / 1000;
                let window = frames as usize * usize::from(stream.format.channels);
                match self.speech.phase {
                    Phase::Waiting => {}
                    Phase::Listen => {
                        dropped = (stream.pcm.len() + samples.len()).saturating_sub(window);
                        let old = dropped.min(stream.pcm.len());
                        stream.pcm.drain(..old);
                        stream.pcm.extend(&samples[dropped - old..]);
                    }
                    Phase::Reply => {
                        if let Some(deadline) = &mut self.speech.ch4_tail_deadline {
                            let now = Instant::now();
                            if now >= *deadline {
                                link.audio(Role::Speech)
                                    .dropped
                                    .fetch_add(samples.len() as u64, Ordering::Relaxed);
                                return;
                            }
                            *deadline = now + CH4_TAIL_IDLE;
                        }
                        let n = samples.len().min((2 * window).saturating_sub(stream.pcm.len()));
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

    pub(super) fn start_assistant(&mut self, link: &CarManager, microphone: bool) -> AppResult<()> {
        link.send_command(HostCommand::Assistant(AssistantCommand::Start { microphone }))?;
        self.speech.turn_mode.get_or_insert_with(|| link.assistant_mode());
        self.speech.ch4_finished = false;
        self.mic.recording = microphone;
        Ok(())
    }

    pub(super) fn end_assistant(&mut self, link: &CarManager) -> AppResult<()> {
        if self.speech.assistant != Phase::Waiting || self.duplex.active {
            link.send_command(HostCommand::Assistant(AssistantCommand::End))?;
            self.speech.assistant = Phase::Waiting;
            self.duplex.active = false;
            self.duplex.open = false;
            self.speech.ending_assistant = true;
            self.mic.recording = false;
            link.microphone().clear();
        }
        Ok(())
    }

    pub(super) fn assistant(&mut self, link: &CarManager, next: Phase) -> AppResult<()> {
        if next == Phase::Waiting {
            return self.end_assistant(link);
        }
        if self.speech.assistant == Phase::Waiting {
            self.start_assistant(link, next == Phase::Listen)?;
            // Start and Reply can be separated by FIFO backpressure.
            self.speech.assistant = Phase::Listen;
        }
        if next == Phase::Listen && !self.mic.recording {
            link.send_command(HostCommand::Assistant(AssistantCommand::Microphone(true)))?;
            self.mic.recording = true;
        } else if next == Phase::Reply && self.speech.assistant != Phase::Reply {
            let reply = if self.active_assistant_mode(link) == AssistantMode::TtsHalfDuplex {
                AssistantCommand::ReplyAt {
                    rate: link.config().ch4_sample_rate,
                }
            } else {
                AssistantCommand::Reply
            };
            link.send_command(HostCommand::Assistant(reply))?;
            self.mic.recording = false;
            link.microphone().clear();
        }
        self.speech.assistant = next;
        Ok(())
    }

    pub(super) fn drain_reply(&mut self, link: &CarManager) -> AppResult<()> {
        let mode = self.active_assistant_mode(link);
        if let Some((stream, writer)) = &mut self.speech.previous {
            if writer.is_none() {
                *writer = Some(link.assistant_writer(mode, stream.format)?);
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
                self.speech.previous = None;
                self.speech.assistant = Phase::Listen;
                link.arbiter().wake();
            }
            return Ok(());
        }
        if self.speech.writer.is_none() {
            let stream = self.speech.stream.as_ref().expect("active speech stream");
            if stream.pcm.is_empty() {
                if stream.stopped {
                    self.finish_reply(link)?;
                }
                return Ok(());
            }
            self.speech.writer = Some(link.assistant_writer(mode, stream.format)?);
        }
        let stream = self.speech.stream.as_mut().expect("reply stream");
        let writer = self.speech.writer.as_mut().expect("reply writer");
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

    pub(super) fn finish_reply(&mut self, link: &CarManager) -> AppResult<()> {
        if self.active_assistant_mode(link) == AssistantMode::TtsHalfDuplex {
            // Keep the writer until Finish is admitted, including for an empty reply.
            link.send_command(HostCommand::Assistant(AssistantCommand::Finish))?;
            self.speech.assistant = Phase::Waiting;
            self.speech.ch4_finished = true;
            self.owner = 0;
        }
        self.speech.writer = None;
        self.speech.stream = None;
        self.speech.phase = Phase::Waiting;
        link.arbiter().wake();
        Ok(())
    }
}

// Bound work per tick so control edges can still make progress.
pub(super) fn drain_pcm(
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
