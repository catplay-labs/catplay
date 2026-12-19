//! Single-state SILK frame rate control with caller-supplied analysis.
use super::{
    SilkError, decoder, encode_entropy, gains,
    math::*,
    nlsf,
    nsq::{NoiseShapingQuantizer, Parameters},
};
use crate::range_encoder::{EncodeError, RangeEncoder};
#[derive(Clone, Copy, Debug, Default)]
pub struct Indices {
    pub gains: [i8; 4],
    pub nlsf: [i8; 17],
    pub ltp: [i8; 4],
    pub lag: i16,
    pub contour: usize,
    pub signal: usize,
    pub quant_offset: usize,
    pub interpolation: i32,
    pub per: usize,
    pub ltp_scale: usize,
    pub seed: i32,
}
impl Indices {
    fn native(self) -> decoder::Indices {
        decoder::Indices {
            gains: self.gains,
            nlsf: self.nlsf,
            ltp: self.ltp,
            lag: self.lag,
            contour: self.contour,
            signal: self.signal,
            quant_offset: self.quant_offset,
            interpolation: self.interpolation,
            per: self.per,
            ltp_scale: self.ltp_scale,
            seed: self.seed,
        }
    }
}
#[derive(Clone, Debug)]
pub struct Control {
    pub nsq: Parameters,
    pub gains_unquantized_q16: [i32; 4],
    pub last_gain_index_previous: i8,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct EntropyContext {
    pub previous_signal: usize,
    pub previous_lag: i16,
}
#[derive(Clone)]
pub struct State {
    pub quantizer: NoiseShapingQuantizer,
    pub entropy: EntropyContext,
    pub last_gain_index: i8,
    pub frame_counter: u32,
}
impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}
impl State {
    pub const fn new() -> Self {
        Self {
            quantizer: NoiseShapingQuantizer::new(),
            entropy: EntropyContext {
                previous_signal: 0,
                previous_lag: 0,
            },
            last_gain_index: 0,
            frame_counter: 0,
        }
    }
}
/// Caller-owned storage for the two trial snapshots and coder byte backups.
pub struct Scratch {
    base_bytes: [u8; 1275],
    lower_bytes: [u8; 1275],
    base_nsq: NoiseShapingQuantizer,
    lower_nsq: NoiseShapingQuantizer,
    quantizer_workspace: super::nsq::QuantizerWorkspace,
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}
impl Scratch {
    pub const fn new() -> Self {
        Self {
            base_bytes: [0; 1275],
            lower_bytes: [0; 1275],
            base_nsq: NoiseShapingQuantizer::new(),
            lower_nsq: NoiseShapingQuantizer::new(),
            quantizer_workspace: super::nsq::QuantizerWorkspace::new(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    Quantizer(SilkError),
    Entropy(EncodeError),
}
impl From<EncodeError> for Error {
    fn from(e: EncodeError) -> Self {
        Self::Entropy(e)
    }
}
impl From<SilkError> for Error {
    fn from(e: SilkError) -> Self {
        Self::Quantizer(e)
    }
}
#[derive(Clone, Debug)]
pub struct Outcome {
    pub bits: u32,
    pub bytes: u32,
    pub iterations: u8,
    pub quantizer_trials: u8,
    pub damage_control: bool,
    pub restored_lower: bool,
    pub gain_locks: [bool; 4],
    pub pulses: [i8; 320],
    pub reconstructed: [i16; 320],
}
fn entropy(
    range: &mut RangeEncoder<'_>,
    indices: Indices,
    p: &Parameters,
    context: &mut EntropyContext,
    mode: u8,
    pulses: &[i8],
) -> Result<(), Error> {
    encode_entropy::encode_indices_mode(
        range,
        &indices.native(),
        if p.fs_khz == 16 { nlsf::WB } else { nlsf::NB_MB },
        p.fs_khz,
        p.subframes,
        mode,
        &mut context.previous_signal,
        &mut context.previous_lag,
    )?;
    encode_entropy::encode_pulses(range, pulses, indices.signal, indices.quant_offset, p.fs_khz * 5 * p.subframes)?;
    Ok(())
}
/// Quantize and entropy-code prepared analysis controls using the reference's
/// six adjustment iterations, cache, per-subframe gain locks and damage control.
/// Modes: 0 independent, 1 independent without LTP scale, 2 conditional.
/// Callers must supply the already processed/quantized initial gains and indices.
/// This primitive owns no input analysis, LBRR, LP filtering or input history.
#[expect(
    clippy::too_many_arguments,
    reason = "Keep the prepared-frame API compatible with callers supplying controls and workspace"
)]
pub fn encode(
    input: &[i16],
    control: &mut Control,
    indices: &mut Indices,
    state: &mut State,
    range: &mut RangeEncoder<'_>,
    scratch: &mut Scratch,
    coding_mode: u8,
    max_bits: i32,
    use_cbr: bool,
) -> Result<Outcome, Error> {
    let mut result = encode_stream(input, control, indices, state, range, scratch, coding_mode, max_bits, use_cbr)?;
    result.reconstructed[..input.len()].copy_from_slice(state.quantizer.reconstructed_frame(input.len()));
    Ok(result)
}

// Only the public prepared-frame API needs the reconstructed PCM.
#[expect(
    clippy::too_many_arguments,
    reason = "Share the prepared-frame API without copying reconstructed PCM into the stream result"
)]
pub(super) fn encode_stream(
    input: &[i16],
    control: &mut Control,
    indices: &mut Indices,
    state: &mut State,
    range: &mut RangeEncoder<'_>,
    scratch: &mut Scratch,
    coding_mode: u8,
    max_bits: i32,
    use_cbr: bool,
) -> Result<Outcome, Error> {
    let p = &mut control.nsq;
    if coding_mode > 2
        || max_bits < 0
        || range.buffer().len() > 1275
        || ![8, 12, 16].contains(&p.fs_khz)
        || ![2, 4].contains(&p.subframes)
        || input.len() != p.fs_khz * 5 * p.subframes
        || !(0..64).contains(&control.last_gain_index_previous)
        || !(0..64).contains(&state.last_gain_index)
        || control.gains_unquantized_q16[..p.subframes]
            .iter()
            .any(|&v| v <= 0)
        || indices.signal != p.signal_type
        || indices.quant_offset != p.quant_offset
        || indices.interpolation != i32::from(p.interpolation_q2)
    {
        return Err(Error::InvalidConfiguration);
    }
    indices.seed = (state.frame_counter & 3) as i32;
    state.frame_counter = state.frame_counter.wrapping_add(1);
    p.seed = indices.seed as u8;
    let bits_margin = if use_cbr { 5 } else { max_bits / 4 };
    let mut gain_multiplier = 256_i32;
    let mut found_lower = false;
    let mut found_upper = false;
    let mut bits_lower = 0;
    let mut bits_upper = 0;
    let mut multiplier_lower = 0;
    let mut multiplier_upper = 0;
    let mut id = gains::gains_id(&indices.gains[..p.subframes])?;
    let mut id_lower = -1;
    let mut id_upper = -1;
    let baseline = range.checkpoint(&mut scratch.base_bytes)?;
    scratch.base_nsq.clone_from(&state.quantizer);
    let previous_entropy = state.entropy;
    let seed = indices.seed;
    let mut saved_lower = None;
    let mut saved_last_gain = 0;
    let mut gain_locked = [false; 4];
    let mut best_multiplier = [0_i32; 4];
    let mut best_sum = [0_i32; 4];
    let mut result = Outcome {
        bits: 0,
        bytes: 0,
        iterations: 0,
        quantizer_trials: 0,
        damage_control: false,
        restored_lower: false,
        gain_locks: [false; 4],
        pulses: [0; 320],
        reconstructed: [0; 320],
    };
    let len = input.len();
    for iteration in 0..=6 {
        result.iterations = iteration + 1;
        let bits;
        if id == id_lower {
            bits = bits_lower;
        } else if id == id_upper {
            bits = bits_upper;
        } else {
            if iteration > 0 {
                range.restore(baseline, &scratch.base_bytes)?;
                state.quantizer.clone_from(&scratch.base_nsq);
                indices.seed = seed;
                p.seed = seed as u8;
                state.entropy = previous_entropy;
            }
            state
                .quantizer
                .quantize_with_workspace(p, input, &mut result.pulses[..len], &mut scratch.quantizer_workspace)?;
            result.quantizer_trials += 1;
            let before_entropy = if iteration == 6 && !found_lower {
                Some(range.checkpoint(&mut scratch.lower_bytes)?)
            } else {
                None
            };
            entropy(range, *indices, p, &mut state.entropy, coding_mode, &result.pulses[..len])?;
            let mut actual_bits = range.tell() as i32;
            if iteration == 6 && !found_lower && actual_bits > max_bits {
                range.restore(before_entropy.unwrap(), &scratch.lower_bytes)?;
                state.last_gain_index = control.last_gain_index_previous;
                indices.gains[..p.subframes].fill(4);
                if coding_mode != 2 {
                    indices.gains[0] = control.last_gain_index_previous;
                }
                state.entropy = previous_entropy;
                result.pulses[..len].fill(0);
                entropy(range, *indices, p, &mut state.entropy, coding_mode, &result.pulses[..len])?;
                actual_bits = range.tell() as i32;
                result.damage_control = true;
            }
            bits = actual_bits;
            if !use_cbr && iteration == 0 && bits <= max_bits {
                result.bits = bits as u32;
                break;
            }
        }
        result.bits = bits as u32;
        if iteration == 6 {
            if found_lower && (id == id_lower || bits > max_bits) {
                range.restore(saved_lower.unwrap(), &scratch.lower_bytes)?;
                state.quantizer.clone_from(&scratch.lower_nsq);
                state.last_gain_index = saved_last_gain;
                result.restored_lower = true;
            }
            break;
        }
        if bits > max_bits {
            if !found_lower && iteration >= 2 {
                p.lambda_q10 = p.lambda_q10.wrapping_add(p.lambda_q10 >> 1);
                found_upper = false;
                id_upper = -1;
            } else {
                found_upper = true;
                bits_upper = bits;
                multiplier_upper = gain_multiplier;
                id_upper = id;
            }
        } else if bits < max_bits - bits_margin {
            found_lower = true;
            bits_lower = bits;
            multiplier_lower = gain_multiplier;
            if id != id_lower {
                id_lower = id;
                saved_lower = Some(range.checkpoint(&mut scratch.lower_bytes)?);
                scratch.lower_nsq.clone_from(&state.quantizer);
                saved_last_gain = state.last_gain_index;
            }
        } else {
            break;
        }
        if !found_lower && bits > max_bits {
            for k in 0..p.subframes {
                let sum = result.pulses[k * p.fs_khz * 5..(k + 1) * p.fs_khz * 5]
                    .iter()
                    .map(|&x| i32::from(x).abs())
                    .sum();
                if iteration == 0 || (sum < best_sum[k] && !gain_locked[k]) {
                    best_sum[k] = sum;
                    best_multiplier[k] = gain_multiplier;
                } else {
                    gain_locked[k] = true;
                }
            }
        }
        if !(found_lower && found_upper) {
            gain_multiplier = if bits > max_bits {
                (gain_multiplier * 3 / 2).min(1024)
            } else {
                (gain_multiplier * 4 / 5).max(64)
            };
        } else {
            gain_multiplier =
                multiplier_lower + (multiplier_upper - multiplier_lower) * (max_bits - bits_lower) / (bits_upper - bits_lower);
            let difference = multiplier_upper - multiplier_lower;
            if gain_multiplier > multiplier_lower + (difference >> 2) {
                gain_multiplier = multiplier_lower + (difference >> 2);
            } else if gain_multiplier < multiplier_upper - (difference >> 2) {
                gain_multiplier = multiplier_upper - (difference >> 2);
            }
        }
        for k in 0..p.subframes {
            let multiplier = if gain_locked[k] { best_multiplier[k] } else { gain_multiplier };
            p.gains_q16[k] = lshift_sat(smulwb(control.gains_unquantized_q16[k], multiplier), 8);
        }
        state.last_gain_index = control.last_gain_index_previous;
        gains::quantize(
            &mut indices.gains[..p.subframes],
            &mut p.gains_q16[..p.subframes],
            &mut state.last_gain_index,
            coding_mode == 2,
        )?;
        id = gains::gains_id(&indices.gains[..p.subframes])?;
    }
    result.gain_locks = gain_locked;
    result.bits = range.tell();
    result.bytes = (result.bits + 7) >> 3;
    Ok(result)
}
