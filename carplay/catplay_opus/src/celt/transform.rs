//! Allocation-free, fixed-point FFT and lapped MDCT for the standard Opus mode.
//!
//! The four transform sizes cover 2.5, 5, 10 and 20 ms at 48 kHz. Other Opus
//! sample rates use the same internal mode. Tables are static and all temporary
//! storage belongs to the caller. ARMv5TE uses the same fixed-point rounding
//! as the ARM DSP implementation of the reference codec.

use crate::celt::math::{ilog2, zlog2};
#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
use crate::celt::tables::FFT_TWIDDLES;
use crate::celt::tables::{BITREV_60, BITREV_120, BITREV_240, BITREV_480, MDCT_TRIG, WINDOW};
use crate::celt::{mul16_32_q15, mul16_32_q16};
use crate::fixed::pshr32;

// Pack both signed coefficients numerically at compile time. No assumptions
// about tuple layout, target byte order or alignment of the source table.
#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
type Twiddle = i32;
#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
type Twiddle = (i16, i16);

#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
const fn twiddle(re: i16, im: i16) -> Twiddle {
    ((im as i32) << 16) | re as u16 as i32
}

#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
const fn twiddle(re: i16, im: i16) -> Twiddle {
    (re, im)
}

#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
const FFT_TWIDDLES: [Twiddle; MAX_SCRATCH] = {
    let mut result = [0; MAX_SCRATCH];
    let mut i = 0;
    while i < result.len() {
        let (re, im) = crate::celt::tables::FFT_TWIDDLES[i];
        result[i] = twiddle(re, im);
        i += 1;
    }
    result
};

// The MDCT table stores each rotation in the order (imaginary, real).
const MDCT_TWIDDLES: [Twiddle; MDCT_TRIG.len() / 2] = {
    let mut result = [twiddle(0, 0); MDCT_TRIG.len() / 2];
    let mut i = 0;
    while i < result.len() {
        result[i] = twiddle(MDCT_TRIG[2 * i + 1], MDCT_TRIG[2 * i]);
        i += 1;
    }
    result
};

/// A fixed-point complex FFT sample, layout-compatible with the C test oracle.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Complex {
    pub re: i32,
    pub im: i32,
}

impl Complex {
    pub const ZERO: Self = Self { re: 0, im: 0 };

    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self {
            re: self.re.wrapping_add(rhs.re),
            im: self.im.wrapping_add(rhs.im),
        }
    }

    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self {
            re: self.re.wrapping_sub(rhs.re),
            im: self.im.wrapping_sub(rhs.im),
        }
    }

    #[inline]
    fn scale(self, factor: i16) -> Self {
        Self {
            re: mul16_32_q15(factor, self.re),
            im: mul16_32_q15(factor, self.im),
        }
    }

    #[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
    #[inline]
    fn rotate(self, (re, im): Twiddle) -> Self {
        Self {
            re: mul16_32_q15(re, self.re).wrapping_sub(mul16_32_q15(im, self.im)),
            im: mul16_32_q15(im, self.re).wrapping_add(mul16_32_q15(re, self.im)),
        }
    }

    // SMULW and SMLAW truncate each product to Q16 independently.
    // Doubling the result after the sum preserves ARM Q15 rounding.
    #[cfg(all(target_arch = "arm", target_feature = "v5te"))]
    #[inline]
    fn rotate(self, pair: Twiddle) -> Self {
        let (rr, imag): (i32, i32);
        // SAFETY: v5te includes the halfword DSP instructions. Early outputs
        // keep each Rd separate from Rm. SMLAWT may set the Q flag.
        unsafe {
            core::arch::asm!(
                "smulwb {rr}, {re}, {pair}",
                "smulwt {ii}, {im}, {pair}",
                "sub {rr}, {rr}, {ii}",
                "smulwb {imag}, {im}, {pair}",
                "smlawt {imag}, {re}, {pair}, {imag}",
                rr = out(reg) rr, ii = out(reg) _, imag = out(reg) imag,
                re = in(reg) self.re, im = in(reg) self.im, pair = in(reg) pair,
                options(pure, nomem, nostack)
            );
        }
        Self {
            re: rr.wrapping_shl(1),
            im: imag.wrapping_shl(1),
        }
    }
}

/// Invalid transform dimensions or insufficient caller-owned storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformError {
    UnsupportedSize,
    InvalidStride,
    InputTooShort,
    OutputTooShort,
    ScratchTooShort,
}

/// Standard CELT overlap in samples at the internal 48 kHz rate.
pub const OVERLAP: usize = 120;
/// Maximum scratch requirement of either MDCT direction, in complex samples.
pub const MAX_SCRATCH: usize = 480;

struct FftPlan {
    bitrev: &'static [usize],
    scale_shift: u32,
    // Width of the radix-3 stage (4, 8, 16, 32). Radix 5 uses three times that width.
    columns: u8,
    twiddle_shift: u32,
}

fn plan(size: usize) -> Result<FftPlan, TransformError> {
    let (bitrev, scale_shift): (&[usize], _) = match size {
        60 => (&BITREV_60, 5),
        120 => (&BITREV_120, 6),
        240 => (&BITREV_240, 7),
        480 => (&BITREV_480, 8),
        _ => return Err(TransformError::UnsupportedSize),
    };
    Ok(FftPlan {
        bitrev,
        scale_shift,
        columns: (size / 15) as u8,
        twiddle_shift: 8 - scale_shift,
    })
}

/// Forward FFT with the reference codec's `1/N` scaling and rounding.
/// Supported input lengths are 60, 120, 240 and 480 complex samples.
/// The first `input.len()` output elements are written; any tail is preserved.
pub fn fft_forward(input: &[Complex], output: &mut [Complex]) -> Result<(), TransformError> {
    let plan = plan(input.len())?;
    if output.len() < input.len() {
        return Err(TransformError::OutputTooShort);
    }
    let output = &mut output[..input.len()];
    for (i, &sample) in input.iter().enumerate() {
        output[plan.bitrev[i]] = Complex {
            re: mul16_32_q16(17476, sample.re),
            im: mul16_32_q16(17476, sample.im),
        };
    }
    fft_impl(&plan, output, plan.scale_shift - 1);
    Ok(())
}

/// Unscaled inverse FFT, matching the generic reference implementation.
/// Supported sizes and output-tail handling are the same as [`fft_forward`].
pub fn fft_inverse(input: &[Complex], output: &mut [Complex]) -> Result<(), TransformError> {
    let plan = plan(input.len())?;
    if output.len() < input.len() {
        return Err(TransformError::OutputTooShort);
    }
    let output = &mut output[..input.len()];
    for (i, &sample) in input.iter().enumerate() {
        output[plan.bitrev[i]] = Complex {
            re: sample.re,
            im: sample.im.wrapping_neg(),
        };
    }
    fft_impl(&plan, output, 0);
    for sample in output {
        sample.im = sample.im.wrapping_neg();
    }
    Ok(())
}

fn downshift(samples: &mut [Complex], shift: u32) {
    if shift == 1 {
        for sample in samples {
            sample.re >>= 1;
            sample.im >>= 1;
        }
    } else if shift > 1 {
        for sample in samples {
            sample.re = pshr32(sample.re, shift);
            sample.im = pshr32(sample.im, shift);
        }
    }
}

// All four transforms begin with radix 4. Extra radix 2 and 4 stages
// depend on the length. The final two stages are always radix 3 and 5.
// Only radix 4 needs two fixed widths. Share the larger radix-3 and
// radix-5 loops across all sizes using disjoint output slices.
fn fft_impl(plan: &FftPlan, samples: &mut [Complex], mut shift: u32) {
    downshift(samples, shift.min(2));
    shift = shift.saturating_sub(2);
    butterfly4_first(samples);
    let len = plan.bitrev.len();
    let columns = plan.columns as usize;
    if matches!(len, 120 | 480) {
        downshift(samples, shift.min(1));
        shift = shift.saturating_sub(1);
        butterfly2(samples);
    }
    if len >= 240 {
        downshift(samples, shift.min(2));
        shift = shift.saturating_sub(2);
        if len == 240 {
            butterfly4::<4>(samples);
        } else {
            butterfly4::<8>(samples);
        }
    }
    downshift(samples, shift.min(2));
    shift = shift.saturating_sub(2);
    butterfly3(samples, columns, plan.twiddle_shift);
    downshift(samples, shift.min(3));
    shift = shift.saturating_sub(3);
    butterfly5(samples, 3 * columns, plan.twiddle_shift);
    downshift(samples, shift);
}

fn butterfly2(samples: &mut [Complex]) {
    for group in samples.as_chunks_mut::<8>().0 {
        let a = group[4];
        let b = group[5];
        let c = group[6];
        let d = group[7];
        let right = [
            a,
            Complex {
                re: mul16_32_q15(23170, b.re.wrapping_add(b.im)),
                im: mul16_32_q15(23170, b.im.wrapping_sub(b.re)),
            },
            Complex {
                re: c.im,
                im: c.re.wrapping_neg(),
            },
            Complex {
                re: mul16_32_q15(23170, d.im.wrapping_sub(d.re)),
                im: mul16_32_q15(23170, d.im.wrapping_add(d.re).wrapping_neg()),
            },
        ];
        for (i, value) in right.into_iter().enumerate() {
            let left = group[i];
            group[i] = left.add(value);
            group[4 + i] = left.sub(value);
        }
    }
}

fn butterfly4_first(samples: &mut [Complex]) {
    for group in samples.as_chunks_mut::<4>().0 {
        let a = group[0];
        let b = group[1];
        let c = group[2];
        let d = group[3];
        let ac = a.add(c);
        let a_minus_c = a.sub(c);
        let bd = b.add(d);
        let b_minus_d = b.sub(d);
        group[0] = ac.add(bd);
        group[2] = ac.sub(bd);
        group[1] = Complex {
            re: a_minus_c.re.wrapping_add(b_minus_d.im),
            im: a_minus_c.im.wrapping_sub(b_minus_d.re),
        };
        group[3] = Complex {
            re: a_minus_c.re.wrapping_sub(b_minus_d.im),
            im: a_minus_c.im.wrapping_add(b_minus_d.re),
        };
    }
}

fn butterfly4<const M: usize>(samples: &mut [Complex]) {
    let stride = FFT_TWIDDLES.len() / (4 * M);
    for [out_a, out_b, out_c, out_d] in samples.as_chunks_mut::<M>().0.as_chunks_mut::<4>().0 {
        for j in 0..M {
            let a = out_a[j];
            let b = out_b[j].rotate(FFT_TWIDDLES[j * stride]);
            let c = out_c[j].rotate(FFT_TWIDDLES[2 * j * stride]);
            let d = out_d[j].rotate(FFT_TWIDDLES[3 * j * stride]);
            let ac = a.add(c);
            let a_minus_c = a.sub(c);
            let bd = b.add(d);
            let b_minus_d = b.sub(d);
            out_a[j] = ac.add(bd);
            out_c[j] = ac.sub(bd);
            out_b[j] = Complex {
                re: a_minus_c.re.wrapping_add(b_minus_d.im),
                im: a_minus_c.im.wrapping_sub(b_minus_d.re),
            };
            out_d[j] = Complex {
                re: a_minus_c.re.wrapping_sub(b_minus_d.im),
                im: a_minus_c.im.wrapping_add(b_minus_d.re),
            };
        }
    }
}

fn butterfly3(samples: &mut [Complex], m: usize, shift: u32) {
    for group in samples.chunks_exact_mut(3 * m) {
        let (out_a, group) = group.split_at_mut(m);
        let (out_b, out_c) = group.split_at_mut(m);
        for j in 0..m {
            let index = j << shift;
            // Every plan satisfies m << shift == 32. This also bounds
            // both twiddle indices with a single check.
            assert!(index < 32);
            let index = 5 * index;
            let a = out_a[j];
            let b = out_b[j].rotate(FFT_TWIDDLES[index]);
            let c = out_c[j].rotate(FFT_TWIDDLES[2 * index]);
            let sum = b.add(c);
            let delta = b.sub(c).scale(-28378);
            let mid = a.sub(Complex {
                re: sum.re >> 1,
                im: sum.im >> 1,
            });
            out_a[j] = a.add(sum);
            out_b[j] = Complex {
                re: mid.re.wrapping_sub(delta.im),
                im: mid.im.wrapping_add(delta.re),
            };
            out_c[j] = Complex {
                re: mid.re.wrapping_add(delta.im),
                im: mid.im.wrapping_sub(delta.re),
            };
        }
    }
}

fn butterfly5(samples: &mut [Complex], m: usize, shift: u32) {
    for group in samples.chunks_exact_mut(5 * m) {
        let (out_a, group) = group.split_at_mut(m);
        let (out_b, group) = group.split_at_mut(m);
        let (out_c, group) = group.split_at_mut(m);
        let (out_d, out_e) = group.split_at_mut(m);
        for j in 0..m {
            let index = j << shift;
            // Here m << shift == 96, so all four twiddles fit.
            assert!(index < 96);
            let a = out_a[j];
            let b = out_b[j].rotate(FFT_TWIDDLES[index]);
            let c = out_c[j].rotate(FFT_TWIDDLES[2 * index]);
            let d = out_d[j].rotate(FFT_TWIDDLES[3 * index]);
            let e = out_e[j].rotate(FFT_TWIDDLES[4 * index]);
            let be = b.add(e);
            let cd = c.add(d);
            let b_minus_e = b.sub(e);
            let c_minus_d = c.sub(d);
            out_a[j] = a.add(be.add(cd));
            let s5 = a.add(be.scale(10126)).add(cd.scale(-26510));
            let t = b_minus_e.scale(-31164).add(c_minus_d.scale(-19261));
            let s6 = Complex {
                re: t.im,
                im: t.re.wrapping_neg(),
            };
            out_b[j] = s5.sub(s6);
            out_e[j] = s5.add(s6);
            let s11 = a.add(be.scale(-26510)).add(cd.scale(10126));
            let t = c_minus_d.scale(-31164).sub(b_minus_e.scale(-19261));
            let s12 = Complex {
                re: t.im,
                im: t.re.wrapping_neg(),
            };
            out_c[j] = s11.add(s12);
            out_d[j] = s11.sub(s12);
        }
    }
}

/// Number of MDCT coefficients: shift 0/1/2/3 gives 960/480/240/120.
pub fn mdct_size(shift: u8) -> Result<usize, TransformError> {
    if shift > 3 {
        Err(TransformError::UnsupportedSize)
    } else {
        Ok(960 >> shift)
    }
}

fn mdct_parameters(shift: u8, stride: usize) -> Result<(usize, usize, usize), TransformError> {
    let n = mdct_size(shift)?;
    if stride == 0 {
        return Err(TransformError::InvalidStride);
    }
    let strided_len = (n - 1)
        .checked_mul(stride)
        .and_then(|v| v.checked_add(1))
        .ok_or(TransformError::InvalidStride)?;
    let trig_offset = [0, 960, 1440, 1680][shift as usize];
    Ok((n, strided_len, trig_offset))
}

/// Lapped forward MDCT with the standard 120-sample CELT window.
///
/// For `n = mdct_size(shift)`, input contains `n + 120` contiguous samples.
/// The result has `n` coefficients separated by `stride`; gaps are preserved.
/// Scratch must contain at least `n / 2` complex values. Input is not modified.
/// All dimensions are validated before output or scratch are changed.
pub fn mdct_forward(input: &[i32], output: &mut [i32], shift: u8, stride: usize, scratch: &mut [Complex]) -> Result<(), TransformError> {
    let (n, strided_len, offset) = mdct_parameters(shift, stride)?;
    if input.len() < n + OVERLAP {
        return Err(TransformError::InputTooShort);
    }
    if output.len() < strided_len {
        return Err(TransformError::OutputTooShort);
    }
    if scratch.len() < n / 2 {
        return Err(TransformError::ScratchTooShort);
    }
    let scratch = &mut scratch[..n / 2];
    let plan = plan(n / 2)?;
    let trig = &MDCT_TWIDDLES[offset / 2..(offset + n) / 2];
    let mut maxval = 1;
    let mut rotate = |index: usize, twiddle: Twiddle, re: i32, im: i32| {
        let rotated = Complex { re, im }.rotate(twiddle);
        let value = Complex {
            re: mul16_32_q16(17476, rotated.re),
            im: mul16_32_q16(17476, rotated.im),
        };
        maxval = maxval
            .max(value.re.wrapping_abs())
            .max(value.im.wrapping_abs());
        scratch[index] = value;
    };

    // Fold the two fixed overlap regions separately. The interior needs
    // neither a window nor a per-sample test for which region we are in.
    const EDGE: usize = OVERLAP / 4;
    let first = &input[..OVERLAP];
    let last = &input[n..n + OVERLAP];
    let middle = input[OVERLAP..n].as_chunks::<2>().0;
    let tail = n / 2 - EDGE;
    for (i, &twiddle) in trig[..EDGE].iter().enumerate() {
        let a = OVERLAP / 2 + 2 * i;
        let b = OVERLAP / 2 - 1 - 2 * i;
        let re = mul16_32_q15(WINDOW[b], last[a]).wrapping_add(mul16_32_q15(WINDOW[a], last[b]));
        let im = mul16_32_q15(WINDOW[a], first[a]).wrapping_sub(mul16_32_q15(WINDOW[b], first[b]));
        rotate(plan.bitrev[i], twiddle, re, im);
    }
    let bitrev = &plan.bitrev[EDGE..tail];
    let interior = &trig[EDGE..tail];
    let width = middle.len();
    let bitrev = &bitrev[..width];
    let interior = &interior[..width];
    for i in 0..width {
        rotate(bitrev[i], interior[i], middle[width - 1 - i][1], middle[i][0]);
    }
    for i in 0..EDGE {
        let a = 2 * i;
        let b = OVERLAP - 1 - 2 * i;
        let re = mul16_32_q15(WINDOW[b], first[b]).wrapping_sub(mul16_32_q15(WINDOW[a], first[a]));
        let im = mul16_32_q15(WINDOW[b], last[a]).wrapping_add(mul16_32_q15(WINDOW[a], last[b]));
        rotate(plan.bitrev[tail + i], trig[tail + i], re, im);
    }
    let scale_shift = plan.scale_shift - 1;
    let headroom = (28 - ilog2(maxval) as i32).clamp(0, scale_shift as i32) as u32;
    fft_impl(&plan, scratch, scale_shift - headroom);
    // The checked strided length covers every forward and mirrored position.
    let output = &mut output[..strided_len];
    let last = strided_len - 1;
    let step = 2 * stride;
    let half = n / 2;
    let trig = &trig[..half];
    for i in 0..half {
        let rotated = scratch[i].rotate(trig[i]);
        let pos = i.wrapping_mul(step);
        output[pos] = pshr32(rotated.re.wrapping_neg(), headroom);
        output[last.wrapping_sub(pos)] = pshr32(rotated.im, headroom);
    }
    Ok(())
}

/// Lapped inverse MDCT, including time-domain alias cancellation (TDAC).
///
/// Input contains `n = mdct_size(shift)` coefficients separated by `stride`.
/// Output must have `n + 60` samples; its first 60 samples hold the previous
/// frame's overlap before this call. On success, the first `n` samples are PCM
/// in CELT's internal fixed-point scale, and `output[n..n+60]` is the next
/// overlap. Scratch requires `n / 2` complex values. Extra output is preserved.
pub fn mdct_inverse(input: &[i32], output: &mut [i32], shift: u8, stride: usize, scratch: &mut [Complex]) -> Result<(), TransformError> {
    let (n, strided_len, offset) = mdct_parameters(shift, stride)?;
    if input.len() < strided_len {
        return Err(TransformError::InputTooShort);
    }
    if output.len() < n + OVERLAP / 2 {
        return Err(TransformError::OutputTooShort);
    }
    if scratch.len() < n / 2 {
        return Err(TransformError::ScratchTooShort);
    }
    let scratch = &mut scratch[..n / 2];
    let plan = plan(n / 2)?;
    let trig = &MDCT_TWIDDLES[offset / 2..(offset + n) / 2];
    let input = &input[..strided_len];
    let mut maxval = 0i32;
    let mut sumval = n as i32;
    // All supported transform sizes are divisible by four.
    let mut accumulate = |sample: i32| {
        maxval = maxval.max(sample.wrapping_abs());
        sumval = sumval.wrapping_add((sample >> 11).wrapping_abs());
    };
    if stride == 1 {
        for group in input.as_chunks::<4>().0 {
            for &sample in group {
                accumulate(sample);
            }
        }
    } else {
        for i in 0..n {
            accumulate(input[i.wrapping_mul(stride)]);
        }
    }
    let pre_shift = (29 - zlog2(maxval.wrapping_add(1)) as i32).max(0) as u32;
    // Sum starts positive and cannot wrap for the supported maximum size.
    let post_shift = ((19 - ilog2(sumval.wrapping_abs()) as i32).max(0) as u32).min(pre_shift);
    // The first and last coefficients are a pair even for interleaved short transforms.
    let half = n / 2;
    let trig = &trig[..half];
    let bitrev = &plan.bitrev[..half];
    let mut rotate = |i: usize, x1: i32, x2: i32| {
        let re = x1.wrapping_shl(pre_shift);
        let im = x2.wrapping_shl(pre_shift);
        scratch[bitrev[i]] = Complex { re, im }.rotate(trig[i]);
    };
    if stride == 1 {
        let pairs = &input.as_chunks::<2>().0[..half];
        for i in 0..half {
            rotate(i, pairs[i][0], pairs[half - 1 - i][1]);
        }
    } else {
        let step = 2 * stride;
        let last = strided_len - 1;
        // mdct_parameters checked (n - 1) * stride. The largest offset in
        // this loop is (n - 2) * stride, including for strided short blocks.
        for i in 0..half {
            let pos = i.wrapping_mul(step);
            rotate(i, input[pos], input[last.wrapping_sub(pos)]);
        }
    }
    fft_impl(&plan, scratch, pre_shift - post_shift);
    let pairs = output[OVERLAP / 2..OVERLAP / 2 + n].as_chunks_mut::<2>().0;
    let pairs = &mut pairs[..half];
    for i in 0..half {
        let rotated = scratch[i].rotate(trig[i]);
        pairs[i][0] = pshr32(rotated.im, post_shift);
        pairs[half - 1 - i][1] = pshr32(rotated.re.wrapping_neg(), post_shift);
    }
    for i in 0..OVERLAP / 2 {
        let x1 = output[OVERLAP - 1 - i];
        let x2 = output[i];
        output[i] = mul16_32_q15(WINDOW[OVERLAP - 1 - i], x2).wrapping_sub(mul16_32_q15(WINDOW[i], x1));
        output[OVERLAP - 1 - i] = mul16_32_q15(WINDOW[i], x2).wrapping_add(mul16_32_q15(WINDOW[OVERLAP - 1 - i], x1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_validation_preserves_buffers() {
        let mut output = [7i32; 1080];
        let mut scratch = [Complex { re: 11, im: -13 }; MAX_SCRATCH];
        assert_eq!(
            mdct_forward(&[0; 1080], &mut output, 4, 1, &mut scratch),
            Err(TransformError::UnsupportedSize)
        );
        assert_eq!(
            mdct_forward(&[0; 1080], &mut output, 0, 0, &mut scratch),
            Err(TransformError::InvalidStride)
        );
        assert_eq!(
            mdct_forward(&[0; 1080], &mut output, 0, usize::MAX, &mut scratch),
            Err(TransformError::InvalidStride)
        );
        assert_eq!(
            mdct_forward(&[0; 100], &mut output, 0, 1, &mut scratch),
            Err(TransformError::InputTooShort)
        );
        assert_eq!(
            mdct_inverse(&[0; 960], &mut output, 0, 1, &mut scratch[..479]),
            Err(TransformError::ScratchTooShort)
        );
        assert!(output.iter().all(|&x| x == 7));
        assert!(scratch.iter().all(|&x| x == Complex { re: 11, im: -13 }));
    }

    #[test]
    fn silent_transforms_are_silent() {
        let mut complex = [Complex::ZERO; 480];
        let mut scratch = [Complex::ZERO; MAX_SCRATCH];
        let mut signal = [0i32; 1080];
        for shift in 0..=3 {
            let n = mdct_size(shift).unwrap();
            fft_forward(&[Complex::ZERO; 480][..n / 2], &mut complex).unwrap();
            assert!(complex.iter().all(|&x| x == Complex::ZERO));
            mdct_forward(&[0; 1080], &mut signal, shift, 1, &mut scratch).unwrap();
            mdct_inverse(&[0; 960], &mut signal, shift, 1, &mut scratch).unwrap();
            assert!(signal.iter().all(|&x| x == 0));
        }
    }
}
