//! Direct CH5 commands share the session FIFO with the half-duplex assistant.
//! Keep the microphone independent of the PCM writer, including between clips.
use super::*;

struct Output {
    stream: Playback,
    pcm: VecDeque<i16>,
    writer: Option<PcmWriter>,
    stopped: bool,
}

#[derive(Default)]
pub(super) struct Duplex {
    pub(super) active: bool,
    // The previous clip may still owe its padded tail and STOP when MainAudio reopens.
    output: VecDeque<Output>,
    // An admitted INIT still needs a STOP if the producer is cancelled.
    pub(super) open: bool,
}

impl Duplex {
    pub(super) fn playing(&self) -> bool {
        !self.output.is_empty()
    }

    pub(super) fn stopped(&self) -> bool {
        self.output.back().is_some_and(|out| out.stopped)
    }

    pub(super) fn busy(&self) -> bool {
        self.active || self.playing()
    }

    pub(super) fn discard(&mut self, link: &CarManager) {
        for out in self.output.drain(..) {
            let buffered = out.writer.map_or(0, |w| w.stats().buffered_samples);
            link.audio(out.stream.role)
                .dropped
                .fetch_add((out.pcm.len() + buffered) as u64, Ordering::Relaxed);
        }
    }

    pub(super) fn push(&mut self, link: &CarManager, stream: Playback, samples: &[i16]) {
        if let Some(old) = self.output.back()
            && old.stream.id != stream.id
        {
            if old.stream.id > stream.id || self.output.len() == 2 {
                link.audio(stream.role)
                    .dropped
                    .fetch_add(samples.len() as u64, Ordering::Relaxed);
                return;
            }
            if !old.stopped {
                self.discard(link);
            }
        }
        if self
            .output
            .back()
            .is_none_or(|out| out.stream.id != stream.id)
        {
            self.output.push_back(Output {
                stream,
                pcm: VecDeque::new(),
                writer: None,
                stopped: false,
            });
        }
        let out = self.output.back_mut().expect("active CH5 stream");
        let capacity = stream
            .format
            .bytes_for_ms(link.config().playback.voice_buffer_ms as usize)
            / 2;
        let n = samples.len().min(capacity - out.pcm.len());
        out.pcm.extend(&samples[..n]);
        link.audio(stream.role)
            .dropped
            .fetch_add((samples.len() - n) as u64, Ordering::Relaxed);
        link.arbiter().wake();
    }

    pub(super) fn finish(&mut self, link: &CarManager, id: u64, completed: bool) {
        if let Some(out) = self.output.back_mut().filter(|out| out.stream.id == id) {
            if completed {
                out.stopped = true;
            } else {
                self.discard(link);
            }
            link.arbiter().wake();
        }
    }

    pub(super) fn stop(&mut self, link: &CarManager) -> AppResult<()> {
        if self.open {
            link.send_command(HostCommand::Audio(AudioCommand::VrStop))?;
            self.open = false;
        }
        Ok(())
    }

    fn drain(&mut self, link: &CarManager, retry: &mut Option<Instant>) -> AppResult<()> {
        if self.output.front().is_none_or(|o| o.writer.is_none()) {
            self.stop(link)?;
        }
        let Some(out) = self.output.front_mut() else { return Ok(()) };
        let role = out.stream.role;
        if out.writer.is_none() {
            let writer = link.duplex_writer(out.stream.format)?;
            let format = writer.output_format();
            link.send_command(HostCommand::Audio(AudioCommand::VrInit {
                rate: format.sample_rate,
                channels: format.channels.into(),
            }))?;
            self.open = true;
            out.writer = Some(writer);
        }
        let writer = out.writer.as_mut().expect("CH5 writer initialized");
        if drain_pcm(link, role, writer, &mut out.pcm, out.stream.format, out.stopped, retry)? {
            self.output.pop_front();
            self.stop(link)?;
            link.arbiter().wake();
        }
        Ok(())
    }
}

impl Voice {
    pub(super) fn duplex_target(&self, link: &CarManager) -> bool {
        link.config().siri_reply_channel == SiriReplyChannel::Ch5Duplex && (self.listening() || self.duplex.playing())
    }

    pub(super) fn drive_duplex(&mut self, link: &CarManager) -> AppResult<()> {
        self.end_prompt(link);
        if self.prompt_active {
            return Ok(());
        }
        self.duplex.active = true;
        self.record(link, true, self.listening())?;
        self.duplex.drain(link, &mut self.retry)
    }
}
