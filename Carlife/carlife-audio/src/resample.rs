//! The streaming rational/FIR algorithm from app/src/resample.rs, with reusable
//! output storage. Integer phase and filter history survive arbitrary chunks.

use crate::{PcmError, PcmFormat};

// At most 48/8 output frames per input frame, with at most two channels.
pub(crate) const SCRATCH_SAMPLES: usize = 12;

pub struct Resampler {
    input: PcmFormat,
    output: PcmFormat,
    phase: u64,
    previous: [f64; 2],
    history: [[f64; 32]; 2],
    coefficients: [f64; 32],
    head: usize,
    filter: bool,
}

impl Resampler {
    /// Supports the same rates as the existing application resampler: 8, 16,
    /// 24, 32, 44.1 and 48 kHz, one/two channels, signed 16-bit PCM.
    pub fn new(input: PcmFormat, output: PcmFormat) -> Result<Self, PcmError> {
        for format in [input, output] {
            if ![8000, 16000, 24000, 32000, 44100, 48000].contains(&format.sample_rate)
                || !(1..=2).contains(&format.channels)
                || format.sample_bits != 16
            {
                return Err(PcmError::UnsupportedFormat(format));
            }
        }
        let mut coefficients = [0.0; 32];
        let cutoff = 0.45 * (output.sample_rate as f64 / input.sample_rate as f64).min(1.0);
        for (n, value) in coefficients.iter_mut().enumerate() {
            let x = n as f64 - 15.5;
            let sinc = (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x);
            let window = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / 31.0).cos();
            *value = sinc * window;
        }
        let sum: f64 = coefficients.iter().sum();
        for value in &mut coefficients {
            *value /= sum;
        }
        Ok(Self {
            input,
            output,
            phase: input.sample_rate as u64,
            previous: [0.0; 2],
            history: [[0.0; 32]; 2],
            coefficients,
            head: 0,
            filter: input.sample_rate > output.sample_rate,
        })
    }

    /// Replaces `output` using its existing allocation. Input must contain whole
    /// interleaved frames; invalid input leaves output and resampler untouched.
    /// The writer separately retains split stereo frames in two fixed slots.
    /// This preserves the original algorithm's sample count and FIR delay; it
    /// does not append a synthetic filter tail or compensate the 15.5-frame FIR
    /// group delay when downsampling.
    pub fn process_into(&mut self, samples: &[i16], output: &mut Vec<i16>) -> Result<(), PcmError> {
        let channels = usize::from(self.input.channels);
        if !samples.len().is_multiple_of(channels) {
            return Err(PcmError::IncompleteInputFrame {
                samples: samples.len(),
                channels: self.input.channels,
            });
        }
        output.clear();
        let frames = samples.len() / channels;
        let capacity = ((frames as u64 * u64::from(self.output.sample_rate)
            / u64::from(self.input.sample_rate))
            + 1) as usize
            * usize::from(self.output.channels);
        output.reserve(capacity);
        let mut scratch = [0; SCRATCH_SAMPLES];
        for frame in samples.chunks_exact(channels) {
            let count = self.frame(frame, &mut scratch);
            output.extend_from_slice(&scratch[..count]);
        }
        Ok(())
    }

    pub(crate) fn frame(&mut self, frame: &[i16], scratch: &mut [i16; SCRATCH_SAMPLES]) -> usize {
        if self.input == self.output {
            scratch[..frame.len()].copy_from_slice(frame);
            return frame.len();
        }
        let input_channels = usize::from(self.input.channels);
        let output_channels = usize::from(self.output.channels);
        let mut current = if output_channels == 1 {
            let sum: i32 = frame.iter().map(|v| i32::from(*v)).sum();
            [sum as f64 / input_channels as f64, 0.0]
        } else if input_channels == 1 {
            [frame[0] as f64; 2]
        } else {
            [frame[0] as f64, frame[1] as f64]
        };
        if self.filter {
            for (channel, value) in current.iter_mut().enumerate().take(output_channels) {
                self.history[channel][self.head] = *value;
                *value = (0..32)
                    .map(|n| {
                        self.history[channel][(self.head + 32 - n) % 32] * self.coefficients[n]
                    })
                    .sum();
            }
            self.head = (self.head + 1) % 32;
        }
        let mut len = 0;
        while self.phase <= u64::from(self.output.sample_rate) {
            let fraction = self.phase as f64 / self.output.sample_rate as f64;
            for (channel, value) in current.iter().enumerate().take(output_channels) {
                scratch[len] = (self.previous[channel]
                    + fraction * (*value - self.previous[channel]))
                    .round()
                    .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
                len += 1;
            }
            self.phase += u64::from(self.input.sample_rate);
        }
        self.phase -= u64::from(self.output.sample_rate);
        self.previous = current;
        len
    }
}
