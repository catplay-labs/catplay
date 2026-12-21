//! Phone demand and PCM belong here. OpenLife owns all call channels and writes.
use super::*;
use lycarplay_carlife_audio::Resampler;
use openlife_md::SessionHandle;

#[derive(Default)]
pub(super) struct Calls {
    // A new phone can start while the old End is waiting for its write acknowledgement.
    turns: VecDeque<Turn>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Pending,
    Starting,
    Active(CallMode),
    Ending,
}

#[derive(Default)]
struct Turn {
    stage: Stage,
    override_mode: Option<CallMode>,
    recorders: usize,
    microphone: bool,
    output: Option<Output>,
    // A rejected PCM stays ahead of subsequent recorder changes and End.
    pending: VecDeque<CallCommand>,
    timestamp_ms: u32,
    closing: bool,
    // Once local ownership is relinquished, MD still owes the previous
    // stream its shutdown even if the phone cancels before Start is queued.
    handoff: bool,
}

struct Output {
    stream: Playback,
    pcm: VecDeque<i16>,
    converter: Option<Resampler>,
    stopped: bool,
}

impl Voice {
    fn call_input(&mut self, link: &CarManager) -> &mut Turn {
        if self.calls.turns.back().is_none_or(|t| t.closing) {
            let mode = link.call_mode();
            let mut handoff = false;
            if mode != Some(CallMode::Muted) {
                handoff = self.owner != 0 || self.assistant != Phase::Waiting || self.external_recording || self.duplex.active;
                // MD retires the previous feeds itself. Only forget our buffered
                // samples here. In particular, don't enqueue a second STOP.
                self.cancel(link);
                self.listen_epoch += 1;
                if let Some((role, writer)) = self.prompt_writer.take() {
                    link.prompt_interrupted("call");
                    link.audio(role)
                        .dropped
                        .fetch_add(writer.stats().buffered_samples as u64, Ordering::Relaxed);
                }
                self.owner = 0;
                self.diagnostic = false;
                let mut media = link.arbiter().media();
                handoff |= media.playing.is_some();
                media.discard(link);
                media.blocked = true;
                link.microphone().clear();
            }
            self.calls.turns.push_back(Turn {
                override_mode: mode,
                handoff,
                ..Default::default()
            });
        }
        self.calls.turns.back_mut().expect("new call input")
    }

    pub(super) fn request_call_mic(&mut self, link: &CarManager) {
        let turn = self.call_input(link);
        turn.recorders += 1;
        if turn.recorders == 1 && turn.stage != Stage::Pending {
            turn.pending.push_back(CallCommand::Microphone(true));
        }
    }

    pub(super) fn play_call(&mut self, link: &CarManager, stream: Playback, player: &mut Player) {
        let turn = self.call_input(link);
        if turn
            .output
            .as_ref()
            .is_some_and(|out| out.stream.id > stream.id)
        {
            player.discard();
            return;
        }
        if turn
            .output
            .as_ref()
            .is_none_or(|out| out.stream.id != stream.id)
        {
            turn.discard_output(link);
            turn.output = Some(Output {
                stream,
                pcm: VecDeque::new(),
                converter: None,
                stopped: false,
            });
        }
        if turn.muted() {
            player.discard();
        } else {
            let out = turn.output.as_mut().expect("current call player");
            let playback = &link.config().playback;
            // The first decoded packet starts the timer. Keep the complete
            // packet that crosses the configured startup threshold too.
            let window = (playback.telephony_start_ms + 20).max(playback.voice_buffer_ms);
            let capacity = stream.format.bytes_for_ms(window as usize) / 2;
            player.consume(false, |samples| {
                let n = samples.len().min(capacity - out.pcm.len());
                out.pcm.extend(&samples[..n]);
                link.audio(Role::Telephony)
                    .dropped
                    .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
            });
        }
        link.arbiter().wake();
    }

    pub(super) fn drive_call(&mut self, link: &CarManager) -> AppResult<()> {
        let turn = self.calls.turns.front_mut().expect("pending call");
        match turn.stage {
            Stage::Pending if link.voice_ready() => {
                let microphone = turn.recorders != 0;
                link.send_command(HostCommand::Call(CallCommand::Start {
                    microphone,
                    muted: turn.muted(),
                }))?;
                turn.microphone = microphone;
                turn.stage = Stage::Starting;
                if !turn.muted() {
                    self.assistant = Phase::Waiting;
                    self.ch4_finished = false;
                    self.recording = false;
                    self.external_recording = false;
                    self.closing_mic = false;
                    self.duplex.active = false;
                    self.duplex.open = false;
                }
            }
            Stage::Active(mode) => turn.drive(link, mode, &mut self.retry)?,
            _ => {}
        }
        Ok(())
    }
}

impl Calls {
    pub(super) fn busy(&self) -> bool {
        !self.turns.is_empty()
    }
    pub(super) fn pending_start(&self) -> bool {
        self.turns.front().is_some_and(|t| t.stage == Stage::Pending)
    }
    pub(super) fn blocks(&self) -> bool {
        self.turns.iter().any(|t| !t.muted())
    }
    // Preserve a new Siri edge while a completed player drains and its
    // recorder task is being cancelled asynchronously.
    pub(super) fn live(&self) -> bool {
        self.turns
            .back()
            .is_some_and(|t| !t.closing && !t.muted() && t.output.as_ref().is_none_or(|o| !o.stopped))
    }
    pub(super) fn requested(&self) -> bool {
        self.turns.back().is_some_and(|t| t.recorders != 0)
    }
    pub(super) fn recording(&self) -> bool {
        self.turns.front().is_some_and(|t| {
            t.recorders != 0 && t.microphone && matches!(t.stage, Stage::Active(CallMode::MediaMic | CallMode::TtsMic | CallMode::VrDuplex))
        })
    }
    pub(super) fn finish(&mut self, link: &CarManager, id: u64, completed: bool) {
        let Some(turn) = self.turns.back_mut() else { return };
        if let Some(out) = turn.output.as_mut().filter(|out| out.stream.id == id) {
            out.stopped = true;
            if !completed {
                turn.discard_output(link);
            }
            self.close_if_idle(link);
            link.arbiter().wake();
        }
    }
    pub(super) fn pause(&mut self, link: &CarManager) {
        // Shutdown can complete End before the RTP task is cancelled.
        let Some(turn) = self.turns.back_mut() else { return };
        turn.recorders -= 1;
        if turn.recorders == 0 {
            // Withdraw a microphone request that has not reached the FIFO.
            // Keep rejected PCM in place, and close an admitted microphone
            // once if the downlink is still running.
            turn.pending
                .retain(|cmd| !matches!(cmd, CallCommand::Microphone(_)));
            if turn.microphone && turn.output.as_ref().is_some_and(|out| !out.stopped) {
                turn.pending.push_back(CallCommand::Microphone(false));
            }
            if !turn.muted() {
                link.microphone().clear();
            }
            self.close_if_idle(link);
        }
    }
    fn close_if_idle(&mut self, link: &CarManager) {
        let turn = self.turns.back_mut().expect("finishing call");
        if turn.recorders != 0 || turn.output.as_ref().is_some_and(|out| !out.stopped) {
            return;
        }
        turn.closing = true;
        if turn.stage == Stage::Pending && (!link.ready() || (!turn.handoff && turn.output.as_ref().is_none_or(|out| out.pcm.is_empty()))) {
            turn.discard_output(link);
            self.turns.pop_back();
            link.arbiter().media().blocked = self.blocks();
        }
    }
    pub(super) fn retire(&mut self, link: &CarManager) {
        self.turns.truncate(1);
        if let Some(turn) = self.turns.front_mut() {
            turn.discard_output(link);
            turn.pending.clear();
            turn.recorders = 0;
            turn.closing = true;
            if turn.stage == Stage::Pending && !turn.handoff {
                self.turns.clear();
            }
        }
    }
    pub(super) fn reconnect(&mut self, link: &CarManager) -> Self {
        let mut calls = Self::default();
        if let Some(mut turn) = self.turns.pop_back().filter(|t| !t.closing) {
            let stream = turn
                .output
                .as_ref()
                .filter(|o| !o.stopped)
                .map(|o| o.stream);
            turn.discard_output(link);
            calls.turns.push_back(Turn {
                override_mode: turn.override_mode,
                recorders: turn.recorders,
                output: stream.map(|stream| Output {
                    stream,
                    pcm: VecDeque::new(),
                    stopped: false,
                    converter: None,
                }),
                ..Default::default()
            });
        }
        calls
    }
}

impl Turn {
    fn muted(&self) -> bool {
        match self.stage {
            Stage::Active(mode) => mode == CallMode::Muted,
            _ => self.override_mode == Some(CallMode::Muted),
        }
    }
    fn discard_output(&mut self, link: &CarManager) {
        if let Some(out) = self.output.take() {
            link.audio(Role::Telephony)
                .dropped
                .fetch_add(out.pcm.len() as u64, Ordering::Relaxed);
        }
    }
    fn drive(&mut self, link: &CarManager, mode: CallMode, retry: &mut Option<Instant>) -> AppResult<()> {
        let handle = link
            .session()
            .ok_or("OpenLife session unavailable during call")?;
        let mut packets = 0;
        loop {
            while let Some(command) = self.pending.pop_front() {
                let mic = match command {
                    CallCommand::Microphone(on) => Some(on),
                    _ => None,
                };
                let samples = match &command {
                    CallCommand::Pcm { data, .. } => data.len() / 2,
                    _ => 0,
                };
                match handle.try_send(HostCommand::Call(command)) {
                    Ok(()) => {
                        if let Some(on) = mic {
                            self.microphone = on;
                        }
                        link.audio(Role::Telephony)
                            .samples
                            .fetch_add(samples as u64, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Full(HostCommand::Call(command))) => {
                        log::debug!("retry OpenLife call command {:?}: host FIFO full", std::mem::discriminant(&command));
                        self.pending.push_front(command);
                        link.audio(Role::Telephony)
                            .full
                            .fetch_add(1, Ordering::Relaxed);
                        *retry = Some(Instant::now() + Duration::from_millis(5));
                        return Ok(());
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(out) = &mut self.output
                && let Some(format) = mode.playback_format()
                && out.ready()
            {
                if packets == 2 {
                    *retry = Some(Instant::now() + Duration::from_millis(5));
                    return Ok(());
                }
                let data = out.packet(link, format)?;
                self.pending.push_back(CallCommand::Pcm {
                    timestamp_ms: self.timestamp_ms,
                    data,
                });
                self.timestamp_ms = self.timestamp_ms.wrapping_add(20);
                packets += 1;
                continue;
            }
            if self.closing {
                link.send_command(HostCommand::Call(CallCommand::End))?;
                self.stage = Stage::Ending;
            }
            return Ok(());
        }
    }
}

impl Output {
    fn ready(&self) -> bool {
        self.pcm.len() >= self.stream.format.bytes_for_ms(20) / 2 || (self.stopped && !self.pcm.is_empty())
    }
    fn packet(&mut self, link: &CarManager, (sample_rate, channels): (u32, u16)) -> AppResult<Vec<u8>> {
        let input = self.stream.format;
        let output = PcmFormat {
            sample_rate,
            channels: channels.try_into()?,
            sample_bits: 16,
        };
        if self.converter.is_none() {
            self.converter = Some(Resampler::new(input, output)?);
        }
        let n = self.pcm.len().min(input.bytes_for_ms(20) / 2);
        if !n.is_multiple_of(usize::from(input.channels)) {
            log::warn!("CarLife call ended with a split stereo frame, padding right channel with silence");
            self.pcm.push_back(0);
        }
        let n = self.pcm.len().min(input.bytes_for_ms(20) / 2);
        let mut samples = Vec::new();
        self.converter
            .as_mut()
            .expect("call converter")
            .process_into(&self.pcm.make_contiguous()[..n], &mut samples)?;
        self.pcm.drain(..n);
        let size = output.bytes_for_ms(20) / 2;
        link.audio(Role::Telephony)
            .padded
            .fetch_add((size - samples.len()) as u64, Ordering::Relaxed);
        samples.resize(size, 0);
        Ok(samples.into_iter().flat_map(i16::to_le_bytes).collect())
    }
}

impl CarManager {
    // The CH3 probe owns the call route until OpenLife releases it.
    pub(crate) fn admitted_call_mode(&self) -> Option<CallMode> {
        let state = self.arbiter().voice();
        if state.probe.is_some() {
            return Some(CallMode::MediaMic);
        }
        state
            .calls
            .turns
            .front()
            .and_then(|turn| turn.override_mode)
    }

    pub(crate) fn call_changed(&self, selection: Option<CallMode>) -> bool {
        let arbiter = self.arbiter();
        let mut state = arbiter.voice();
        if let Some(probe) = &mut state.probe {
            probe.call_changed(selection);
            arbiter.wake();
            return true;
        }
        // The profile can select the same route as a manual override.
        // Report the source captured at call input, even after a settings change.
        let turn = state.calls.turns.front_mut().expect("current call");
        let overridden = turn.override_mode.is_some();
        if let Some(selection) = selection {
            if turn.stage == Stage::Starting {
                turn.stage = Stage::Active(selection);
            }
        } else {
            let turn = state.calls.turns.pop_front().expect("MD released call");
            if !turn.muted() {
                arbiter.microphone.clear();
            }
        }
        arbiter.media().blocked = state.calls.blocks();
        arbiter.wake();
        overridden
    }

    // The main loop stops driving audio while it polls this future and the
    // session together. End follows all admitted commands, including Start.
    pub(super) async fn shutdown_call(&self, handle: &SessionHandle) -> AppResult<()> {
        let end = {
            let mut state = self.arbiter().voice();
            let Some(turn) = state.calls.turns.front_mut() else { return Ok(()) };
            if turn.stage == Stage::Pending {
                return Ok(());
            }
            let end = turn.stage != Stage::Ending;
            turn.stage = Stage::Ending;
            end
        };
        if end {
            handle.send(HostCommand::Call(CallCommand::End)).await?;
        }
        while self
            .arbiter()
            .voice()
            .calls
            .turns
            .front()
            .is_some_and(|t| t.stage == Stage::Ending)
        {
            self.arbiter().changed.notified().await;
        }
        Ok(())
    }
}
