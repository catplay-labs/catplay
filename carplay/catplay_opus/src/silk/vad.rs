//! Stateful fixed-point SILK voice activity analysis.
use super::math::{lin2log, rshift_round, sat16, smlawb, smulwb, smulww, sqrt_approx};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VadError {
    InvalidSampleRate,
    InvalidFrameLength,
}

/// Results consumed by SILK pitch, shaping and gain analysis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Activity {
    pub speech_activity_q8: u8,
    pub input_tilt_q15: i32,
    pub input_quality_bands_q15: [i32; 4],
}

/// Caller-owned streaming state, including the adaptive noise estimator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Vad {
    analysis: [[i32; 2]; 3],
    subframe_energy: [i32; 4],
    ratio_smoothed_q8: [i32; 4],
    hp_state: i16,
    noise_level: [i32; 4],
    inverse_noise_level: [i32; 4],
    noise_bias: [i32; 4],
    counter: i32,
}

impl Default for Vad {
    fn default() -> Self {
        Self::new()
    }
}

impl Vad {
    pub const fn new() -> Self {
        // silk_VAD_Init: pink-noise bias, reciprocal energies, initial 20 dB SNR.
        Self {
            analysis: [[0; 2]; 3],
            subframe_energy: [0; 4],
            ratio_smoothed_q8: [25600; 4],
            hp_state: 0,
            noise_level: [5000, 2500, 1600, 1200],
            inverse_noise_level: [i32::MAX / 5000, i32::MAX / 2500, i32::MAX / 1600, i32::MAX / 1200],
            noise_bias: [50, 25, 16, 12],
            counter: 15,
        }
    }

    /// Analyse one internal SILK frame (8/12/16 kHz, 10 or 20 ms).
    ///
    /// PCM at the Opus API rate must first pass through the encoder front-end.
    /// Invalid input is rejected before changing any streaming state.
    pub fn analyse(&mut self, pcm: &[i16], fs_khz: u32) -> Result<Activity, VadError> {
        if !matches!(fs_khz, 8 | 12 | 16) {
            return Err(VadError::InvalidSampleRate);
        }
        let fs = fs_khz as usize;
        let n = pcm.len();
        if n != 10 * fs && n != 20 * fs {
            return Err(VadError::InvalidFrameLength);
        }
        // The layout is the upstream in-place filter-bank layout: a quarter
        // frame of scratch beyond the input. All three stages consume each
        // input pair before overwriting its storage.
        let mut bands = [0_i16; 400];
        let offsets = [0, n / 8 + n / 4, n / 2, n * 3 / 4];
        filter_bank(pcm, &mut self.analysis[0], &mut bands, offsets[3]);
        filter_bank_in_place(&mut bands, n / 2, &mut self.analysis[1], offsets[2]);
        filter_bank_in_place(&mut bands, n / 4, &mut self.analysis[2], offsets[1]);

        let low_length = n / 8;
        bands[low_length - 1] >>= 1;
        let next_hp = bands[low_length - 1];
        for i in (1..low_length).rev() {
            bands[i - 1] >>= 1;
            bands[i] = bands[i].wrapping_sub(bands[i - 1]);
        }
        bands[0] = bands[0].wrapping_sub(self.hp_state);
        self.hp_state = next_hp;

        let mut energy = [0_i32; 4];
        for b in 0..4 {
            let length = n >> (4 - b).min(3);
            let sub_length = length / 4;
            energy[b] = self.subframe_energy[b];
            let mut last = 0;
            for s in 0..4 {
                let mut sum = 0_i32;
                for i in 0..sub_length {
                    let x = i32::from(bands[offsets[b] + s * sub_length + i]) >> 3;
                    // At most 40 samples of magnitude <=4096, fits positive i32.
                    sum += x * x;
                }
                energy[b] = energy[b].saturating_add(if s == 3 { sum >> 1 } else { sum });
                last = sum;
            }
            self.subframe_energy[b] = last;
        }
        self.update_noise(&energy);

        let mut ratios_q8 = [256_i32; 4];
        let mut snr_squared = 0_i32;
        let mut input_tilt = 0_i32;
        const TILT: [i32; 4] = [30000, 6000, -12000, -12000];
        for b in 0..4 {
            let speech_energy = energy[b] - self.noise_level[b];
            if speech_energy > 0 {
                ratios_q8[b] = if energy[b] & (0xff80_0000_u32 as i32) == 0 {
                    (energy[b] << 8) / (self.noise_level[b] + 1)
                } else {
                    energy[b] / ((self.noise_level[b] >> 8) + 1)
                };
                let mut snr_q7 = lin2log(ratios_q8[b]) - 8 * 128;
                // SMLABB multiplies the signed low halves.
                let snr = i32::from(snr_q7 as i16);
                snr_squared = snr_squared.wrapping_add(snr * snr);
                if speech_energy < 1 << 20 {
                    snr_q7 = smulwb(sqrt_approx(speech_energy) << 6, snr_q7);
                }
                input_tilt = smlawb(input_tilt, TILT[b], snr_q7);
            }
        }
        let snr_db_q7 = i32::from((3 * sqrt_approx(snr_squared / 4)) as i16);
        let mut activity_q15 = sigmoid_q15(smulwb(45000, snr_db_q7) - 128);
        let input_tilt_q15 = (sigmoid_q15(input_tilt) - 16384) << 1;
        let mut speech_energy = 0_i32;
        for (b, &band_energy) in energy.iter().enumerate() {
            speech_energy += (b as i32 + 1) * ((band_energy - self.noise_level[b]) >> 4);
        }
        if n == 20 * fs {
            speech_energy >>= 1;
        }
        if speech_energy <= 0 {
            activity_q15 >>= 1;
        } else if speech_energy < 16384 {
            activity_q15 = smulwb(32768 + sqrt_approx(speech_energy << 16), activity_q15);
        }
        let speech_activity_q8 = (activity_q15 >> 7).min(255) as u8;
        let mut smooth_q16 = smulwb(4096, smulwb(activity_q15, activity_q15));
        if n == 10 * fs {
            smooth_q16 >>= 1;
        }
        let mut quality = [0_i32; 4];
        for b in 0..4 {
            self.ratio_smoothed_q8[b] = smlawb(self.ratio_smoothed_q8[b], ratios_q8[b] - self.ratio_smoothed_q8[b], smooth_q16);
            let snr_q7 = 3 * (lin2log(self.ratio_smoothed_q8[b]) - 8 * 128);
            quality[b] = sigmoid_q15((snr_q7 - 16 * 128) >> 4);
        }
        Ok(Activity {
            speech_activity_q8,
            input_tilt_q15,
            input_quality_bands_q15: quality,
        })
    }

    fn update_noise(&mut self, energy: &[i32; 4]) {
        let min_coefficient = if self.counter < 1000 {
            let coefficient = 32767 / ((self.counter >> 4) + 1);
            self.counter += 1;
            coefficient
        } else {
            0
        };
        for (k, &band_energy) in energy.iter().enumerate() {
            let nl = self.noise_level[k];
            let nrg = band_energy.saturating_add(self.noise_bias[k]);
            let inverse = i32::MAX / nrg;
            let coefficient = if nrg > nl << 3 {
                1024 >> 3
            } else if nrg < nl {
                1024
            } else {
                smulwb(smulww(inverse, nl), 1024 << 1)
            };
            self.inverse_noise_level[k] = smlawb(
                self.inverse_noise_level[k],
                inverse - self.inverse_noise_level[k],
                coefficient.max(min_coefficient),
            );
            self.noise_level[k] = (i32::MAX / self.inverse_noise_level[k]).min(0x00ff_ffff);
        }
    }
}

fn filter_pair(even: i16, odd: i16, state: &mut [i32; 2]) -> (i16, i16) {
    let input = i32::from(even) << 10;
    let y = input.wrapping_sub(state[0]);
    let x = smlawb(y, y, -24290);
    let even_out = state[0].wrapping_add(x);
    state[0] = input.wrapping_add(x);
    let input = i32::from(odd) << 10;
    let y = input.wrapping_sub(state[1]);
    let x = smulwb(y, 5394 << 1);
    let odd_out = state[1].wrapping_add(x);
    state[1] = input.wrapping_add(x);
    (
        sat16(rshift_round(odd_out.wrapping_add(even_out), 11)),
        sat16(rshift_round(odd_out.wrapping_sub(even_out), 11)),
    )
}

fn filter_bank(input: &[i16], state: &mut [i32; 2], output: &mut [i16], high: usize) {
    for (k, pair) in input.as_chunks::<2>().0.iter().enumerate() {
        let (lo, hi) = filter_pair(pair[0], pair[1], state);
        output[k] = lo;
        output[high + k] = hi;
    }
}

fn filter_bank_in_place(samples: &mut [i16], n: usize, state: &mut [i32; 2], high: usize) {
    for k in 0..n / 2 {
        let (lo, hi) = filter_pair(samples[2 * k], samples[2 * k + 1], state);
        samples[k] = lo;
        samples[high + k] = hi;
    }
}

pub(crate) fn sigmoid_q15(input: i32) -> i32 {
    const SLOPE: [i32; 6] = [237, 153, 73, 30, 12, 7];
    const POSITIVE: [i32; 6] = [16384, 23955, 28861, 31213, 32178, 32548];
    const NEGATIVE: [i32; 6] = [16384, 8812, 3906, 1554, 589, 219];
    // Clip before abs, so even i32::MIN is well-defined.
    if input <= -192 {
        return 0;
    }
    if input >= 192 {
        return 32767;
    }
    let magnitude = input.abs();
    let index = (magnitude >> 5) as usize;
    let fraction = SLOPE[index] * (magnitude & 31);
    if input < 0 {
        NEGATIVE[index] - fraction
    } else {
        POSITIVE[index] + fraction
    }
}
