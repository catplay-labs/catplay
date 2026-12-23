use crate::{PcmFormat, Resampler, resample::SCRATCH_SAMPLES};
use std::{error::Error, fmt, io};

pub const DEFAULT_CH4_RATE: u32 = 16_000;
pub const MEDIA_PACKET_BYTES: usize = 4096;
const NAVI_PACKET_BYTES: usize = 10_240;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Media,
    Voice,
    Navi,
    Vr,
}
pub enum Packet {
    Format(PcmFormat),
    Data { timestamp_ms: u32, data: Vec<u8> },
    Ended { timestamp_ms: u32 },
}

/// `push`/`finish` return per-call counters; `stats` returns lifetime counters.
/// All sample counts are interleaved i16 values, not PCM frames or bytes.
/// Accepted/dropped samples are output-format wire samples, including separately
/// counted tail padding. Accepted packets count DATA only, not INIT or STOP.
/// Buffered/partial/finished fields always describe the current writer state.
/// Lifetime output_samples + padded_samples equals accepted_samples +
/// dropped_samples + buffered_samples; partial input has not generated output.
/// Queue acceptance is not USB delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PcmReport {
    /// Consumed caller samples, including any retained split input frame.
    pub input_samples: u64,
    /// Resampled output before packet-tail padding.
    pub output_samples: u64,
    pub accepted_samples: u64,
    pub dropped_samples: u64,
    pub padded_samples: u64,
    pub accepted_packets: u64,
    pub dropped_packets: u64,
    /// Failed INIT/DATA/STOP enqueue attempts that returned WouldBlock.
    pub queue_full_events: u64,
    /// Output-format samples retained locally, including pending tail padding.
    pub buffered_samples: usize,
    pub partial_input_samples: usize,
    /// STOP was accepted by the sink; this is not a peer acknowledgement.
    pub finished: bool,
}

#[derive(Debug)]
pub enum PcmError {
    UnsupportedFormat(PcmFormat),
    IncompleteInputFrame {
        samples: usize,
        channels: u8,
    },
    /// A push was attempted after finishing started.
    Closed,
    Queue {
        source: io::Error,
        report: PcmReport,
    },
}
impl PcmError {
    /// Configuration/validation errors consume no new PCM and return zeros.
    pub fn report(&self) -> PcmReport {
        match self {
            Self::Queue { report, .. } => *report,
            _ => PcmReport::default(),
        }
    }
    pub fn full(&self) -> bool {
        matches!(self, Self::Queue {source, ..} if source.kind() == io::ErrorKind::WouldBlock)
    }
}
impl fmt::Display for PcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat(format) => {
                write!(f, "unsupported CarLife PCM format: {format:?}")
            }
            Self::IncompleteInputFrame { samples, channels } => write!(
                f,
                "CarLife PCM input has {samples} samples without a complete {channels}-channel frame"
            ),
            Self::Closed => write!(f, "CarLife PCM writer is finishing or finished"),
            Self::Queue { source, report } => write!(
                f,
                "CarLife PCM enqueue failed: {source}; accepted={} dropped={} buffered={}",
                report.accepted_samples, report.dropped_samples, report.buffered_samples
            ),
        }
    }
}
impl Error for PcmError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Queue { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// One producer owns INIT, DATA and STOP in order. Only one partial packet, one
/// split stereo frame and twelve resampler scratch samples are retained. An
/// output packet goes directly to the selected sink.
pub struct PcmWriter {
    send: Box<dyn FnMut(Packet) -> io::Result<()> + Send + Sync>,
    role: Role,
    input: PcmFormat,
    output: PcmFormat,
    resampler: Resampler,
    scratch: [i16; SCRATCH_SAMPLES],
    partial: [i16; 2],
    partial_len: usize,
    packet: Vec<i16>,
    packet_len: usize,
    packet_clock_frames: u64,
    finishing: bool,
    totals: PcmReport,
}
impl PcmWriter {
    /// Queues INIT immediately. `ch4_rate` is used only for Voice/Navi; use
    /// DEFAULT_CH4_RATE for the normal 16 kHz mono lane. The caller must own the
    /// selected lane exclusively until finish has succeeded (see crate docs).
    pub fn new(
        mut send: impl FnMut(Packet) -> io::Result<()> + Send + Sync + 'static,
        role: Role,
        input: PcmFormat,
        ch4_rate: u32,
    ) -> Result<Self, PcmError> {
        let output = match role {
            Role::Media => PcmFormat::MEDIA,
            Role::Vr => PcmFormat::MICROPHONE,
            Role::Voice | Role::Navi => PcmFormat {
                sample_rate: ch4_rate,
                channels: 1,
                sample_bits: 16,
            },
        };
        let resampler = Resampler::new(input, output)?;
        if let Err(source) = send(Packet::Format(output)) {
            let report = PcmReport {
                queue_full_events: u64::from(source.kind() == io::ErrorKind::WouldBlock),
                ..PcmReport::default()
            };
            return Err(PcmError::Queue { source, report });
        }
        let packet_samples = match role {
            Role::Media => MEDIA_PACKET_BYTES / 2,
            Role::Voice | Role::Vr => output.sample_rate as usize / 50,
            Role::Navi => NAVI_PACKET_BYTES / 2,
        };
        Ok(Self {
            send: Box::new(send),
            role,
            input,
            output,
            resampler,
            scratch: [0; SCRATCH_SAMPLES],
            partial: [0; 2],
            partial_len: 0,
            packet: vec![0; packet_samples],
            packet_len: 0,
            packet_clock_frames: 0,
            finishing: false,
            totals: PcmReport::default(),
        })
    }

    pub fn output_format(&self) -> PcmFormat {
        self.output
    }

    /// Consumes all samples, including a possible split stereo frame. On TX
    /// rejection, complete packets are dropped and counted, the sample clock
    /// and resampler still advance, and the first error carries the whole call's
    /// report. Never retry the same input after a queue error. This method neither
    /// waits nor removes older PCM from the sink; overflow policy belongs to the
    /// caller. Retained partial output stays strictly smaller than one packet.
    pub fn push(&mut self, samples: &[i16]) -> Result<PcmReport, PcmError> {
        if self.finishing {
            return Err(PcmError::Closed);
        }
        let before = self.totals;
        let mut first_error = None;
        self.totals.input_samples += samples.len() as u64;
        let channels = usize::from(self.input.channels);
        for sample in samples {
            self.partial[self.partial_len] = *sample;
            self.partial_len += 1;
            if self.partial_len != channels {
                continue;
            }
            self.partial_len = 0;
            let count = self
                .resampler
                .frame(&self.partial[..channels], &mut self.scratch);
            self.totals.output_samples += count as u64;
            for index in 0..count {
                self.packet[self.packet_len] = self.scratch[index];
                self.packet_len += 1;
                if self.packet_len == self.packet.len() {
                    self.send_or_drop(&mut first_error);
                }
            }
        }
        if self.role == Role::Navi && self.packet_len != 0 {
            self.send_or_drop(&mut first_error);
        }
        let report = self.since(before);
        match first_error {
            Some(source) => Err(PcmError::Queue { source, report }),
            None => Ok(report),
        }
    }

    /// Navi flushes on every push. For fixed-size streams, zero-pad the last
    /// partial packet before queuing STOP. Queue errors retain
    /// that one packet or pending STOP for a later finish call; STOP cannot pass
    /// rejected tail data. Once finishing starts, push is closed. Successful
    /// repeated finish calls are idempotent. An incomplete input stereo frame
    /// errors before closing push, so the missing sample may still be supplied.
    /// Padding does not synthesize an additional resampler FIR tail.
    pub fn finish(&mut self) -> Result<PcmReport, PcmError> {
        let before = self.totals;
        if self.totals.finished {
            return Ok(self.since(before));
        }
        if self.partial_len != 0 {
            return Err(PcmError::IncompleteInputFrame {
                samples: self.partial_len,
                channels: self.input.channels,
            });
        }
        self.finishing = true;
        if self.packet_len != 0 {
            let padding = self.packet.len() - self.packet_len;
            self.packet[self.packet_len..].fill(0);
            self.packet_len = self.packet.len();
            self.totals.padded_samples += padding as u64;
            if let Err(source) = self.try_packet() {
                return Err(PcmError::Queue {
                    source,
                    report: self.since(before),
                });
            }
        }
        if let Err(source) = self.try_enqueue(Packet::Ended {
            timestamp_ms: self.timestamp_ms(),
        }) {
            return Err(PcmError::Queue {
                source,
                report: self.since(before),
            });
        }
        self.totals.finished = true;
        Ok(self.since(before))
    }

    pub fn stats(&self) -> PcmReport {
        PcmReport {
            buffered_samples: self.packet_len,
            partial_input_samples: self.partial_len,
            ..self.totals
        }
    }

    fn since(&self, before: PcmReport) -> PcmReport {
        let mut report = self.stats();
        report.input_samples -= before.input_samples;
        report.output_samples -= before.output_samples;
        report.accepted_samples -= before.accepted_samples;
        report.dropped_samples -= before.dropped_samples;
        report.padded_samples -= before.padded_samples;
        report.accepted_packets -= before.accepted_packets;
        report.dropped_packets -= before.dropped_packets;
        report.queue_full_events -= before.queue_full_events;
        report
    }

    fn try_enqueue(&mut self, message: Packet) -> io::Result<()> {
        let result = (self.send)(message);
        if let Err(source) = &result {
            self.totals.queue_full_events += u64::from(source.kind() == io::ErrorKind::WouldBlock);
        }
        result
    }

    fn timestamp_ms(&self) -> u32 {
        (self.packet_clock_frames * 1000 / u64::from(self.output.sample_rate)) as u32
    }
    fn send_or_drop(&mut self, first_error: &mut Option<io::Error>) {
        if let Err(error) = self.try_packet() {
            self.totals.dropped_samples += self.packet_len as u64;
            self.totals.dropped_packets += 1;
            self.advance_packet();
            first_error.get_or_insert(error);
        }
    }

    fn try_packet(&mut self) -> io::Result<()> {
        let mut payload = Vec::with_capacity(self.packet_len * 2);
        for sample in &self.packet[..self.packet_len] {
            payload.extend_from_slice(&sample.to_le_bytes());
        }
        let timestamp_ms = self.timestamp_ms();
        self.try_enqueue(Packet::Data {
            timestamp_ms,
            data: payload,
        })?;
        self.totals.accepted_samples += self.packet_len as u64;
        self.totals.accepted_packets += 1;
        self.advance_packet();
        Ok(())
    }

    fn advance_packet(&mut self) {
        self.packet_clock_frames += (self.packet_len / usize::from(self.output.channels)) as u64;
        self.packet_len = 0;
    }
}
