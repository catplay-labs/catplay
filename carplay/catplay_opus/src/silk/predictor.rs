//! Fixed-point SILK prediction analysis.
pub use super::ltp::Error;
use super::{
    ltp,
    math::*,
    prediction::{self, PredictionOrder, PredictionScratch},
};

#[derive(Clone, Copy, Debug)]
pub struct PredictorConfig {
    pub order: PredictionOrder,
    /// Number of current samples in each subframe: 40, 60 or 80.
    pub subframe_length: usize,
    pub subframes: usize,
    pub first_frame_after_reset: bool,
    pub interpolate: bool,
    pub speech_activity_q8: i32,
    pub survivors: usize,
    pub signal_type: u8,
    pub packet_loss_percent: i32,
    pub frames_per_packet: i32,
    pub lbrr: bool,
    pub snr_db_q7: i32,
    /// SILK coding mode: 0 independent, 1 independent without LTP scaling, 2 conditional.
    pub conditional_coding: i32,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PredictorState {
    pub previous_nlsf_q15: [i16; 16],
    pub sum_log_gain_q7: i32,
    /// Pitch analysis state, preserved by predictor analysis in the pinned codec.
    pub ltp_correlation_q15: i32,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PredictorControls {
    // Inputs from noise shaping and pitch analysis.
    pub gains_q16: [i32; 4],
    pub pitch_lags: [i32; 4],
    pub coding_quality_q14: i32,
    // Outputs; inactive subframe/order slots retain their input contents.
    pub lpc_q12: [[i16; 16]; 2],
    pub ltp_q14: [i16; 20],
    pub ltp_prediction_gain_q7: i32,
    pub ltp_scale_q14: i32,
    pub residual_energy: [i32; 4],
    pub residual_energy_q: [i32; 4],
    pub nlsf_indices: [i8; 17],
    pub ltp_indices: [i8; 4],
    pub periodicity_index: i8,
    pub ltp_scale_index: i8,
    pub nlsf_interpolation_q2: u8,
}
/// Caller-owned scratch, reusable across voiced/unvoiced frames.
pub struct PredictorScratch {
    prediction: PredictionScratch,
    prefiltered: [i16; 384],
}
impl PredictorScratch {
    pub const fn new() -> Self {
        Self {
            prediction: PredictionScratch::new(),
            prefiltered: [0; 384],
        }
    }
}
impl Default for PredictorScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Faithful `silk_find_pred_coefs_FIX`. Both start indices point at the first
/// current sample; the buffers carry preceding pitch/LPC history. The pitch
/// residual additionally carries five samples beyond the current frame.
#[expect(clippy::too_many_arguments, reason = "Input and residual have independent history offsets")]
pub fn analyze(
    config: &PredictorConfig,
    state: &mut PredictorState,
    controls: &mut PredictorControls,
    input: &[i16],
    input_start: usize,
    pitch_residual: &[i16],
    pitch_start: usize,
    scratch: &mut PredictorScratch,
) -> Result<(), Error> {
    let c = *config;
    let len = c.subframe_length;
    let n = c.subframes;
    let d = c.order.len();
    if !matches!(len, 40 | 60 | 80)
        || !matches!(n, 2 | 4)
        || c.signal_type > 2
        || !(0..=256).contains(&c.speech_activity_q8)
        || !(1..=32).contains(&c.survivors)
        || !(0..=100).contains(&c.packet_loss_percent)
        || !(1..=3).contains(&c.frames_per_packet)
        || !(0..=2).contains(&c.conditional_coding)
        || !(0..=16384).contains(&controls.coding_quality_q14)
        || controls.gains_q16[..n].iter().any(|&v| v <= 0)
        || !(0..=32767).contains(&state.sum_log_gain_q7)
    {
        return Err(Error::Configuration);
    }
    if input_start < d {
        return Err(Error::History);
    }
    if input_start
        .checked_add(n * len)
        .is_none_or(|end| end > input.len())
    {
        return Err(Error::Buffer);
    }
    // Validate both histories before mutating outputs or cumulative state.
    if c.signal_type == 2 {
        if pitch_start
            .checked_add(n * len + 5)
            .is_none_or(|end| end > pitch_residual.len())
        {
            return Err(Error::Buffer);
        }
        for (k, &lag) in controls.pitch_lags[..n].iter().enumerate() {
            if lag < 2 || lag as usize + 2 > input_start - d + k * len || lag as usize + 2 > pitch_start + k * len {
                return Err(Error::History);
            }
        }
    }
    let mut minimum = i32::MAX >> 6;
    for &gain in &controls.gains_q16[..n] {
        minimum = minimum.min(gain);
    }
    let mut inverse = [0; 4];
    let mut local = [0; 4];
    for i in 0..n {
        inverse[i] = div32_var_q(minimum, controls.gains_q16[i], 14).max(100);
        local[i] = 65536 / inverse[i];
    }
    let pre = &mut scratch.prefiltered[..n * (len + d)];
    if c.signal_type == 2 {
        let correlations = ltp::find(pitch_residual, pitch_start, &controls.pitch_lags, len, n)?;
        let quantized = ltp::quantize(&correlations, len, n, state.sum_log_gain_q7)?;
        controls.ltp_q14[..n * 5].copy_from_slice(&quantized.coefficients_q14[..n * 5]);
        controls.ltp_indices[..n].copy_from_slice(&quantized.indices[..n]);
        controls.periodicity_index = quantized.periodicity_index;
        controls.ltp_prediction_gain_q7 = quantized.prediction_gain_db_q7;
        state.sum_log_gain_q7 = quantized.sum_log_gain_q7;
        let scale = ltp::scale_control(
            c.packet_loss_percent,
            c.frames_per_packet,
            c.lbrr,
            c.snr_db_q7,
            controls.ltp_prediction_gain_q7,
            c.conditional_coding,
        );
        controls.ltp_scale_index = scale.index;
        controls.ltp_scale_q14 = scale.scale_q14;
        ltp::analysis_filter(
            pre,
            input,
            input_start - d,
            &controls.ltp_q14,
            &controls.pitch_lags,
            &inverse,
            len,
            n,
            d,
        )?;
    } else {
        for k in 0..n {
            for i in 0..len + d {
                pre[k * (len + d) + i] = smulwb(inverse[k], i32::from(input[input_start - d + k * len + i])) as i16;
            }
        }
        controls.ltp_q14[..n * 5].fill(0);
        controls.ltp_prediction_gain_q7 = 0;
        state.sum_log_gain_q7 = 0;
        controls.ltp_scale_q14 = 0;
    }
    let min_inverse = if c.first_frame_after_reset {
        10737418
    } else {
        let gain = log2lin(smlawb(16 << 7, controls.ltp_prediction_gain_q7, 21845));
        let maximum = smulww(10000, smlawb(65536, 196608, controls.coding_quality_q14));
        div32_var_q(gain, maximum, 14)
    };
    // The zeroed inactive NLSF slots are copied into state by the C encoder too.
    let mut nlsf = [0; 16];
    controls.nlsf_interpolation_q2 = prediction::find_lpc(
        pre,
        &state.previous_nlsf_q15,
        prediction::FindLpcConfig {
            order: c.order,
            subframe_length: len,
            subframes: n,
            min_inverse_gain_q30: min_inverse,
            interpolate: c.interpolate,
            first_frame_after_reset: c.first_frame_after_reset,
        },
        &mut nlsf,
        &mut scratch.prediction,
    );
    prediction::process_nlsfs(
        &mut nlsf,
        &state.previous_nlsf_q15,
        prediction::ProcessNlsfConfig {
            order: c.order,
            speech_activity_q8: c.speech_activity_q8,
            subframes: n,
            interpolation_q2: controls.nlsf_interpolation_q2,
            survivors: c.survivors,
            signal_type: c.signal_type,
        },
        &mut controls.lpc_q12,
        &mut controls.nlsf_indices,
        &mut scratch.prediction,
    );
    residual_energy(
        pre,
        &controls.lpc_q12,
        &local,
        c.order,
        len,
        n,
        &mut controls.residual_energy,
        &mut controls.residual_energy_q,
        &mut scratch.prediction.residual,
    )?;
    state.previous_nlsf_q15 = nlsf;
    Ok(())
}

/// Quantized-LPC residual energy for each stacked subframe, including the
/// reference's gain normalization and the signed Q exponents. Inactive slots
/// of `energy` and `q` are preserved.
#[expect(
    clippy::too_many_arguments,
    reason = "The public API returns energy and scale in caller-owned buffers"
)]
pub fn residual_energy(
    input: &[i16],
    coefficients: &[[i16; 16]; 2],
    gains: &[i32; 4],
    order: PredictionOrder,
    len: usize,
    n: usize,
    energy: &mut [i32; 4],
    q: &mut [i32; 4],
    scratch: &mut [i16; 192],
) -> Result<(), Error> {
    if !matches!(n, 2 | 4) || !matches!(len, 40 | 60 | 80) || gains[..n].iter().any(|&g| g <= 0) {
        return Err(Error::Configuration);
    }
    let d = order.len();
    let offset = len + d;
    if input.len() < n * offset {
        return Err(Error::Buffer);
    }
    for half in 0..n / 2 {
        let residual = &mut scratch[..2 * offset];
        lpc_analysis_filter(
            residual,
            &input[half * 2 * offset..(half + 1) * 2 * offset],
            &coefficients[half][..d],
        );
        for j in 0..2 {
            let k = half * 2 + j;
            let (value, shift) = sum_sqr_shift(&residual[d + j * offset..d + j * offset + len]);
            energy[k] = value;
            q[k] = -(shift as i32);
        }
    }
    for i in 0..n {
        let lz1 = energy[i].leading_zeros() as i32 - 1;
        let lz2 = gains[i].leading_zeros() as i32 - 1;
        let gain = gains[i].wrapping_shl(lz2 as u32);
        let square = smmul(gain, gain);
        energy[i] = smmul(square, energy[i].wrapping_shl(lz1 as u32));
        q[i] += lz1 + 2 * lz2 - 64;
    }
    Ok(())
}

/// Add regularization noise to a square covariance matrix and signal energy.
pub fn regularize_correlations(matrix: &mut [i32], energy: &mut i32, noise: i32, d: usize) {
    assert!(d > 0 && d <= 16 && matrix.len() >= d * d);
    for i in 0..d {
        matrix[i * d + i] = matrix[i * d + i].wrapping_add(noise);
    }
    *energy = energy.wrapping_add(noise);
}

/// Covariance-domain residual energy, with the original Q normalization and
/// one bit of saturation headroom for interpolation.
pub fn residual_energy_covariance(coefficients: &[i16], matrix: &[i32], cross: &[i32], energy: i32, coefficient_q: u32) -> i32 {
    let d = coefficients.len();
    assert!((1..=16).contains(&d) && matrix.len() >= d * d && cross.len() >= d && (1..16).contains(&coefficient_q));
    let mut extra = 16 - coefficient_q as i32;
    let max_c = coefficients
        .iter()
        .map(|&v| i32::from(v).abs())
        .max()
        .unwrap();
    extra = extra.min(max_c.leading_zeros() as i32 - 17);
    let max_w = matrix[0].max(matrix[d * d - 1]);
    let bound = (d as i32).wrapping_mul(smulwb(max_w, max_c) >> 4);
    extra = extra.min(bound.leading_zeros() as i32 - 5).max(0);
    let shifts = 16 - coefficient_q as i32 - extra;
    let mut c = [0i32; 16];
    for i in 0..d {
        c[i] = i32::from(coefficients[i]).wrapping_shl(extra as u32);
    }
    let mut tmp = 0;
    for i in 0..d {
        tmp = smlawb(tmp, cross[i], c[i]);
    }
    let mut nrg = (energy >> (1 + shifts)).wrapping_sub(tmp);
    let mut quadratic = 0;
    for i in 0..d {
        tmp = 0;
        for j in i + 1..d {
            tmp = smlawb(tmp, matrix[i * d + j], c[j]);
        }
        tmp = smlawb(tmp, matrix[i * d + i] >> 1, c[i]);
        quadratic = smlawb(quadratic, tmp, c[i]);
    }
    nrg = nrg.wrapping_add(quadratic.wrapping_shl(shifts as u32));
    if nrg < 1 {
        1
    } else if nrg > (i32::MAX >> (shifts + 2)) {
        i32::MAX >> 1
    } else {
        nrg.wrapping_shl((shifts + 1) as u32)
    }
}
