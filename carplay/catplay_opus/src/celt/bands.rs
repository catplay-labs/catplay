//! Fixed-point CELT normalization and mono spectral-band coding.
use crate::celt::entropy::{Coder, EntropyError};
use crate::celt::math;
use crate::celt::mul16_32_q15;
use crate::celt::rate;
use crate::celt::tables::{EBANDS, LOG_N};
use crate::celt::vq::{self, VqError, VqScratch};
use crate::fixed::{mul32_32_q31, pshr32, vshr32};
use crate::range::RangeError;
use crate::range_encoder::EncodeError;

const BANDS: usize = 21;
const MAX_N: usize = 960;
const MAX_BAND: usize = 176;
const EMEANS: [i32; 21] = [103, 100, 92, 85, 81, 77, 72, 70, 78, 75, 73, 71, 78, 74, 69, 72, 70, 74, 76, 71, 60];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BandsError {
    InvalidConfiguration,
    InvalidEnergy,
    BufferTooSmall,
    Entropy(EntropyError),
    Vq(VqError),
}
impl From<EntropyError> for BandsError {
    fn from(e: EntropyError) -> Self {
        Self::Entropy(e)
    }
}
impl From<RangeError> for BandsError {
    fn from(e: RangeError) -> Self {
        Self::Entropy(e.into())
    }
}
impl From<EncodeError> for BandsError {
    fn from(e: EncodeError) -> Self {
        Self::Entropy(e.into())
    }
}
impl From<VqError> for BandsError {
    fn from(e: VqError) -> Self {
        Self::Vq(e)
    }
}

#[inline]
pub fn lcg(seed: u32) -> u32 {
    seed.wrapping_mul(1664525).wrapping_add(1013904223)
}
fn validate(n: usize, start: usize, end: usize, lm: u8) -> Result<(), BandsError> {
    if start >= end || end > BANDS || lm > 3 {
        return Err(BandsError::InvalidConfiguration);
    }
    if n < 120 << lm {
        return Err(BandsError::BufferTooSmall);
    }
    Ok(())
}

pub fn compute_band_energies(freq: &[i32], energies: &mut [i32; BANDS], end: usize, lm: u8) -> Result<(), BandsError> {
    validate(freq.len(), 0, end, lm)?;
    for i in 0..end {
        let band = &freq[(EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm];
        let maximum = band
            .iter()
            .map(|&v| v.wrapping_abs())
            .max()
            .unwrap_or(0)
            .max(0);
        if maximum > 0 {
            let bound = maximum
                .checked_add(maximum >> 14)
                .and_then(|v| v.checked_add(1))
                .ok_or(BandsError::InvalidEnergy)?;
            let shift = (30 - math::ilog2(bound) as i32 - ((((LOG_N[i] as i32 + 7) >> 3) + lm as i32 + 1) >> 1)).max(0) as u32;
            let sum = band.iter().fold(0i32, |sum, &x| {
                let x = x.wrapping_shl(shift);
                sum.wrapping_add(mul32_32_q31(x, x))
            });
            if sum < 0 {
                return Err(BandsError::InvalidEnergy);
            }
            energies[i] = maximum.max(pshr32(math::sqrt32(sum >> 1), shift));
        } else {
            energies[i] = 1;
        }
    }
    Ok(())
}

pub fn normalise_bands(freq: &[i32], output: &mut [i32], energies: &[i32; BANDS], end: usize, lm: u8) -> Result<(), BandsError> {
    validate(freq.len().min(output.len()), 0, end, lm)?;
    if energies[..end].iter().any(|&v| v < 0) {
        return Err(BandsError::InvalidEnergy);
    }
    for i in 0..end {
        let mut energy = energies[i];
        if energy < 10 {
            energy += 1;
        }
        let shift = 30 - math::zlog2(energy) as u32;
        let gain = math::rcp_norm32(energy.wrapping_shl(shift));
        for j in (EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm {
            output[j] = pshr32(mul32_32_q31(gain, freq[j].wrapping_shl(shift)), 6);
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Keep the public band layout and separate input and output buffers"
)]
pub fn denormalise_bands(
    x: &[i32],
    freq: &mut [i32],
    log_e: &[i32; BANDS],
    start: usize,
    end: usize,
    lm: u8,
    downsample: usize,
    silence: bool,
) -> Result<(), BandsError> {
    validate(x.len().min(freq.len()), start, end, lm)?;
    if ![1, 2, 3, 4, 6].contains(&downsample) {
        return Err(BandsError::InvalidConfiguration);
    }
    let n = 120 << lm;
    let bound = ((EBANDS[end] as usize) << lm).min(n / downsample);
    freq[..(EBANDS[start] as usize) << lm].fill(0);
    if silence {
        freq[..n].fill(0);
        return Ok(());
    }
    for i in start..end {
        let log = log_e[i].wrapping_add(EMEANS[i] << 20);
        let mut shift = 17 - (log >> 24);
        let gain;
        if shift >= 31 {
            shift = 0;
            gain = 0;
        } else if shift < 0 {
            shift = 0;
            gain = i32::MAX;
        } else {
            gain = math::exp2_frac(pshr32(log & ((1 << 24) - 1), 14) as i16).wrapping_shl(16);
        }
        for j in (EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm {
            freq[j] = pshr32(mul32_32_q31(x[j].wrapping_shl(6), gain), shift as u32);
        }
    }
    freq[bound..n].fill(0);
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "The public CELT API borrows both energy histories and the per-band masks and budgets"
)]
pub fn anti_collapse(
    x: &mut [i32],
    masks: &[u8; BANDS],
    lm: u8,
    start: usize,
    end: usize,
    log_e: &[i32; BANDS],
    previous: &[i32],
    previous2: &[i32],
    pulses: &[i32; BANDS],
    mut seed: u32,
    encoding: bool,
) -> Result<(), BandsError> {
    validate(x.len(), start, end, lm)?;
    if ![21, 42].contains(&previous.len()) || previous2.len() != previous.len() {
        return Err(BandsError::InvalidConfiguration);
    }
    if pulses[start..end]
        .iter()
        .any(|&v| !(0..=16383).contains(&v))
    {
        return Err(BandsError::InvalidConfiguration);
    }
    for i in start..end {
        let n0 = (EBANDS[i + 1] - EBANDS[i]) as usize;
        let depth = ((1 + pulses[i]) / n0 as i32) >> lm;
        let threshold32 = math::exp2((depth as i16).wrapping_shl(7).wrapping_neg()) >> 1;
        let threshold = mul16_32_q15(16384, threshold32.min(32767));
        let n = n0 << lm;
        let shift = math::ilog2(n as i32) as i32 >> 1;
        let sqrt_1 = math::rsqrt_norm((n as i32) << ((7 - shift) << 1));
        let prev = if encoding || previous.len() == BANDS {
            previous[i]
        } else {
            previous[i].max(previous[i + BANDS])
        };
        let prev2 = if encoding || previous.len() == BANDS {
            previous2[i]
        } else {
            previous2[i].max(previous2[i + BANDS])
        };
        let difference = log_e[i].wrapping_sub(prev.min(prev2)).max(0);
        let mut r = if difference < 16 << 24 {
            2 * (math::exp2(pshr32(-difference, 14) as i16) >> 1).min(16383)
        } else {
            0
        };
        if lm == 3 {
            r = (23170 * r.min(23169)) >> 14;
        }
        r = threshold.min(r) >> 1;
        r = vshr32(((sqrt_1 as i32) * r) >> 15, shift - 10);
        let mut normalize = false;
        let band = &mut x[(EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm];
        for k in 0..1 << lm {
            if masks[i] & (1 << k) == 0 {
                for j in 0..n0 {
                    seed = lcg(seed);
                    band[(j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                }
                normalize = true;
            }
        }
        if normalize {
            vq::renormalise_vector(band, i32::MAX)?;
        }
    }
    Ok(())
}

const ORDER: [usize; 30] = [
    1, 0, 3, 0, 2, 1, 7, 0, 4, 3, 6, 1, 5, 2, 15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];
fn reorder(x: &mut [i32], n0: usize, stride: usize, hadamard: bool, inverse: bool, tmp: &mut [i32; MAX_BAND]) {
    for i in 0..stride {
        let order = if hadamard { ORDER[stride - 2 + i] } else { i };
        for j in 0..n0 {
            if inverse {
                tmp[j * stride + i] = x[order * n0 + j];
            } else {
                tmp[order * n0 + j] = x[j * stride + i];
            }
        }
    }
    x.copy_from_slice(&tmp[..x.len()]);
}
pub fn haar1(x: &mut [i32], n0: usize, stride: usize) -> Result<(), BandsError> {
    if stride == 0 || n0.checked_mul(stride).is_none_or(|n| n > x.len()) {
        return Err(BandsError::InvalidConfiguration);
    }
    for i in 0..stride {
        for j in 0..n0 / 2 {
            let a = stride * 2 * j + i;
            let b = stride * (2 * j + 1) + i;
            let first = mul32_32_q31(1518500224, x[a]);
            let second = mul32_32_q31(1518500224, x[b]);
            x[a] = first.wrapping_add(second);
            x[b] = first.wrapping_sub(second);
        }
    }
    Ok(())
}

pub struct BandsScratch {
    norm: [i32; MAX_N],
    low: [i32; MAX_BAND],
    reorder: [i32; MAX_BAND],
    vq: VqScratch,
}
impl BandsScratch {
    pub const fn new() -> Self {
        Self {
            norm: [0; MAX_N],
            low: [0; MAX_BAND],
            reorder: [0; MAX_BAND],
            vq: VqScratch::new(),
        }
    }
}
impl Default for BandsScratch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BandConfig {
    pub start: usize,
    pub end: usize,
    pub lm: u8,
    pub short_blocks: bool,
    pub spread: u8,
    /// Per-band time/frequency adjustment in -3..=3. Positive values merge
    /// blocks, negative values split them. The result must fit 1..=16 blocks.
    pub tf_res: [i32; BANDS],
    pub total_bits: i32,
    pub balance: i32,
    pub coded_bands: usize,
    pub avoid_split_noise: bool,
}

struct BandContext<'a, 'b, 'c> {
    coder: &'a mut Coder<'b, 'c>,
    band: usize,
    spread: u8,
    remaining: i32,
    seed: u32,
    resynth: bool,
    avoid_noise: bool,
}
struct Split {
    mid: i32,
    side: i32,
    delta: i32,
    theta: i32,
    bits: i32,
}

fn compute_qn(n: usize, bits: i32, offset: i32, pulse_cap: i32) -> i32 {
    const EXP: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let n2 = (2 * n - 1) as i32;
    let qb = ((bits + n2 * offset) / n2)
        .min(bits - pulse_cap - 32)
        .min(64);
    if qb < 4 {
        1
    } else {
        (((EXP[(qb & 7) as usize] >> (14 - (qb >> 3))) + 1) >> 1) << 1
    }
}

fn theta(
    ctx: &mut BandContext<'_, '_, '_>,
    x: &[i32],
    y: &[i32],
    bits: &mut i32,
    original_blocks: usize,
    lm: i32,
    fill: &mut u32,
) -> Result<Split, BandsError> {
    let n = x.len();
    let pulse_cap = LOG_N[ctx.band] as i32 + lm * 8;
    let qn = compute_qn(n, *bits, (pulse_cap >> 1) - 4, pulse_cap);
    let mut angle = if ctx.coder.is_encoding() {
        vq::stereo_itheta(x, y, false)? >> 16
    } else {
        0
    };
    let tell = ctx.coder.tell_frac() as i32;
    if qn != 1 {
        if ctx.coder.is_encoding() {
            angle = (angle * qn + 8192) >> 14;
            if ctx.avoid_noise && angle > 0 && angle < qn {
                let unquantized = angle * 16384 / qn;
                let mid = math::bitexact_cos(unquantized as i16) as i32;
                let side = math::bitexact_cos((16384 - unquantized) as i16) as i32;
                let delta = (16384 + (((n - 1) << 7) as i16 as i32) * (math::bitexact_log2tan(side, mid) as i16 as i32)) >> 15;
                if delta > *bits {
                    angle = qn;
                } else if delta < -*bits {
                    angle = 0;
                }
            }
        }
        if original_blocks > 1 {
            angle = ctx.coder.uint(angle as u32, (qn + 1) as u32)? as i32;
        } else {
            let total = ((qn >> 1) + 1) * ((qn >> 1) + 1);
            match ctx.coder {
                Coder::Encode(encoder) => {
                    let frequency = if angle <= qn >> 1 { angle + 1 } else { qn + 1 - angle };
                    let low = if angle <= qn >> 1 {
                        (angle * (angle + 1)) >> 1
                    } else {
                        total - (((qn + 1 - angle) * (qn + 2 - angle)) >> 1)
                    };
                    encoder.encode(low as u32, (low + frequency) as u32, total as u32)?;
                }
                Coder::Decode(decoder) => {
                    let cumulative = decoder.decode(total as u32)? as i32;
                    let (low, frequency);
                    if cumulative < (((qn >> 1) * ((qn >> 1) + 1)) >> 1) {
                        angle = (math::isqrt32((8 * cumulative + 1) as u32) as i32 - 1) >> 1;
                        frequency = angle + 1;
                        low = (angle * (angle + 1)) >> 1;
                    } else {
                        angle = (2 * (qn + 1) - math::isqrt32((8 * (total - cumulative - 1) + 1) as u32) as i32) >> 1;
                        frequency = qn + 1 - angle;
                        low = total - (((qn + 1 - angle) * (qn + 2 - angle)) >> 1);
                    }
                    decoder.update(low as u32, (low + frequency) as u32, total as u32)?;
                }
            }
        }
        angle = angle * 16384 / qn;
    }
    let used = ctx.coder.tell_frac() as i32 - tell;
    *bits -= used;
    let blocks = original_blocks.div_ceil(2);
    let (mid, side, delta);
    if angle == 0 {
        mid = 32767;
        side = 0;
        *fill &= (1 << blocks) - 1;
        delta = -16384;
    } else if angle == 16384 {
        mid = 0;
        side = 32767;
        *fill &= ((1 << blocks) - 1) << blocks;
        delta = 16384;
    } else {
        mid = math::bitexact_cos(angle as i16) as i32;
        side = math::bitexact_cos((16384 - angle) as i16) as i32;
        delta = (16384 + (((n - 1) << 7) as i16 as i32) * (math::bitexact_log2tan(side, mid) as i16 as i32)) >> 15;
    }
    Ok(Split {
        mid,
        side,
        delta,
        theta: angle,
        bits: used,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Recursive PVQ splits share the coder and scratch while passing independent budgets and gains"
)]
fn quant_partition(
    ctx: &mut BandContext<'_, '_, '_>,
    x: &mut [i32],
    mut bits: i32,
    mut blocks: usize,
    low: Option<&[i32]>,
    mut lm: i32,
    gain: i32,
    mut fill: u32,
    scratch: &mut VqScratch,
) -> Result<u32, BandsError> {
    let n = x.len();
    let original_blocks = blocks;
    let cache = rate::pulse_cache(ctx.band, lm)?;
    if lm != -1 && bits > cache[cache[0] as usize] as i32 + 12 && n > 2 {
        let half = n / 2;
        let (x, y) = x.split_at_mut(half);
        lm -= 1;
        if blocks == 1 {
            fill = (fill & 1) | (fill << 1);
        }
        blocks = original_blocks.div_ceil(2);
        let split = theta(ctx, x, y, &mut bits, original_blocks, lm, &mut fill)?;
        let mut delta = split.delta;
        if original_blocks > 1 && split.theta & 0x3fff != 0 {
            if split.theta > 8192 {
                delta -= delta >> (4 - lm);
            } else {
                delta = (delta + ((half as i32) << 3 >> (5 - lm))).min(0);
            }
        }
        let mut mid_bits = ((bits - delta) / 2).min(bits).max(0);
        let mut side_bits = bits - mid_bits;
        ctx.remaining -= split.bits;
        let remaining = ctx.remaining;
        let low_first = low.map(|v| &v[..half]);
        let low_second = low.map(|v| &v[half..]);
        let mid_gain = mul32_32_q31(gain, split.mid << 16);
        let side_gain = mul32_32_q31(gain, split.side << 16);
        let mut mask;
        if mid_bits >= side_bits {
            mask = quant_partition(ctx, x, mid_bits, blocks, low_first, lm, mid_gain, fill, scratch)?;
            let balance = mid_bits - (remaining - ctx.remaining);
            if balance > 24 && split.theta != 0 {
                side_bits += balance - 24;
            }
            mask |=
                quant_partition(ctx, y, side_bits, blocks, low_second, lm, side_gain, fill >> blocks, scratch)? << (original_blocks >> 1);
        } else {
            mask =
                quant_partition(ctx, y, side_bits, blocks, low_second, lm, side_gain, fill >> blocks, scratch)? << (original_blocks >> 1);
            let balance = side_bits - (remaining - ctx.remaining);
            if balance > 24 && split.theta != 16384 {
                mid_bits += balance - 24;
            }
            mask |= quant_partition(ctx, x, mid_bits, blocks, low_first, lm, mid_gain, fill, scratch)?;
        }
        return Ok(mask);
    }
    let mut q = rate::bits_to_pulses(ctx.band, lm, bits)?;
    let mut current = rate::pulses_to_bits(ctx.band, lm, q)?;
    ctx.remaining -= current;
    while ctx.remaining < 0 && q > 0 {
        ctx.remaining += current;
        q -= 1;
        current = rate::pulses_to_bits(ctx.band, lm, q)?;
        ctx.remaining -= current;
    }
    if q != 0 {
        let pulses = rate::get_pulses(q);
        return Ok(match ctx.coder {
            Coder::Encode(encoder) => vq::alg_quant(x, pulses, ctx.spread, blocks, encoder, gain, ctx.resynth, scratch)?,
            Coder::Decode(decoder) => vq::alg_unquant(x, pulses, ctx.spread, blocks, decoder, gain, scratch)?,
        });
    }
    let mut mask = 0;
    if ctx.resynth {
        let allowed = (1 << blocks) - 1;
        fill &= allowed;
        if fill == 0 {
            x.fill(0);
        } else {
            if let Some(low) = low {
                for (value, &folded) in x.iter_mut().zip(low) {
                    ctx.seed = lcg(ctx.seed);
                    let dither = if ctx.seed & 0x8000 != 0 { 4096 } else { -4096 };
                    *value = folded.wrapping_add(dither);
                }
                mask = fill;
            } else {
                for value in x.iter_mut() {
                    ctx.seed = lcg(ctx.seed);
                    *value = ((ctx.seed as i32) >> 20) << 10;
                }
                mask = allowed;
            }
            vq::renormalise_vector(x, gain)?;
        }
    }
    Ok(mask)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Keep the band, folding source and reusable work buffers separately borrowed"
)]
fn quant_band(
    ctx: &mut BandContext<'_, '_, '_>,
    x: &mut [i32],
    bits: i32,
    mut blocks: usize,
    mut low: Option<&mut [i32]>,
    lm: i32,
    output: Option<&mut [i32]>,
    mut tf: i32,
    mut fill: u32,
    reorder_scratch: &mut [i32; MAX_BAND],
    vq: &mut VqScratch,
) -> Result<u32, BandsError> {
    let n = x.len();
    if n == 1 {
        let sign = if ctx.remaining >= 8 {
            ctx.remaining -= 8;
            ctx.coder.raw(u32::from(x[0] < 0), 1)?
        } else {
            0
        };
        if ctx.resynth {
            x[0] = if sign != 0 { -(1 << 24) } else { 1 << 24 };
        }
        if let Some(out) = output {
            out[0] = x[0] >> 4;
        }
        return Ok(1);
    }
    let mut n_block = n / blocks;
    let long_blocks = blocks == 1;
    let recombine = tf.max(0) as usize;
    let encoding = ctx.coder.is_encoding();
    for k in 0..recombine {
        const INTERLEAVE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
        if encoding {
            haar1(x, n >> k, 1 << k)?;
        }
        if let Some(low) = low.as_deref_mut() {
            haar1(low, n >> k, 1 << k)?;
        }
        fill = INTERLEAVE[(fill & 15) as usize] | (INTERLEAVE[(fill >> 4) as usize] << 2);
    }
    blocks >>= recombine;
    n_block <<= recombine;
    let mut time_divide = 0;
    while n_block & 1 == 0 && tf < 0 {
        if encoding {
            haar1(x, n_block, blocks)?;
        }
        if let Some(low) = low.as_deref_mut() {
            haar1(low, n_block, blocks)?;
        }
        fill |= fill << blocks;
        blocks <<= 1;
        n_block >>= 1;
        time_divide += 1;
        tf += 1;
    }
    let original_blocks = blocks;
    let original_n_block = n_block;
    if blocks > 1 {
        if encoding {
            reorder(x, n_block >> recombine, blocks << recombine, long_blocks, false, reorder_scratch);
        }
        if let Some(low) = low.as_deref_mut() {
            reorder(low, n_block >> recombine, blocks << recombine, long_blocks, false, reorder_scratch);
        }
    }
    let mut mask = quant_partition(ctx, x, bits, blocks, low.as_deref(), lm, i32::MAX, fill, vq)?;
    if ctx.resynth {
        if original_blocks > 1 {
            reorder(
                x,
                n_block >> recombine,
                original_blocks << recombine,
                long_blocks,
                true,
                reorder_scratch,
            );
        }
        n_block = original_n_block;
        blocks = original_blocks;
        for _ in 0..time_divide {
            blocks >>= 1;
            n_block <<= 1;
            mask |= mask >> blocks;
            haar1(x, n_block, blocks)?;
        }
        for k in 0..recombine {
            const DEINTERLEAVE: [u32; 16] = [0, 3, 12, 15, 48, 51, 60, 63, 192, 195, 204, 207, 240, 243, 252, 255];
            mask = DEINTERLEAVE[mask as usize];
            haar1(x, n >> k, 1 << k)?;
        }
        blocks <<= recombine;
        if let Some(output) = output {
            let scale = math::sqrt((n as i32) << 22) as i16;
            for (dest, &value) in output.iter_mut().zip(x.iter()) {
                *dest = mul16_32_q15(scale, value);
            }
        }
        mask &= (1 << blocks) - 1;
    }
    Ok(mask)
}

pub fn quant_all_bands(
    coder: &mut Coder<'_, '_>,
    cfg: &BandConfig,
    x: &mut [i32],
    pulses: &[i32; BANDS],
    masks: &mut [u8; BANDS],
    seed: &mut u32,
    scratch: &mut BandsScratch,
) -> Result<(), BandsError> {
    validate(x.len(), cfg.start, cfg.end, cfg.lm)?;
    let m = 1 << cfg.lm;
    let blocks = if cfg.short_blocks { m } else { 1 };
    // A positive TF change recombines blocks. A negative change splits
    // them, up to the 16-block limit of the CELT rotation and mask code.
    let block_log = if cfg.short_blocks { i32::from(cfg.lm) } else { 0 };
    let allowed_tf = (block_log - 4).max(-3)..=block_log;
    if cfg.spread > 3
        || !(cfg.start + 1..=cfg.end).contains(&cfg.coded_bands)
        || !(-1_000_000..=1_000_000).contains(&cfg.total_bits)
        || !(-1_000_000..=1_000_000).contains(&cfg.balance)
        || pulses[cfg.start..cfg.end]
            .iter()
            .any(|&v| !(0..=1_000_000).contains(&v))
        || cfg.tf_res[cfg.start..cfg.end]
            .iter()
            .any(|&v| !allowed_tf.contains(&v))
    {
        return Err(BandsError::InvalidConfiguration);
    }
    let norm_offset = m * EBANDS[cfg.start] as usize;
    let mut ctx = BandContext {
        resynth: !coder.is_encoding(),
        coder,
        band: cfg.start,
        spread: cfg.spread,
        remaining: 0,
        seed: *seed,
        avoid_noise: cfg.avoid_split_noise && blocks > 1,
    };
    let BandsScratch { norm, low, reorder, vq } = scratch;
    let mut low_offset = 0;
    let mut update_low = true;
    let mut balance = cfg.balance;
    for i in cfg.start..cfg.end {
        ctx.band = i;
        let start = m * EBANDS[i] as usize;
        let end = m * EBANDS[i + 1] as usize;
        let n = end - start;
        let tell = ctx.coder.tell_frac() as i32;
        if i != cfg.start {
            balance -= tell;
        }
        ctx.remaining = cfg.total_bits - tell - 1;
        let bits = if i < cfg.coded_bands {
            let part = balance / (cfg.coded_bands - i).min(3) as i32;
            (pulses[i] + part).min(ctx.remaining + 1).clamp(0, 16383)
        } else {
            0
        };
        if ctx.resynth && (start as i32 - n as i32 >= norm_offset as i32 || i == cfg.start + 1) && (update_low || low_offset == 0) {
            low_offset = i;
        }
        if ctx.resynth && i == cfg.start + 1 {
            let n1 = m * (EBANDS[cfg.start + 1] - EBANDS[cfg.start]) as usize;
            let n2 = m * (EBANDS[cfg.start + 2] - EBANDS[cfg.start + 1]) as usize;
            if n2 > n1 {
                norm.copy_within(2 * n1 - n2..n1, n1);
            }
        }
        let (effective, fill) = if low_offset != 0 && (cfg.spread != 3 || blocks > 1 || cfg.tf_res[i] < 0) {
            let effective = (m * EBANDS[low_offset] as usize).saturating_sub(norm_offset + n);
            let mut first = low_offset - 1;
            while m * EBANDS[first] as usize > effective + norm_offset {
                first -= 1;
            }
            let mut last = low_offset;
            while last < i && m * (EBANDS[last] as usize) < effective + norm_offset + n {
                last += 1;
            }
            let fill = masks[first..last]
                .iter()
                .fold(0u32, |mask, &v| mask | v as u32);
            (Some(effective), fill)
        } else {
            (None, (1 << blocks) - 1)
        };
        let folding = if let Some(offset) = effective {
            low[..n].copy_from_slice(&norm[offset..offset + n]);
            Some(&mut low[..n])
        } else {
            None
        };
        let output = if i + 1 < cfg.end {
            Some(&mut norm[start - norm_offset..end - norm_offset])
        } else {
            None
        };
        let mask = quant_band(
            &mut ctx,
            &mut x[start..end],
            bits,
            blocks,
            folding,
            cfg.lm as i32,
            output,
            cfg.tf_res[i],
            fill,
            reorder,
            vq,
        )?;
        masks[i] = mask as u8;
        balance += pulses[i] + tell;
        update_low = bits > (n as i32) << 3;
        ctx.avoid_noise = false;
    }
    *seed = ctx.seed;
    Ok(())
}
