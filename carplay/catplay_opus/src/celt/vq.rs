//! Fixed-point CELT pyramid vector quantization and spreading rotations.
//!
//! Normalized spectral samples use Q24 and gains use Q31, matching this
//! revision of libopus. The caller owns reusable scratch storage; no allocator
//! or C implementation is used by production code.

use crate::celt::entropy::{self, EntropyError};
use crate::celt::math::{atan2p_norm, cos_norm, div, ilog2, rcp, rsqrt_norm, rsqrt_norm32, sqrt32};
use crate::celt::{mul16_32_q15, mul16_32_q16};
use crate::fixed::{mul16_16, mul16_16_q15, mul32_32_q31, pshr32, vshr32};
use crate::range::RangeDecoder;
use crate::range_encoder::RangeEncoder;

pub const NORM_SHIFT: u32 = 24;
pub const MAX_DIMENSIONS: usize = 176;
pub const SPREAD_NONE: u8 = 0;
pub const SPREAD_LIGHT: u8 = 1;
pub const SPREAD_NORMAL: u8 = 2;
pub const SPREAD_AGGRESSIVE: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VqError {
    InvalidDimensions,
    InvalidPulses,
    InvalidSpread,
    InvalidBlocks,
    InvalidGain,
    InvalidEnergy,
    OutputTooShort,
    Entropy(EntropyError),
}

impl From<EntropyError> for VqError {
    fn from(error: EntropyError) -> Self {
        Self::Entropy(error)
    }
}

/// Reusable PVQ work area, covering the largest standard CELT band.
pub struct VqScratch {
    pulses: [i32; MAX_DIMENSIONS],
    negative: [bool; MAX_DIMENSIONS],
}

impl VqScratch {
    pub const fn new() -> Self {
        Self {
            pulses: [0; MAX_DIMENSIONS],
            negative: [false; MAX_DIMENSIONS],
        }
    }
}

impl Default for VqScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Scale normalized samples up by a wrapping shift in `0..=31`.
pub fn norm_scaleup(x: &mut [i32], shift: u32) {
    assert!(shift <= 31);
    if shift != 0 {
        for value in x {
            *value = value.wrapping_shl(shift);
        }
    }
}

/// Scale normalized samples down by a rounded shift in `0..=30`.
pub fn norm_scaledown(x: &mut [i32], shift: u32) {
    assert!(shift <= 30);
    if shift != 0 {
        for value in x {
            *value = pshr32(*value, shift);
        }
    }
}

/// Unscaled inner product with the reference's wrapping 32-bit accumulator.
pub fn inner_prod_norm(x: &[i32], y: &[i32]) -> i32 {
    assert_eq!(x.len(), y.len());
    x.iter()
        .zip(y)
        .fold(0i32, |sum, (&a, &b)| sum.wrapping_add(a.wrapping_mul(b)))
}

/// Q24 inner product reduced to Q28 using a 64-bit accumulator.
pub fn inner_prod_norm_shift(x: &[i32], y: &[i32]) -> i32 {
    assert_eq!(x.len(), y.len());
    let sum = x
        .iter()
        .zip(y)
        .fold(0i64, |sum, (&a, &b)| sum.wrapping_add(a as i64 * b as i64));
    (sum >> (2 * (NORM_SHIFT - 14))) as i32
}

fn validate_layout(n: usize, pulses: usize, spread: u8, blocks: usize) -> Result<(), VqError> {
    if !(2..=MAX_DIMENSIONS).contains(&n) {
        return Err(VqError::InvalidDimensions);
    }
    if pulses > 128 {
        return Err(VqError::InvalidPulses);
    }
    if spread > SPREAD_AGGRESSIVE {
        return Err(VqError::InvalidSpread);
    }
    if !matches!(blocks, 1 | 2 | 4 | 8 | 16) || !n.is_multiple_of(blocks) {
        return Err(VqError::InvalidBlocks);
    }
    Ok(())
}

fn exp_rotation1(x: &mut [i32], stride: usize, c: i16, s: i16) {
    let ms = s.wrapping_neg();
    let pair = |a: i32, b: i32| {
        let u = (a >> 16) as i16;
        let v = (b >> 16) as i16;
        // Only the top half is read by the next rotation. Bias and shift
        // once to put the rounded Q15 product in that half, including wrap.
        let round = |value: i32| value.wrapping_add(1 << 14) << 1;
        let right = round(mul16_16(c, v).wrapping_add(mul16_16(s, u)));
        let left = round(mul16_16(c, u).wrapping_add(mul16_16(ms, v)));
        (left, right)
    };
    let n = x.len();
    let mut rest = &mut *x;
    while let Some((a, tail)) = rest.split_first_mut() {
        let Some(b) = tail.get_mut(stride - 1) else {
            break;
        };
        (*a, *b) = pair(*a, *b);
        rest = tail;
    }
    // The reverse pass skips the last stride, as in the reference.
    let mut rest = &mut x[..n - stride];
    while let Some((b, tail)) = rest.split_last_mut() {
        let Some(i) = tail.len().checked_sub(stride) else {
            break;
        };
        let a = &mut tail[i];
        (*a, *b) = pair(*a, *b);
        rest = tail;
    }
}

/// Apply CELT spreading (`direction >= 0`) or undo it (`direction < 0`).
/// `blocks` is 1, 2, 4, 8 or 16 and divides the vector length. The 16-block
/// case occurs when time/frequency switching splits a 20 ms transient again.
pub fn exp_rotation(x: &mut [i32], direction: i32, blocks: usize, pulses: usize, spread: u8) -> Result<(), VqError> {
    validate_layout(x.len(), pulses, spread, blocks)?;
    if 2 * pulses >= x.len() || spread == SPREAD_NONE {
        return Ok(());
    }
    let factor = [15, 10, 5][spread as usize - 1];
    let gain = div(mul16_16(i16::MAX, x.len() as i16), (x.len() + factor * pulses) as i32) as i16;
    let theta = (mul16_16_q15(gain, gain) >> 1) as i16;
    let c = cos_norm(theta as i32);
    let s = cos_norm((i16::MAX - theta) as i32);
    let mut stride2 = 0;
    if x.len() >= 8 * blocks {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * blocks + (blocks >> 2) < x.len() {
            stride2 += 1;
        }
    }
    let block_len = x.len() / blocks;
    if block_len == 1 {
        // No rotation to narrow the rounded input to i16.
        norm_scaledown(x, NORM_SHIFT - 14);
        norm_scaleup(x, NORM_SHIFT - 14);
        return Ok(());
    }
    // Keep rounded Q14 samples in the top half of each word across both
    // rotations. Scaling up to Q24 and back between passes is exact.
    for value in x.iter_mut() {
        *value = value.wrapping_add(1 << (NORM_SHIFT - 15)) << (30 - NORM_SHIFT);
    }
    for block in x.chunks_exact_mut(block_len) {
        if direction < 0 {
            if stride2 != 0 {
                exp_rotation1(block, stride2, s, c);
            }
            exp_rotation1(block, 1, c, s);
        } else {
            exp_rotation1(block, 1, c, s.wrapping_neg());
            if stride2 != 0 {
                exp_rotation1(block, stride2, s, c.wrapping_neg());
            }
        }
    }
    for value in x {
        *value = (*value >> 16) << (NORM_SHIFT - 14);
    }
    Ok(())
}

// Use core::hint::cold_path once the firmware toolchain reaches Rust 1.95.
#[cold]
#[inline(always)]
fn cold_path() {}

// Keep the scores and winning index in registers during the scan. Inlining
// this loop into the projection and update code causes ARMv5TE spills.
#[inline(never)]
fn best_pulse(x: &[i32], iy: &[i32], rshift: u32, xy: i32, yy: i32) -> (usize, i32) {
    let n = x.len();
    let iy = &iy[..n];
    // The increase in squared norm is 2*iy[j]+1. The caller already
    // added one to yy, so no separate table of doubled counts is needed.
    let rxy = xy.wrapping_add(x[0]) >> rshift;
    let mut best_num = rxy.wrapping_mul(rxy) >> 15;
    let mut best_den = yy.wrapping_add(iy[0].wrapping_mul(2));
    let mut best_id = 0;
    for j in 1..n {
        let rxy = xy.wrapping_add(x[j]) >> rshift;
        let num = rxy.wrapping_mul(rxy) >> 15;
        let den = yy.wrapping_add(iy[j].wrapping_mul(2));
        if best_den.wrapping_mul(num) > den.wrapping_mul(best_num) {
            cold_path();
            best_den = den;
            best_num = num;
            best_id = j;
        }
    }
    (best_id, best_den)
}

fn search_impl(x: &mut [i32], iy: &mut [i32], pulses: usize, negative: &mut [bool]) -> Result<i32, VqError> {
    let n = x.len();
    let iy = &mut iy[..n];
    let negative = &mut negative[..n];
    // A single Q24 sample of magnitude 2^26 already exceeds the energy
    // limit. Under this bound even 176 squares fit in a signed accumulator.
    let mut squares = 0i64;
    let mut peak_bits = 0u32;
    for &value in x.iter() {
        peak_bits |= value.unsigned_abs();
        squares = squares.wrapping_add(value as i64 * value as i64);
    }
    let energy = squares >> (2 * (NORM_SHIFT - 14));
    if peak_bits >= 1 << 26 || energy >= i32::MAX as i64 {
        return Err(VqError::InvalidEnergy);
    }
    let shift = (((ilog2(1 + energy as i32) as i32 + 1) / 2) - 4).max(0) as u32;
    let mut sum = 0i32;
    for (sample, sign) in x.iter_mut().zip(negative.iter_mut()) {
        let scaled = pshr32(*sample, shift);
        *sign = scaled < 0;
        *sample = scaled.wrapping_abs();
        sum = sum.wrapping_add(*sample);
    }
    let mut xy = 0i32;
    let mut yy = 0i32;
    let mut left = pulses as i32;
    if pulses > n / 2 {
        if sum <= pulses as i32 {
            x.fill(0);
            x[0] = 16384;
            sum = 16384;
        }
        let reciprocal = mul16_32_q16(pulses as i16, rcp(sum)) as i16;
        for (&sample, value) in x.iter().zip(iy.iter_mut()) {
            let count = mul16_16_q15(sample as i16, reciprocal);
            *value = count;
            yy = yy.wrapping_add(count.wrapping_mul(count));
            xy = xy.wrapping_add(sample.wrapping_mul(count));
            left = left.wrapping_sub(count);
        }
    } else {
        iy.fill(0);
    }
    if left < 0 {
        return Err(VqError::InvalidEnergy);
    }
    if left > n as i32 + 3 {
        yy = yy.wrapping_add(left.wrapping_mul(left.wrapping_add(2 * iy[0])));
        iy[0] += left;
        left = 0;
    }
    // At most 128 pulses give a squared norm <= 16384. Scaling bounds
    // each magnitude by ceil(sqrt(2) * 2^14). Dividing the correlation by
    // the next power of two above the pulse count keeps it within i16.
    // Keep scores in i32 to avoid sign extensions in the search loop.
    for used in pulses as i32 - left..pulses as i32 {
        let rshift = 1 + ilog2(used + 1) as u32;
        yy = yy.wrapping_add(1);
        let (best_id, best_den) = best_pulse(x, iy, rshift, xy, yy);
        xy = xy.wrapping_add(x[best_id]);
        yy = best_den;
        iy[best_id] = iy[best_id].wrapping_add(1);
    }
    for (value, &sign) in iy.iter_mut().zip(negative.iter()) {
        if sign {
            *value = value.wrapping_neg();
        }
    }
    Ok(yy)
}

/// Search for the reference PVQ codeword; returns its squared L2 norm.
/// The input is destructively scaled and made nonnegative, as in libopus.
/// `pulses` is in 1..=128; the first `x.len()` output entries are written.
pub fn pvq_search(x: &mut [i32], output: &mut [i32], pulses: usize, scratch: &mut VqScratch) -> Result<i32, VqError> {
    if !(2..=MAX_DIMENSIONS).contains(&x.len()) {
        return Err(VqError::InvalidDimensions);
    }
    if !(1..=128).contains(&pulses) {
        return Err(VqError::InvalidPulses);
    }
    if output.len() < x.len() {
        return Err(VqError::OutputTooShort);
    }
    search_impl(x, &mut output[..x.len()], pulses, &mut scratch.negative[..x.len()])
}

fn normalise_residual(iy: &[i32], x: &mut [i32], energy: i32, gain: i32) {
    let k = ilog2(energy) as i32 >> 1;
    let t = vshr32(energy, 2 * (k - 7) - 15);
    let g = mul32_32_q31(rsqrt_norm32(t), gain);
    for (&pulse, value) in iy.iter().zip(x) {
        *value = vshr32(mul16_32_q15(pulse as i16, g), k + 15 - NORM_SHIFT as i32);
    }
}

fn collapse_mask(iy: &[i32], blocks: usize) -> u32 {
    if blocks <= 1 {
        return 1;
    }
    let n = iy.len() / blocks;
    iy.chunks_exact(n)
        .enumerate()
        .fold(0, |mask, (i, block)| mask | (u32::from(block.iter().any(|&v| v != 0)) << i))
}

/// Rotate, quantize and entropy-code a normalized Q24 band.
/// With `resynth`, replace the band with its reconstructed Q24 vector.
/// Returns one nonempty-block bit per transient block.
#[expect(
    clippy::too_many_arguments,
    reason = "Preserve the public CELT quantizer signature and its caller-owned scratch"
)]
pub fn alg_quant(
    x: &mut [i32],
    pulses: usize,
    spread: u8,
    blocks: usize,
    encoder: &mut RangeEncoder<'_>,
    gain: i32,
    resynth: bool,
    scratch: &mut VqScratch,
) -> Result<u32, VqError> {
    let n = x.len();
    validate_layout(n, pulses, spread, blocks)?;
    if entropy::pulse_count(n, pulses).is_none() {
        return Err(VqError::InvalidPulses);
    }
    if gain < 0 {
        return Err(VqError::InvalidGain);
    }
    exp_rotation(x, 1, blocks, pulses, spread)?;
    let iy = &mut scratch.pulses[..n];
    let energy = search_impl(x, iy, pulses, &mut scratch.negative[..n])?;
    let mask = collapse_mask(iy, blocks);
    entropy::encode_pulses(encoder, iy)?;
    if resynth {
        normalise_residual(iy, x, energy, gain);
        exp_rotation(x, -1, blocks, pulses, spread)?;
    }
    Ok(mask)
}

/// Decode and reconstruct a normalized Q24 band, returning its collapse mask.
pub fn alg_unquant(
    x: &mut [i32],
    pulses: usize,
    spread: u8,
    blocks: usize,
    decoder: &mut RangeDecoder<'_>,
    gain: i32,
    scratch: &mut VqScratch,
) -> Result<u32, VqError> {
    let n = x.len();
    validate_layout(n, pulses, spread, blocks)?;
    let total = entropy::pulse_count(n, pulses).ok_or(VqError::InvalidPulses)?;
    if gain < 0 {
        return Err(VqError::InvalidGain);
    }
    let iy = &mut scratch.pulses[..n];
    let energy = entropy::decode_pulses_validated(decoder, pulses, iy, total)?;
    normalise_residual(iy, x, energy, gain);
    exp_rotation(x, -1, blocks, pulses, spread)?;
    Ok(collapse_mask(iy, blocks))
}

/// Renormalize a Q24 vector to the given nonnegative Q31 gain.
/// Rejects vectors whose Q14 squared norm exceeds the reference's i32 range.
pub fn renormalise_vector(x: &mut [i32], gain: i32) -> Result<(), VqError> {
    if x.is_empty() {
        return Err(VqError::InvalidDimensions);
    }
    if gain < 0 {
        return Err(VqError::InvalidGain);
    }
    // Q24 rounded to Q14 has at most 21 magnitude bits. Bound the
    // accumulation even for public callers passing arbitrarily long input.
    let mut energy = 1i64;
    let square = |sample: i32| {
        let q14 = pshr32(sample, NORM_SHIFT - 14) as i64;
        q14 * q14
    };
    for part in x.chunks(1 << 20) {
        let (groups, tail) = part.as_chunks::<4>();
        let mut accumulate = |&sample: &i32| energy = energy.wrapping_add(square(sample));
        for group in groups {
            group.iter().for_each(&mut accumulate);
        }
        tail.iter().for_each(accumulate);
        if energy > i32::MAX as i64 {
            return Err(VqError::InvalidEnergy);
        }
    }
    let energy = energy as i32;
    let k = ilog2(energy) as i32 >> 1;
    let t = vshr32(energy, 2 * (k - 7));
    let g = mul32_32_q31(rsqrt_norm(t) as i32, gain) as i16;
    let scale = |value: &mut i32| {
        let sample = pshr32(*value, NORM_SHIFT - 14) as i16;
        // |sample| < 2^(k+1), |g| <= 2^15. For k=15, |sample| <= 2^15
        // also. The rounded product therefore already fits a signed i16.
        let scaled = pshr32(mul16_16(g, sample), (k + 1) as u32);
        *value = scaled << (NORM_SHIFT - 14);
    };
    let (groups, tail) = x.as_chunks_mut::<8>();
    for group in groups {
        group.iter_mut().for_each(scale);
    }
    tail.iter_mut().for_each(scale);
    Ok(())
}

/// Angle between stereo mid/side, or the energies of two split bands.
/// Returns Q30 `2/pi * atan(side/mid)`; both input vectors are Q24.
pub fn stereo_itheta(x: &[i32], y: &[i32], stereo: bool) -> Result<i32, VqError> {
    if x.is_empty() || x.len() != y.len() {
        return Err(VqError::InvalidDimensions);
    }
    let (mut mid_energy, mut side_energy) = (0i64, 0i64);
    if stereo {
        for (&a, &b) in x.iter().zip(y) {
            let mid = pshr32(a.wrapping_add(b), NORM_SHIFT - 13) as i16;
            let side = pshr32(a.wrapping_sub(b), NORM_SHIFT - 13) as i16;
            mid_energy += mul16_16(mid, mid) as i64;
            side_energy += mul16_16(side, side) as i64;
        }
    } else {
        for (&a, &b) in x.iter().zip(y) {
            mid_energy = mid_energy
                .checked_add(a as i64 * a as i64)
                .ok_or(VqError::InvalidEnergy)?;
            side_energy = side_energy
                .checked_add(b as i64 * b as i64)
                .ok_or(VqError::InvalidEnergy)?;
        }
        mid_energy >>= 20;
        side_energy >>= 20;
    }
    if mid_energy > i32::MAX as i64 || side_energy > i32::MAX as i64 {
        return Err(VqError::InvalidEnergy);
    }
    Ok(atan2p_norm(sqrt32(side_energy as i32), sqrt32(mid_energy as i32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_pvq_layout_is_rejected_before_encoding() {
        let mut x = [0; 8];
        let mut packet = [0u8; 16];
        let mut encoder = RangeEncoder::new(&mut packet).unwrap();
        let mut scratch = VqScratch::new();
        let before = encoder.snapshot();
        assert_eq!(
            alg_quant(&mut x, 0, 0, 1, &mut encoder, i32::MAX, true, &mut scratch),
            Err(VqError::InvalidPulses)
        );
        assert_eq!(
            alg_quant(&mut x, 1, 4, 1, &mut encoder, i32::MAX, true, &mut scratch),
            Err(VqError::InvalidSpread)
        );
        assert_eq!(
            alg_quant(&mut x, 1, 0, 3, &mut encoder, i32::MAX, true, &mut scratch),
            Err(VqError::InvalidBlocks)
        );
        assert_eq!(encoder.snapshot(), before);
        assert_eq!(x, [0; 8]);
    }

    #[test]
    fn search_rejects_energy_wrap_before_mutating_input() {
        let mut scratch = VqScratch::new();
        // Four i32::MIN squares sum to 2^64, which would wrap to zero.
        let mut input = [i32::MIN; 4];
        let mut output = [41; 4];
        assert_eq!(pvq_search(&mut input, &mut output, 2, &mut scratch), Err(VqError::InvalidEnergy));
        assert_eq!(input, [i32::MIN; 4]);
        assert_eq!(output, [41; 4]);
    }

    #[test]
    fn search_preserves_first_tie_and_maximum_pulse_norm() {
        let mut scratch = VqScratch::new();
        let mut output = [0; 2];
        assert_eq!(pvq_search(&mut [-1, 1], &mut output, 1, &mut scratch), Ok(1));
        assert_eq!(output, [-1, 0]);
        assert_eq!(pvq_search(&mut [0, 0], &mut output, 128, &mut scratch), Ok(16384));
        assert_eq!(output, [128, 0]);
    }

    #[test]
    fn renormalisation_validates_q14_energy_before_writing() {
        // The last sample is in the remainder of both loops.
        let mut input = [0; 9];
        input[8] = 46341 << (NORM_SHIFT - 14);
        let before = input;
        assert_eq!(renormalise_vector(&mut input, i32::MAX), Err(VqError::InvalidEnergy));
        assert_eq!(input, before);
        input[8] = 46340 << (NORM_SHIFT - 14);
        assert!(renormalise_vector(&mut input, i32::MAX).is_ok());
    }
}
