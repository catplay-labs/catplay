//! CELT Q24 coarse/fine energy quantization without heap allocation.
//!
//! Arrays contain every band of the first channel, followed by every band of
//! the second channel when present. The band stride is `old.len()/channels`.
//! Standard Opus uses 21 bands. This module supports up to 25, matching the
//! reference mean-energy table; extension bitstream syntax is not enabled.

use crate::celt::entropy::{self, EntropyError};
use crate::celt::mul16_32_q15;
use crate::fixed::{mul16_16_q15, pshr32, vshr32};
use crate::range::{Icdf8, RangeDecoder, RangeError};
use crate::range_encoder::{EncodeError, RangeEncoder};

pub const DB_SHIFT: u32 = 24;
const ONE: i32 = 1 << DB_SHIFT;
const HALF: i32 = ONE / 2;
const PRED: [i16; 4] = [29440, 26112, 21248, 16384];
const BETA: [i16; 4] = [30147, 22282, 12124, 6554];
const BETA_INTRA: i16 = 4915;
pub const MEAN_ENERGY_Q4: [i8; 25] = [
    103, 100, 92, 85, 81, 77, 72, 70, 78, 75, 73, 71, 78, 74, 69, 72, 70, 74, 76, 71, 60, 60, 60, 60, 60,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnergyError {
    InvalidConfiguration,
    InvalidEnergy,
    Entropy(EntropyError),
    Encode(EncodeError),
    Decode(RangeError),
}
impl From<EntropyError> for EnergyError {
    fn from(value: EntropyError) -> Self {
        Self::Entropy(value)
    }
}
impl From<EncodeError> for EnergyError {
    fn from(value: EncodeError) -> Self {
        Self::Encode(value)
    }
}
impl From<RangeError> for EnergyError {
    fn from(value: RangeError) -> Self {
        Self::Decode(value)
    }
}

fn bands(length: usize, start: usize, end: usize, channels: usize) -> Result<usize, EnergyError> {
    if !(1..=2).contains(&channels) || !length.is_multiple_of(channels) {
        return Err(EnergyError::InvalidConfiguration);
    }
    let stride = length / channels;
    if stride == 0 || stride > 25 || start > end || end > stride {
        return Err(EnergyError::InvalidConfiguration);
    }
    Ok(stride)
}

/// Convert nonnegative Q12 band amplitudes to the reference Q24 log energy.
/// The caller has already normalized amplitudes for the transform duration.
pub fn amp2log2(energies: &[i32], out: &mut [i32], effective_end: usize, end: usize, channels: usize) -> Result<(), EnergyError> {
    let stride = bands(out.len(), 0, end, channels)?;
    if energies.len() != out.len() || effective_end > end {
        return Err(EnergyError::InvalidConfiguration);
    }
    if (0..channels).any(|c| {
        energies[c * stride..c * stride + effective_end]
            .iter()
            .any(|&v| v < 0)
    }) {
        return Err(EnergyError::InvalidEnergy);
    }
    for c in 0..channels {
        for i in 0..effective_end {
            out[c * stride + i] =
                (i32::from(crate::celt::math::log2(energies[c * stride + i])) << 14) - (i32::from(MEAN_ENERGY_Q4[i]) << 20) + 2 * ONE;
        }
        out[c * stride + effective_end..c * stride + end].fill(-14 * ONE);
    }
    Ok(())
}

/// One reference coarse-energy pass, including the intra flag when budget
/// permits it. Returns the sum of clipped quantizer steps (zero for LFE).
/// `max_decay` is Q24. An encoder calling this directly must choose `intra`
/// false if it cannot signal the intra flag (`tell()+3 > budget`).
#[expect(clippy::too_many_arguments, reason = "Public CELT pass with caller-owned energy and error buffers")]
pub fn quant_coarse_energy_pass(
    energies: &[i32],
    old: &mut [i32],
    error: &mut [i32],
    start: usize,
    end: usize,
    budget: u32,
    enc: &mut RangeEncoder<'_>,
    channels: usize,
    lm: usize,
    intra: bool,
    max_decay: i32,
    lfe: bool,
) -> Result<i32, EnergyError> {
    let stride = bands(old.len(), start, end, channels)?;
    if energies.len() != old.len()
        || error.len() != old.len()
        || lm > 3
        || max_decay < 0
        || budget > i32::MAX as u32
        || budget > enc.snapshot().storage.saturating_mul(8)
    {
        return Err(EnergyError::InvalidConfiguration);
    }
    let budget = budget as i32;
    if i64::from(enc.tell()) + 3 <= i64::from(budget) {
        enc.bit_logp(intra, 3)?;
    }
    let coef = if intra { 0 } else { PRED[lm] };
    let beta = if intra { BETA_INTRA } else { BETA[lm] };
    let model = &PROBABILITY[lm][usize::from(intra)];
    let small = Icdf8::new(&[2, 1, 0], 2)?;
    let mut previous = [0_i32; 2];
    let mut badness = 0_i32;
    for i in start..end {
        for (c, prev) in previous[..channels].iter_mut().enumerate() {
            let index = i + c * stride;
            let x = energies[index];
            let old_e = old[index].max(-9 * ONE);
            let prediction = mul16_32_q15(coef, old_e);
            let f = x.wrapping_sub(prediction).wrapping_sub(*prev);
            let mut qi = f.wrapping_add(HALF) >> DB_SHIFT;
            let decay_bound = old[index].wrapping_sub(max_decay).max(-28 * ONE);
            if qi < 0 && x < decay_bound {
                qi = qi
                    .wrapping_add(decay_bound.wrapping_sub(x) >> DB_SHIFT)
                    .min(0);
            }
            let qi0 = qi;
            let tell = enc.tell() as i32;
            let bits_left = budget
                .wrapping_sub(tell)
                .wrapping_sub(3 * channels as i32 * (end - i) as i32);
            if i != start && bits_left < 30 {
                if bits_left < 24 {
                    qi = qi.min(1);
                }
                if bits_left < 16 {
                    qi = qi.max(-1);
                }
            }
            if lfe && i >= 2 {
                qi = qi.min(0);
            }
            if budget - tell >= 15 {
                let p = 2 * i.min(20);
                qi = entropy::laplace_encode(enc, qi, u32::from(model[p]) << 7, u32::from(model[p + 1]) << 6)?;
            } else if budget - tell >= 2 {
                qi = qi.clamp(-1, 1);
                enc.icdf(((2 * qi) ^ -i32::from(qi < 0)) as usize, &small)?;
            } else if budget - tell >= 1 {
                qi = qi.min(0);
                enc.bit_logp(qi != 0, 1)?;
            } else {
                qi = -1;
            }
            let q = qi.wrapping_shl(DB_SHIFT);
            error[index] = f.wrapping_sub(q);
            badness = badness.wrapping_add(qi0.wrapping_sub(qi).wrapping_abs());
            old[index] = prediction
                .wrapping_add(*prev)
                .wrapping_add(q)
                .max(-28 * ONE);
            *prev = prev.wrapping_add(q).wrapping_sub(mul16_32_q15(beta, q));
        }
    }
    Ok(if lfe { 0 } else { badness })
}

/// Parameters for the reference predictor/intra selection policy.
#[derive(Clone, Copy, Debug)]
pub struct CoarseConfig {
    pub start: usize,
    pub end: usize,
    pub effective_end: usize,
    pub channels: usize,
    pub lm: usize,
    pub budget: u32,
    pub available_bytes: usize,
    pub force_intra: bool,
    pub two_pass: bool,
    pub loss_rate: u32,
    pub lfe: bool,
}

fn loss_distortion(energies: &[i32], old: &[i32], start: usize, end: usize, stride: usize, channels: usize) -> i32 {
    let mut distortion = 0_i32;
    for c in 0..channels {
        for i in start..end {
            let d = pshr32(energies[i + c * stride].wrapping_sub(old[i + c * stride]), DB_SHIFT - 7) as i16;
            distortion = distortion.wrapping_add(i32::from(d) * i32::from(d));
        }
    }
    (distortion >> 14).min(200)
}

/// Full coarse-energy selection with exact predictor policy and optional
/// intra/inter trials. Returns whether the selected pass uses intra prediction.
///
/// For a two-pass trial, both byte backups must hold the encoder's entire active
/// output buffer. They are caller-owned, reusable scratch; empty slices suffice
/// for a forced-intra or single-pass call. Numeric state and bytes are restored
/// together, including any raw bits previously written at the packet tail.
#[expect(clippy::too_many_arguments, reason = "Two-pass trials require separate caller-owned backups")]
pub fn quant_coarse_energy(
    energies: &[i32],
    old: &mut [i32],
    error: &mut [i32],
    enc: &mut RangeEncoder<'_>,
    cfg: CoarseConfig,
    delayed_intra: &mut i32,
    start_backup: &mut [u8],
    intra_backup: &mut [u8],
) -> Result<bool, EnergyError> {
    let stride = bands(old.len(), cfg.start, cfg.end, cfg.channels)?;
    if energies.len() != old.len()
        || error.len() != old.len()
        || cfg.lm > 3
        || !(cfg.start..=cfg.end).contains(&cfg.effective_end)
        || cfg.loss_rate > 100
        || cfg.available_bytes > i32::MAX as usize
        || cfg.budget > i32::MAX as u32
        || cfg.budget > enc.snapshot().storage.saturating_mul(8)
    {
        return Err(EnergyError::InvalidConfiguration);
    }
    let mut intra = cfg.force_intra
        || (!cfg.two_pass
            && *delayed_intra > (2 * cfg.channels * (cfg.end - cfg.start)) as i32
            && cfg.available_bytes > (cfg.end - cfg.start) * cfg.channels);
    let mut two_pass = cfg.two_pass;
    if u64::from(enc.tell()) + 3 > u64::from(cfg.budget) {
        intra = false;
        two_pass = false;
    }
    if two_pass && !intra && (start_backup.len() < enc.buffer().len() || intra_backup.len() < enc.buffer().len()) {
        return Err(EncodeError::BackupTooSmall.into());
    }
    let intra_bias = (cfg
        .budget
        .wrapping_mul(*delayed_intra as u32)
        .wrapping_mul(cfg.loss_rate)
        / (cfg.channels as u32 * 512)) as i32;
    let new_distortion = loss_distortion(energies, old, cfg.start, cfg.effective_end, stride, cfg.channels);
    let max_decay = if cfg.lfe {
        3 * ONE
    } else if cfg.end - cfg.start > 10 {
        (cfg.available_bytes.min(128) as i32) << (DB_SHIFT - 3)
    } else {
        16 * ONE
    };
    if two_pass && !intra {
        let start = enc.checkpoint(start_backup)?;
        let mut trial_old = [0; 50];
        let mut trial_error = [0; 50];
        trial_old[..old.len()].copy_from_slice(old);
        trial_error[..error.len()].copy_from_slice(error);
        let badness_intra = quant_coarse_energy_pass(
            energies,
            &mut trial_old[..old.len()],
            &mut trial_error[..error.len()],
            cfg.start,
            cfg.end,
            cfg.budget,
            enc,
            cfg.channels,
            cfg.lm,
            true,
            max_decay,
            cfg.lfe,
        )?;
        let intra_state = enc.checkpoint(intra_backup)?;
        let intra_tell = enc.tell_frac() as i32;
        enc.restore(start, start_backup)?;
        let badness_inter = quant_coarse_energy_pass(
            energies,
            old,
            error,
            cfg.start,
            cfg.end,
            cfg.budget,
            enc,
            cfg.channels,
            cfg.lm,
            false,
            max_decay,
            cfg.lfe,
        )?;
        if badness_intra < badness_inter
            || (badness_intra == badness_inter && (enc.tell_frac() as i32).wrapping_add(intra_bias) > intra_tell)
        {
            enc.restore(intra_state, intra_backup)?;
            old.copy_from_slice(&trial_old[..old.len()]);
            error.copy_from_slice(&trial_error[..error.len()]);
            intra = true;
        }
    } else {
        quant_coarse_energy_pass(
            energies,
            old,
            error,
            cfg.start,
            cfg.end,
            cfg.budget,
            enc,
            cfg.channels,
            cfg.lm,
            intra,
            max_decay,
            cfg.lfe,
        )?;
    }
    *delayed_intra = if intra {
        new_distortion
    } else {
        mul16_32_q15(mul16_16_q15(PRED[cfg.lm], PRED[cfg.lm]) as i16, *delayed_intra).wrapping_add(new_distortion)
    };
    Ok(intra)
}

/// Decode coarse energy after the caller has decoded the intra flag.
pub fn unquant_coarse_energy(
    old: &mut [i32],
    start: usize,
    end: usize,
    intra: bool,
    dec: &mut RangeDecoder<'_>,
    channels: usize,
    lm: usize,
) -> Result<(), EnergyError> {
    let stride = bands(old.len(), start, end, channels)?;
    if lm > 3 || dec.snapshot().storage > i32::MAX as u32 / 8 {
        return Err(EnergyError::InvalidConfiguration);
    }
    let budget = (dec.snapshot().storage * 8) as i32;
    let coef = if intra { 0 } else { PRED[lm] };
    let beta = if intra { BETA_INTRA } else { BETA[lm] };
    let model = &PROBABILITY[lm][usize::from(intra)];
    let small = Icdf8::new(&[2, 1, 0], 2)?;
    let mut previous = [0_i64; 2];
    for i in start..end {
        for (c, prev) in previous[..channels].iter_mut().enumerate() {
            let left = budget - dec.tell() as i32;
            let qi = if left >= 15 {
                let p = 2 * i.min(20);
                entropy::laplace_decode(dec, u32::from(model[p]) << 7, u32::from(model[p + 1]) << 6)?
            } else if left >= 2 {
                let symbol = dec.icdf(&small)? as i32;
                (symbol >> 1) ^ -(symbol & 1)
            } else if left >= 1 {
                -i32::from(dec.bit_logp(1)?)
            } else {
                -1
            };
            let q = qi.wrapping_shl(DB_SHIFT);
            let index = i + c * stride;
            old[index] = old[index].max(-9 * ONE);
            // C stores the i64 accumulator in its i32 temporary before clamping.
            let tmp = (i64::from(mul16_32_q15(coef, old[index])) + *prev + i64::from(q)) as i32;
            old[index] = tmp.clamp(-28 * ONE, 28 * ONE);
            *prev += i64::from(q) - i64::from(mul16_32_q15(beta, q));
        }
    }
    Ok(())
}

fn validate_fine(stride: usize, start: usize, end: usize, previous: Option<&[i32]>, extra: &[i32]) -> Result<(), EnergyError> {
    if extra.len() < stride
        || previous.is_some_and(|p| p.len() < stride)
        || extra[start..end].iter().any(|&v| !(0..=8).contains(&v))
        || previous.is_some_and(|p| p[start..end].iter().any(|&v| !(0..=8).contains(&v)))
    {
        return Err(EnergyError::InvalidConfiguration);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "The public API distinguishes previous and additional bit budgets"
)]
pub fn quant_fine_energy(
    old: &mut [i32],
    error: &mut [i32],
    start: usize,
    end: usize,
    previous_bits: Option<&[i32]>,
    extra_bits: &[i32],
    enc: &mut RangeEncoder<'_>,
    channels: usize,
) -> Result<(), EnergyError> {
    let stride = bands(old.len(), start, end, channels)?;
    if error.len() != old.len() {
        return Err(EnergyError::InvalidConfiguration);
    }
    validate_fine(stride, start, end, previous_bits, extra_bits)?;
    let budget = i64::from(enc.snapshot().storage) * 8;
    for i in start..end {
        let extra = extra_bits[i];
        if extra == 0 || i64::from(enc.tell()) + channels as i64 * i64::from(extra) > budget {
            continue;
        }
        let prev = previous_bits.map_or(0, |p| p[i]);
        for c in 0..channels {
            let index = i + c * stride;
            let q = vshr32(error[index].wrapping_add(HALF >> prev), DB_SHIFT as i32 - extra - prev).clamp(0, (1 << extra) - 1);
            enc.bits(q as u32, extra as u32)?;
            let offset = vshr32(2 * q + 1, extra - DB_SHIFT as i32 + 1).wrapping_sub(HALF) >> prev;
            old[index] = old[index].wrapping_add(offset);
            error[index] = error[index].wrapping_sub(offset);
        }
    }
    Ok(())
}

pub fn unquant_fine_energy(
    old: &mut [i32],
    start: usize,
    end: usize,
    previous_bits: Option<&[i32]>,
    extra_bits: &[i32],
    dec: &mut RangeDecoder<'_>,
    channels: usize,
) -> Result<(), EnergyError> {
    let stride = bands(old.len(), start, end, channels)?;
    validate_fine(stride, start, end, previous_bits, extra_bits)?;
    let budget = i64::from(dec.snapshot().storage) * 8;
    for i in start..end {
        let extra = extra_bits[i];
        if extra == 0 || i64::from(dec.tell()) + channels as i64 * i64::from(extra) > budget {
            continue;
        }
        let prev = previous_bits.map_or(0, |p| p[i]);
        for c in 0..channels {
            let q = dec.bits(extra as u32)? as i32;
            let offset = vshr32(2 * q + 1, extra - DB_SHIFT as i32 + 1).wrapping_sub(HALF) >> prev;
            old[i + c * stride] = old[i + c * stride].wrapping_add(offset);
        }
    }
    Ok(())
}

fn validate_final(stride: usize, start: usize, end: usize, fine: &[i32], priority: &[i32]) -> Result<(), EnergyError> {
    if fine.len() < stride
        || priority.len() < stride
        || fine[start..end].iter().any(|&v| !(0..=8).contains(&v))
        || priority[start..end].iter().any(|&v| !(0..=1).contains(&v))
    {
        return Err(EnergyError::InvalidConfiguration);
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "Final energy refinement borrows per-band bit counts and priorities"
)]
pub fn quant_energy_finalise(
    mut old: Option<&mut [i32]>,
    error: &mut [i32],
    start: usize,
    end: usize,
    fine_bits: &[i32],
    priority: &[i32],
    mut bits_left: i32,
    enc: &mut RangeEncoder<'_>,
    channels: usize,
) -> Result<(), EnergyError> {
    let stride = bands(error.len(), start, end, channels)?;
    if old.as_ref().is_some_and(|v| v.len() != error.len()) {
        return Err(EnergyError::InvalidConfiguration);
    }
    validate_final(stride, start, end, fine_bits, priority)?;
    for prio in 0..2 {
        for i in start..end {
            if bits_left < channels as i32 {
                break;
            }
            if fine_bits[i] >= 8 || priority[i] != prio {
                continue;
            }
            for c in 0..channels {
                let index = i + c * stride;
                let q = i32::from(error[index] >= 0);
                enc.bits(q as u32, 1)?;
                let offset = ((q << DB_SHIFT) - HALF) >> (fine_bits[i] + 1);
                if let Some(values) = old.as_deref_mut() {
                    values[index] = values[index].wrapping_add(offset);
                }
                error[index] = error[index].wrapping_sub(offset);
                bits_left -= 1;
            }
        }
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "Mirror the encoder's per-band counts and priorities")]
pub fn unquant_energy_finalise(
    old: &mut [i32],
    start: usize,
    end: usize,
    fine_bits: &[i32],
    priority: &[i32],
    mut bits_left: i32,
    dec: &mut RangeDecoder<'_>,
    channels: usize,
) -> Result<(), EnergyError> {
    let stride = bands(old.len(), start, end, channels)?;
    validate_final(stride, start, end, fine_bits, priority)?;
    for prio in 0..2 {
        for i in start..end {
            if bits_left < channels as i32 {
                break;
            }
            if fine_bits[i] >= 8 || priority[i] != prio {
                continue;
            }
            for c in 0..channels {
                let q = dec.bits(1)? as i32;
                let offset = ((q << DB_SHIFT) - HALF) >> (fine_bits[i] + 1);
                old[i + c * stride] = old[i + c * stride].wrapping_add(offset);
                bits_left -= 1;
            }
        }
    }
    Ok(())
}

const PROBABILITY: [[[u8; 42]; 2]; 4] = [
    [
        [
            72, 127, 65, 129, 66, 128, 65, 128, 64, 128, 62, 128, 64, 128, 64, 128, 92, 78, 92, 79, 92, 78, 90, 79, 116, 41, 115, 40, 114,
            40, 132, 26, 132, 26, 145, 17, 161, 12, 176, 10, 177, 11,
        ],
        [
            24, 179, 48, 138, 54, 135, 54, 132, 53, 134, 56, 133, 55, 132, 55, 132, 61, 114, 70, 96, 74, 88, 75, 88, 87, 74, 89, 66, 91,
            67, 100, 59, 108, 50, 120, 40, 122, 37, 97, 43, 78, 50,
        ],
    ],
    [
        [
            83, 78, 84, 81, 88, 75, 86, 74, 87, 71, 90, 73, 93, 74, 93, 74, 109, 40, 114, 36, 117, 34, 117, 34, 143, 17, 145, 18, 146, 19,
            162, 12, 165, 10, 178, 7, 189, 6, 190, 8, 177, 9,
        ],
        [
            23, 178, 54, 115, 63, 102, 66, 98, 69, 99, 74, 89, 71, 91, 73, 91, 78, 89, 86, 80, 92, 66, 93, 64, 102, 59, 103, 60, 104, 60,
            117, 52, 123, 44, 138, 35, 133, 31, 97, 38, 77, 45,
        ],
    ],
    [
        [
            61, 90, 93, 60, 105, 42, 107, 41, 110, 45, 116, 38, 113, 38, 112, 38, 124, 26, 132, 27, 136, 19, 140, 20, 155, 14, 159, 16,
            158, 18, 170, 13, 177, 10, 187, 8, 192, 6, 175, 9, 159, 10,
        ],
        [
            21, 178, 59, 110, 71, 86, 75, 85, 84, 83, 91, 66, 88, 73, 87, 72, 92, 75, 98, 72, 105, 58, 107, 54, 115, 52, 114, 55, 112, 56,
            129, 51, 132, 40, 150, 33, 140, 29, 98, 35, 77, 42,
        ],
    ],
    [
        [
            42, 121, 96, 66, 108, 43, 111, 40, 117, 44, 123, 32, 120, 36, 119, 33, 127, 33, 134, 34, 139, 21, 147, 23, 152, 20, 158, 25,
            154, 26, 166, 21, 173, 16, 184, 13, 184, 10, 150, 13, 139, 15,
        ],
        [
            22, 178, 63, 114, 74, 82, 84, 83, 92, 82, 103, 62, 96, 72, 96, 67, 101, 73, 107, 72, 113, 55, 118, 52, 125, 52, 118, 52, 117,
            55, 135, 49, 137, 39, 157, 32, 145, 29, 97, 33, 77, 40,
        ],
    ],
];
