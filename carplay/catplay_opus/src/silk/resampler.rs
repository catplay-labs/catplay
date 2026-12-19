// Fixed SILK resamplers, preserving the reference delay and integer filters.
use super::{
    math::*,
    tables::{RESAMPLER_1_2_COEFS, RESAMPLER_2_3_COEFS, RESAMPLER_3_4_COEFS, RESAMPLER_FRAC_FIR_12},
};

// The reference interpolator combines four taps from a phase with four
// reversed taps from its mirror. Materialize all twelve windows at compile time.
static UP_FIR: [[i16; 8]; 12] = {
    let mut phases = [[0; 8]; 12];
    let mut phase = 0;
    while phase < 12 {
        let mut j = 0;
        while j < 4 {
            phases[phase][j] = RESAMPLER_FRAC_FIR_12[phase * 4 + j];
            phases[phase][7 - j] = RESAMPLER_FRAC_FIR_12[(11 - phase) * 4 + j];
            j += 1;
        }
        phase += 1;
    }
    phases
};

// The 2/3 and 3/4 filters use opposite phases for the two halves.
// Check each window once and preserve the upstream multiply-accumulate order.
// MIPS otherwise calls a variable-phase filter for each output sample.
// Let LLVM choose on other CPUs. Forcing all taps inline on RV32 regresses
// 16 -> 12 kHz conversion even though it removes the calls.
#[cfg_attr(target_arch = "mips", inline(always))]
#[cfg_attr(not(target_arch = "mips"), inline)]
fn fractional_fir(samples: &[i32], coeff: &[i16], phase: usize, fracs: usize) -> i32 {
    let x = &samples[..18];
    let left = &coeff[phase * 9..][..9];
    let right = &coeff[(fracs - 1 - phase) * 9..][..9];
    let mut sum = 0;
    for j in 0..9 {
        sum = smlawb(sum, x[j], i32::from(left[j]));
    }
    for j in 0..9 {
        sum = smlawb(sum, x[17 - j], i32::from(right[j]));
    }
    sum
}

#[inline]
fn symmetric_fir<const HALF: usize>(samples: &[i32], coeff: &[i16]) -> i32 {
    let x = &samples[..2 * HALF];
    let mut sum = 0;
    for (j, &c) in coeff[..HALF].iter().enumerate() {
        let pair = x[j].wrapping_add(x[2 * HALF - 1 - j]);
        sum = smlawb(sum, pair, i32::from(c));
    }
    sum
}

// Within the 10 ms block the Q16 increment rounds up by less than
// 480 units in total. The exact phases are twelfths, so this never
// reaches the next phase. Each millisecond ends on a cycle boundary.
fn up_cycles<const STRIDE: usize, const PHASES: usize>(buf: &[i16], count: usize, output: &mut [i16]) -> usize {
    let n = 2 * count / STRIDE * PHASES;
    for (cycle, dst) in output[..n]
        .as_chunks_mut::<PHASES>()
        .0
        .iter_mut()
        .enumerate()
    {
        let start = cycle * STRIDE;
        let x = &buf[start..start + STRIDE + 7];
        for (i, sample) in dst.iter_mut().enumerate() {
            let at = i * STRIDE / PHASES;
            let taps = &UP_FIR[i * STRIDE * 12 / PHASES % 12];
            let mut sum = 0i32;
            for j in 0..8 {
                sum = sum.wrapping_add(i32::from(x[at + j]) * i32::from(taps[j]));
            }
            *sample = sat16(rshift_round(sum, 15));
        }
    }
    n
}

#[test]
fn upsample_cycles_match_reference_phase_accumulator() {
    for (stride, phases) in [(4usize, 3usize), (2, 3), (1, 3), (1, 2), (3, 2)] {
        let step = (stride << 16).div_ceil(phases);
        for i in 0..480 {
            let index = i * step;
            assert_eq!(index >> 16, i * stride / phases);
            assert_eq!(((index & 65535) * 12) >> 16, i * stride * 12 / phases % 12);
        }
    }
}

#[expect(
    clippy::chunks_exact_to_as_chunks,
    reason = "Slice chunks reduce spills in the three-phase MIPS downsampler"
)]
fn down_cycles<const PHASES: usize>(buf: &[i32], count: usize, output: &mut [i16], coeff: &[i16]) -> usize {
    let n = count / (PHASES + 1) * PHASES;
    for (cycle, dst) in output[..n].chunks_exact_mut(PHASES).enumerate() {
        let start = cycle * (PHASES + 1);
        let x = &buf[start..start + 17 + PHASES];
        for (phase, sample) in dst.iter_mut().enumerate() {
            let sum = fractional_fir(&x[phase..], coeff, phase, PHASES);
            *sample = sat16(rshift_round(sum, 6));
        }
    }
    n
}

#[test]
fn downsample_cycles_match_reference_phase_accumulator() {
    for (input, output, phases) in [(16usize, 12usize, 3usize), (12, 8, 2), (16, 8, 1)] {
        let step = (input << 16).div_ceil(output);
        for i in 0..10 * output {
            let index = i * step;
            assert_eq!(index >> 16, i / phases * (phases + 1) + i % phases);
            assert_eq!(((index & 65535) * phases) >> 16, i % phases);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Copy,
    Up2,
    UpFir,
    DownFir {
        order: usize,
        fracs: usize,
        coefficients: &'static [i16],
    },
}
/// Decoder resampler for internal 8/12/16 kHz to API 8/12/16/24/48 kHz.
/// Each call accepts a whole number of milliseconds, as in the pinned SILK API.
#[derive(Clone, Debug)]
pub struct Resampler {
    input_khz: usize,
    output_khz: usize,
    input_delay: usize,
    mode: Mode,
    iir: [i32; 6],
    fir16: [i16; 8],
    fir32: [i32; 24],
    delay: [i16; 16],
}
/// Caller-owned FIR workspace, reusable across rate pairs and frames.
#[derive(Clone, Debug)]
pub struct ResamplerScratch {
    up: [i16; 328],
    down: [i32; 184],
}
impl ResamplerScratch {
    pub const fn new() -> Self {
        Self {
            up: [0; 328],
            down: [0; 184],
        }
    }
}
impl Default for ResamplerScratch {
    fn default() -> Self {
        Self::new()
    }
}
impl Resampler {
    pub fn new(input_rate: u32, output_rate: u32) -> Option<Self> {
        let input_index = match input_rate {
            8000 => 0,
            12000 => 1,
            16000 => 2,
            _ => return None,
        };
        let output_index = match output_rate {
            8000 => 0,
            12000 => 1,
            16000 => 2,
            24000 => 3,
            48000 => 4,
            _ => return None,
        };
        const DELAY: [[usize; 5]; 3] = [[4, 0, 2, 0, 0], [0, 9, 4, 7, 4], [0, 3, 12, 7, 7]];
        let mode = if output_rate == input_rate {
            Mode::Copy
        } else if output_rate > input_rate {
            if output_rate == 2 * input_rate { Mode::Up2 } else { Mode::UpFir }
        } else if output_rate * 4 == input_rate * 3 {
            Mode::DownFir {
                order: 18,
                fracs: 3,
                coefficients: &RESAMPLER_3_4_COEFS,
            }
        } else if output_rate * 3 == input_rate * 2 {
            Mode::DownFir {
                order: 18,
                fracs: 2,
                coefficients: &RESAMPLER_2_3_COEFS,
            }
        } else {
            Mode::DownFir {
                order: 24,
                fracs: 1,
                coefficients: &RESAMPLER_1_2_COEFS,
            }
        };
        Some(Self {
            input_khz: input_rate as usize / 1000,
            output_khz: output_rate as usize / 1000,
            input_delay: DELAY[input_index][output_index],
            mode,
            iir: [0; 6],
            fir16: [0; 8],
            fir32: [0; 24],
            delay: [0; 16],
        })
    }
    /// Convenience form using bounded stack scratch; use `process_with_scratch`
    /// to retain the workspace in caller storage.
    pub fn process(&mut self, input: &[i16], output: &mut [i16]) -> Option<usize> {
        self.process_with_scratch(input, output, &mut ResamplerScratch::new())
    }
    pub fn process_with_scratch(&mut self, input: &[i16], output: &mut [i16], scratch: &mut ResamplerScratch) -> Option<usize> {
        if input.len() < self.input_khz || !input.len().is_multiple_of(self.input_khz) {
            return None;
        }
        let count = (input.len() / self.input_khz).checked_mul(self.output_khz)?;
        if output.len() < count {
            return None;
        }
        let first = self.input_khz - self.input_delay;
        self.delay[self.input_delay..self.input_khz].copy_from_slice(&input[..first]);
        let initial = self.delay;
        self.inner(&initial[..self.input_khz], &mut output[..self.output_khz], scratch);
        self.inner(
            &input[first..first + input.len() - self.input_khz],
            &mut output[self.output_khz..count],
            scratch,
        );
        self.delay[..self.input_delay].copy_from_slice(&input[input.len() - self.input_delay..]);
        Some(count)
    }
    fn inner(&mut self, mut input: &[i16], mut output: &mut [i16], scratch: &mut ResamplerScratch) {
        match self.mode {
            Mode::Copy => output[..input.len()].copy_from_slice(input),
            Mode::Up2 => up2(&mut self.iir, input, output),
            Mode::UpFir => {
                let buf = &mut scratch.up;
                buf[..8].copy_from_slice(&self.fir16);
                while !input.is_empty() {
                    let count = input.len().min(self.input_khz * 10);
                    up2(&mut self.iir, &input[..count], &mut buf[8..8 + 2 * count]);
                    let n = match (self.input_khz, self.output_khz) {
                        (8, 12) | (16, 24) => up_cycles::<4, 3>(buf, count, output),
                        (8, 24) | (16, 48) => up_cycles::<2, 3>(buf, count, output),
                        (8, 48) => up_cycles::<1, 3>(buf, count, output),
                        (12, 48) => up_cycles::<1, 2>(buf, count, output),
                        (12, 16) => up_cycles::<3, 2>(buf, count, output),
                        _ => unreachable!(),
                    };
                    buf.copy_within(2 * count..2 * count + 8, 0);
                    input = &input[count..];
                    output = &mut output[n..];
                }
                self.fir16.copy_from_slice(&buf[..8]);
            }
            Mode::DownFir {
                order,
                fracs,
                coefficients,
            } => {
                let buf = &mut scratch.down;
                buf[..order].copy_from_slice(&self.fir32[..order]);
                while !input.is_empty() {
                    let count = input.len().min(self.input_khz * 10);
                    for i in 0..count {
                        let value = self.iir[0].wrapping_add(i32::from(input[i]) << 8);
                        buf[order + i] = value;
                        let q10 = value.wrapping_shl(2);
                        self.iir[0] = self.iir[1].wrapping_add(smulwb(q10, i32::from(coefficients[0])));
                        self.iir[1] = smulwb(q10, i32::from(coefficients[1]));
                    }
                    // Each whole millisecond contains complete phase cycles.
                    // The Q16 step for 4/3 rounds up by 2/3 of a unit. Over
                    // at most 120 outputs this cannot cross a phase boundary.
                    let n = match fracs {
                        3 => down_cycles::<3>(buf, count, output, &RESAMPLER_3_4_COEFS[2..]),
                        2 => down_cycles::<2>(buf, count, output, &RESAMPLER_2_3_COEFS[2..]),
                        _ => {
                            for (i, dst) in output[..count / 2].iter_mut().enumerate() {
                                let sum = symmetric_fir::<12>(&buf[2 * i..], &RESAMPLER_1_2_COEFS[2..]);
                                *dst = sat16(rshift_round(sum, 6));
                            }
                            count / 2
                        }
                    };
                    buf.copy_within(count..count + order, 0);
                    input = &input[count..];
                    output = &mut output[n..];
                }
                self.fir32[..order].copy_from_slice(&buf[..order]);
            }
        }
    }
}
/// Compatibility wrapper for the original decoder's fixed 24 kHz output.
#[derive(Clone, Debug)]
pub struct Resampler24k {
    inner: Resampler,
}
impl Resampler24k {
    pub fn new(input_rate: u32) -> Option<Self> {
        Some(Self {
            inner: Resampler::new(input_rate, 24000)?,
        })
    }
    pub fn process(&mut self, input: &[i16], output: &mut [i16]) -> Option<usize> {
        self.inner.process(input, output)
    }
}

pub(crate) fn up2(state: &mut [i32; 6], input: &[i16], out: &mut [i16]) {
    const COEFS: [[i32; 3]; 2] = [[1746, 14986, -26453], [6854, 25769, -9994]];
    for (i, &sample) in input.iter().enumerate() {
        for (branch, coefficients) in COEFS.iter().enumerate() {
            let mut value = i32::from(sample) << 10;
            for (k, &coefficient) in coefficients.iter().enumerate() {
                let s = branch * 3 + k;
                let difference = value.wrapping_sub(state[s]);
                let mut x = smulwb(difference, coefficient);
                if k == 2 {
                    x = x.wrapping_add(difference);
                }
                let next = state[s].wrapping_add(x);
                state[s] = value.wrapping_add(x);
                value = next;
            }
            out[2 * i + branch] = sat16(rshift_round(value, 10));
        }
    }
}

/// Reference encoder resampler from 16, 24 or 48 kHz to internal 16 kHz.
#[derive(Clone, Debug)]
pub struct Resampler16k {
    fs_khz: usize,
    iir: [i32; 2],
    fir: [i32; 36],
    delay: [i16; 48],
    input_delay: usize,
}
impl Resampler16k {
    pub fn new(input_rate: u32) -> Option<Self> {
        let (fs_khz, input_delay) = match input_rate {
            16000 => (16, 10),
            24000 => (24, 6),
            48000 => (48, 12),
            _ => return None,
        };
        Some(Self {
            fs_khz,
            input_delay,
            iir: [0; 2],
            fir: [0; 36],
            delay: [0; 48],
        })
    }
    pub fn process(&mut self, input: &[i16], output: &mut [i16]) -> Option<usize> {
        if input.len() < self.fs_khz || !input.len().is_multiple_of(self.fs_khz) {
            return None;
        }
        let count = input.len() / self.fs_khz * 16;
        if output.len() < count {
            return None;
        }
        let first = self.fs_khz - self.input_delay;
        self.delay[self.input_delay..self.fs_khz].copy_from_slice(&input[..first]);
        let initial = self.delay;
        self.inner(&initial[..self.fs_khz], &mut output[..16]);
        self.inner(&input[first..first + input.len() - self.fs_khz], &mut output[16..count]);
        self.delay[..self.input_delay].copy_from_slice(&input[input.len() - self.input_delay..]);
        Some(count)
    }
    fn inner(&mut self, mut input: &[i16], mut output: &mut [i16]) {
        if self.fs_khz == 16 {
            output[..input.len()].copy_from_slice(input);
            return;
        }
        let (order, fracs, coeff): (usize, usize, &[i16]) = if self.fs_khz == 24 {
            (18, 2, &super::tables::RESAMPLER_2_3_COEFS)
        } else {
            (36, 1, &super::tables::RESAMPLER_1_3_COEFS)
        };
        let mut buf = [0_i32; 516];
        buf[..order].copy_from_slice(&self.fir[..order]);
        let increment = (self.fs_khz as u32 * 65536).div_ceil(16);
        while !input.is_empty() {
            let count = input.len().min(self.fs_khz * 10);
            for i in 0..count {
                let value = self.iir[0].wrapping_add(i32::from(input[i]) << 8);
                buf[order + i] = value;
                let q10 = value.wrapping_shl(2);
                self.iir[0] = self.iir[1].wrapping_add(smulwb(q10, i32::from(coeff[0])));
                self.iir[1] = smulwb(q10, i32::from(coeff[1]));
            }
            let mut index = 0_u32;
            let mut n = 0;
            while index < (count as u32) << 16 {
                let p = (index >> 16) as usize;
                let sum = if order == 18 {
                    let phase = (((index & 65535) * fracs as u32) >> 16) as usize;
                    fractional_fir(&buf[p..], &coeff[2..], phase, fracs)
                } else {
                    symmetric_fir::<18>(&buf[p..], &coeff[2..])
                };
                output[n] = sat16(rshift_round(sum, 6));
                n += 1;
                index += increment;
            }
            buf.copy_within(count..count + order, 0);
            input = &input[count..];
            output = &mut output[n..];
        }
        self.fir[..order].copy_from_slice(&buf[..order]);
    }
}
