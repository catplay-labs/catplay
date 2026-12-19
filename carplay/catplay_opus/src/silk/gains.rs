//! Fixed-point SILK gain processing and quantization.
use super::{SilkError, math::*, tables::QUANTIZATION_OFFSETS_Q10};
const OFFSET: i32 = (2 * 128) / 6 + 16 * 128;
const SCALE: i32 = (65536 * 63) / ((86 * 128) / 6);
const INV_SCALE: i32 = (65536 * ((86 * 128) / 6)) / 63;

fn valid_len(n: usize) -> bool {
    n == 2 || n == 4
}
fn linear(index: i8) -> i32 {
    log2lin((smulwb(INV_SCALE, i32::from(index)) + OFFSET).min(3967))
}

/// Gain quantizer. `conditional` means the first index is a delta.
/// Both slices must contain two or four elements; previous index is in 0..=63.
pub fn quantize(indices: &mut [i8], gains_q16: &mut [i32], previous: &mut i8, conditional: bool) -> Result<(), SilkError> {
    if !valid_len(indices.len()) || indices.len() != gains_q16.len() || !(0..64).contains(previous) || gains_q16.iter().any(|&v| v <= 0) {
        return Err(SilkError::InvalidPacket);
    }
    for (k, (index, gain)) in indices.iter_mut().zip(gains_q16).enumerate() {
        // The reference stores the log-scaled floor in an int8 before hysteresis.
        let mut ind = smulwb(SCALE, lin2log(*gain) - OFFSET) as i8 as i32;
        let mut prev = i32::from(*previous);
        if ind < prev {
            ind += 1;
        }
        ind = ind.clamp(0, 63);
        if k == 0 && !conditional {
            ind = ind.clamp(prev - 4, 63);
            prev = ind;
        } else {
            ind -= prev;
            let threshold = 72 - 64 + prev;
            if ind > threshold {
                ind = threshold + ((ind - threshold + 1) >> 1);
            }
            ind = ind.clamp(-4, 36);
            if ind > threshold {
                prev = (prev + 2 * ind - threshold).min(63);
            } else {
                prev += ind;
            }
            ind += 4;
        }
        *index = ind as i8;
        *previous = prev as i8;
        *gain = linear(*previous);
    }
    Ok(())
}
/// Decode absolute/delta gain indices, including the reference's loss-recovery clamp.
pub fn dequantize(gains_q16: &mut [i32], indices: &[i8], previous: &mut i8, conditional: bool) -> Result<(), SilkError> {
    if !valid_len(indices.len())
        || indices.len() != gains_q16.len()
        || !(0..64).contains(previous)
        || indices
            .iter()
            .enumerate()
            .any(|(k, &i)| i < 0 || i > if k == 0 && !conditional { 63 } else { 40 })
    {
        return Err(SilkError::InvalidPacket);
    }
    for (k, (&index, gain)) in indices.iter().zip(gains_q16).enumerate() {
        let mut prev = i32::from(*previous);
        if k == 0 && !conditional {
            prev = i32::from(index).max(prev - 16);
        } else {
            let delta = i32::from(index) - 4;
            let threshold = 8 + prev;
            prev += if delta > threshold { 2 * delta - threshold } else { delta };
        }
        *previous = prev.clamp(0, 63) as i8;
        *gain = linear(*previous);
    }
    Ok(())
}
/// Identifier used by the encoder's gain/rate search.
pub fn gains_id(indices: &[i8]) -> Result<i32, SilkError> {
    if !valid_len(indices.len()) {
        return Err(SilkError::InvalidDuration);
    }
    Ok(indices
        .iter()
        .fold(0_i32, |id, &i| id.wrapping_shl(8).wrapping_add(i32::from(i))))
}
#[derive(Clone, Copy, Debug)]
pub struct Parameters {
    pub fs_khz: u32,
    pub subframes: u8,
    /// 0: inactive, 1: unvoiced, 2: voiced.
    pub signal_type: u8,
    pub quant_offset_type: u8,
    pub snr_db_q7: i32,
    pub ltp_coding_gain_q7: i32,
    pub input_tilt_q15: i32,
    pub delayed_decision_states: u8,
    pub speech_activity_q8: u8,
    pub input_quality_q14: i32,
    pub coding_quality_q14: i32,
    /// 0: independent, 1: independent without LTP scaling, 2: conditional.
    pub conditional_coding: u8,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub last_gain_index: i8,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Control {
    pub gains_q16: [i32; 4],
    pub residual_energy: [i32; 4],
    /// Residual energy's binary exponent, as supplied by residual_energy_FIX.
    pub residual_energy_q: [i32; 4],
    pub gains_unquantized_q16: [i32; 4],
    pub indices: [i8; 4],
    pub last_gain_index_previous: i8,
    pub quant_offset_type: u8,
    pub lambda_q10: i32,
}
fn sigmoid(input: i32) -> i32 {
    const S: [i32; 6] = [237, 153, 73, 30, 12, 7];
    const P: [i32; 6] = [16384, 23955, 28861, 31213, 32178, 32548];
    const N: [i32; 6] = [16384, 8812, 3906, 1554, 589, 219];
    if input <= -192 {
        return 0;
    }
    if input >= 192 {
        return 32767;
    }
    let x = input.abs();
    let k = (x >> 5) as usize;
    let f = S[k] * (x & 31);
    if input < 0 { N[k] - f } else { P[k] + f }
}
/// Run gain reduction, residual-energy soft limiting, quantization and lambda selection.
/// Inactive array tails are retained. As in the reference, scaled residual energy
/// and squared gains must fit the documented fixed-point ranges and their
/// combined high-precision energy must be positive. On error, state and control
/// retain their original contents.
pub fn process_gains(p: &Parameters, state: &mut State, c: &mut Control) -> Result<(), SilkError> {
    if ![8, 12, 16].contains(&p.fs_khz) {
        return Err(SilkError::InvalidSampleRate);
    }
    let n = p.subframes as usize;
    if !valid_len(n) {
        return Err(SilkError::InvalidDuration);
    }
    if p.signal_type > 2
        || p.quant_offset_type > 1
        || p.conditional_coding > 2
        || !(0..64).contains(&state.last_gain_index)
        || !(1..=4).contains(&p.delayed_decision_states)
        || !(0..=16384).contains(&p.input_quality_q14)
        || !(0..=16384).contains(&p.coding_quality_q14)
        || c.gains_q16[..n].iter().any(|&g| g <= 0)
        || c.residual_energy[..n].iter().any(|&e| e < 0)
        || c.residual_energy_q[..n]
            .iter()
            .any(|&q| !(-31..=31).contains(&q))
    {
        return Err(SilkError::InvalidPacket);
    }
    // Gain soft limiting can produce zero for inputs outside the C quantizer
    // precondition. Publish outputs only after every fallible step succeeds.
    let mut pending_state = *state;
    let mut pending = *c;
    if p.signal_type == 2 {
        let s = -sigmoid(rshift_round(p.ltp_coding_gain_q7.wrapping_sub(1536), 4));
        for gain in &mut pending.gains_q16[..n] {
            *gain = smlawb(*gain, *gain, s);
        }
    }
    let inv = log2lin(smulwb(8894_i32.wrapping_sub(p.snr_db_q7), 21627)) / (5 * p.fs_khz as i32);
    for k in 0..n {
        let mut part = smulww(pending.residual_energy[k], inv);
        let q = pending.residual_energy_q[k];
        if q > 0 {
            part = rshift_round(part, q as u32);
        } else if part >= (i32::MAX >> -q) {
            part = i32::MAX;
        } else {
            part = part.wrapping_shl((-q) as u32);
        }
        let gain = pending.gains_q16[k];
        let mut square = part.saturating_add(smmul(gain, gain));
        pending.gains_q16[k] = if square < 32767 {
            square = part.wrapping_shl(16).wrapping_add(smulww(gain, gain));
            lshift_sat(sqrt_approx(square).min(i32::MAX >> 8), 8)
        } else {
            lshift_sat(sqrt_approx(square).min(i32::MAX >> 16), 16)
        };
    }
    pending.gains_unquantized_q16[..n].copy_from_slice(&pending.gains_q16[..n]);
    pending.last_gain_index_previous = pending_state.last_gain_index;
    quantize(
        &mut pending.indices[..n],
        &mut pending.gains_q16[..n],
        &mut pending_state.last_gain_index,
        p.conditional_coding == 2,
    )?;
    pending.quant_offset_type = if p.signal_type == 2 {
        u8::from(p.ltp_coding_gain_q7.wrapping_add(p.input_tilt_q15 >> 8) <= 128)
    } else {
        p.quant_offset_type
    };
    let offset = i32::from(QUANTIZATION_OFFSETS_Q10[(p.signal_type as usize >> 1) * 2 + pending.quant_offset_type as usize]);
    pending.lambda_q10 = 1229 - 50 * i32::from(p.delayed_decision_states)
        + smulwb(-52428, i32::from(p.speech_activity_q8))
        + smulwb(-409, p.input_quality_q14)
        + smulwb(-818, p.coding_quality_q14)
        + smulwb(52429, offset);
    *state = pending_state;
    *c = pending;
    Ok(())
}
