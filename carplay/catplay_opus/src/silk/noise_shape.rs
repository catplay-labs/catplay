//! Fixed-point SILK noise shaping.
use super::{
    math::*,
    pitch_analysis::{autocorrelation, sine_window},
    vad::sigmoid_q15,
};
mod lpc;

/// Encoder/VAD/pitch controls. Rates are 8/12/16 kHz, with two or four
/// 5 ms subframes, even shaping order 2..24, and 3 or 5 ms lookahead.
#[derive(Clone, Copy, Debug)]
pub struct Parameters {
    pub fs_khz: u32,
    pub subframes: u8,
    pub shaping_order: u8,
    pub lookahead_ms: u8,
    pub warping_q16: i32,
    pub snr_db_q7: i32,
    pub speech_activity_q8: u8,
    pub signal_type: u8,
    pub use_cbr: bool,
    pub ltp_correlation_q15: i32,
    pub prediction_gain_q16: i32,
    pub input_quality_bands_q15: [i32; 4],
    pub pitch_lags: [i32; 4],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub harmonic_shape_gain_smth_q16: i32,
    pub tilt_smth_q16: i32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Controls {
    pub ar_q13: [i16; 96],
    pub gains_q16: [i32; 4],
    pub lf_shaping_q14: [i32; 4],
    pub tilt_q14: [i32; 4],
    pub harmonic_shape_gain_q14: [i32; 4],
    pub input_quality_q14: i32,
    pub coding_quality_q14: i32,
    pub quantizer_offset_type: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Buffer,
    History,
}
/// Caller-owned window, correlation, Schur and warped-filter workspace.
pub struct Scratch {
    windowed: [i16; 240],
    scaled: [i16; 240],
    correlation: [i32; 25],
    reflection: [i32; 24],
    ar: [i32; 24],
    lpc: lpc::Workspace,
}
impl Scratch {
    pub const fn new() -> Self {
        Self {
            windowed: [0; 240],
            scaled: [0; 240],
            correlation: [0; 25],
            reflection: [0; 24],
            ar: [0; 24],
            lpc: lpc::Workspace::new(),
        }
    }
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}
/// Compute noise shaping from input with preceding and following lookahead.
/// `start` indexes the first current sample; `pitch_residual` starts at that sample.
/// Inactive AR/gain/LF slots are zero; smoothing produces all four tilt/harmonic slots.
pub fn analyse(
    input: &[i16],
    start: usize,
    pitch_residual: &[i16],
    p: Parameters,
    state: &mut State,
    scratch: &mut Scratch,
) -> Result<Controls, Error> {
    if !matches!(p.fs_khz, 8 | 12 | 16)
        || !matches!(p.subframes, 2 | 4)
        || p.shaping_order < 2
        || p.shaping_order > 24
        || !p.shaping_order.is_multiple_of(2)
        || !matches!(p.lookahead_ms, 3 | 5)
        || !(0..=32767).contains(&p.warping_q16)
        || !(0..=32768).contains(&p.ltp_correlation_q15)
        || p.prediction_gain_q16 < 0
        || p.signal_type > 2
        || !(0..=6400).contains(&p.snr_db_q7)
        || p.input_quality_bands_q15
            .iter()
            .any(|&q| !(0..=32767).contains(&q))
    {
        return Err(Error::Configuration);
    }
    let fs = p.fs_khz as usize;
    let n = p.subframes as usize;
    let len = 5 * fs;
    let la = p.lookahead_ms as usize * fs;
    let win = len + 2 * la;
    let order = p.shaping_order as usize;
    if start < la {
        return Err(Error::History);
    }
    if start
        .checked_add(n * len + la)
        .is_none_or(|end| end > input.len())
        || pitch_residual.len() < n * len
    {
        return Err(Error::Buffer);
    }
    if p.signal_type == 2 && p.pitch_lags[..n].iter().any(|&v| v <= 0 || v > 32767) {
        return Err(Error::Configuration);
    }
    let input_quality = (p.input_quality_bands_q15[0] + p.input_quality_bands_q15[1]) >> 2;
    let coding_quality = sigmoid_q15(rshift_round(p.snr_db_q7 - 2560, 4)) >> 1;
    let mut snr = p.snr_db_q7;
    if !p.use_cbr {
        let b = 256 - i32::from(p.speech_activity_q8);
        let b = smulwb(b << 8, b);
        snr = snr.wrapping_add(smulwb((-8i32).wrapping_mul(b), smulwb(16384 + input_quality, coding_quality)));
    }
    if p.signal_type == 2 {
        snr = snr.wrapping_add(smulwb(512, p.ltp_correlation_q15));
    } else {
        snr = snr.wrapping_add(smulwb(3072 + smulwb(-104858, p.snr_db_q7), 16384 - input_quality));
    }
    let mut offset = 0;
    if p.signal_type != 2 {
        let samples = 2 * fs;
        let segments = 5 * n / 2;
        let mut variation = 0;
        let mut previous = 0;
        for k in 0..segments {
            let (energy, scale) = sum_sqr_shift(&pitch_residual[k * samples..(k + 1) * samples]);
            let log = lin2log(energy + (samples as i32 >> scale));
            if k > 0 {
                variation += (log - previous).abs();
            }
            previous = log;
        }
        offset = u8::from(variation <= 77 * (segments as i32 - 1));
    }
    let strength = smulwb(p.prediction_gain_q16, 66);
    let bw = div32_var_q(61604, 65536i32.wrapping_add(smulww(strength, strength)), 16);
    let warp = if p.warping_q16 > 0 {
        p.warping_q16 + smulwb(coding_quality, 2621)
    } else {
        0
    };
    let mut out = Controls {
        ar_q13: [0; 96],
        gains_q16: [0; 4],
        lf_shaping_q14: [0; 4],
        tilt_q14: [0; 4],
        harmonic_shape_gain_q14: [0; 4],
        input_quality_q14: input_quality,
        coding_quality_q14: coding_quality,
        quantizer_offset_type: offset,
    };
    for k in 0..n {
        let pos = start - la + k * len;
        let flat = 3 * fs;
        let slope = (win - flat) / 2;
        sine_window(&input[pos..pos + slope], &mut scratch.windowed[..slope], true);
        scratch.windowed[slope..slope + flat].copy_from_slice(&input[pos + slope..pos + slope + flat]);
        sine_window(
            &input[pos + slope + flat..pos + win],
            &mut scratch.windowed[slope + flat..win],
            false,
        );
        let corr = &mut scratch.correlation[..=order];
        let scale = if p.warping_q16 > 0 {
            lpc::warped_autocorrelation(&scratch.windowed[..win], corr, warp, &mut scratch.lpc)
        } else {
            autocorrelation(&scratch.windowed[..win], corr, &mut scratch.scaled[..win])
        };
        corr[0] = corr[0].wrapping_add(smulwb(corr[0] >> 4, 31).max(1));
        let rc = &mut scratch.reflection[..order];
        let mut energy = lpc::schur64(corr, rc, &mut scratch.lpc);
        let ar = &mut scratch.ar[..order];
        lpc::k2a(rc, ar);
        let mut q = -scale;
        if q & 1 != 0 {
            q -= 1;
            energy >>= 1;
        }
        let mut gain = lshift_sat(sqrt_approx(energy), (16 - (q >> 1)) as u32);
        if p.warping_q16 > 0 {
            let mult = lpc::warped_gain(ar, warp);
            if gain < 16384 {
                gain = smulww(gain, mult);
            } else {
                gain = smulww(rshift_round(gain, 1), mult);
                gain = if gain >= i32::MAX >> 1 { i32::MAX } else { gain.wrapping_shl(1) };
            }
        }
        out.gains_q16[k] = gain;
        bwexpander32(ar, bw);
        if p.warping_q16 > 0 {
            lpc::limit_warped(ar, warp);
            for (dst, &coefficient) in out.ar_q13[k * 24..k * 24 + order].iter_mut().zip(ar.iter()) {
                *dst = sat16(rshift_round(coefficient, 11));
            }
        } else {
            lpc_fit(&mut out.ar_q13[k * 24..k * 24 + order], ar, 13, 24);
        }
    }
    let gain_mult = log2lin(-(-2048i32).wrapping_add(smulwb(snr, 10486)));
    let gain_add = log2lin(2048 + smulwb(256, 10486));
    for k in 0..n {
        let gain = smulww(out.gains_q16[k], gain_mult).wrapping_add(gain_add);
        out.gains_q16[k] = if gain < 0 { i32::MAX } else { gain };
    }
    let strength = (64 * (4096 + smulwb(4096, p.input_quality_bands_q15[0] - 32768)) * i32::from(p.speech_activity_q8)) >> 8;

    let tilt = if p.signal_type == 2 {
        for k in 0..n {
            let b = 3277 / fs as i32 + 49152 / p.pitch_lags[k];
            out.lf_shaping_q14[k] = (16384 - b - smulwb(strength, b)).wrapping_shl(16) | i32::from((b - 16384) as u16);
        }
        -16384 - smulwb(49152, smulwb(5872026, i32::from(p.speech_activity_q8)))
    } else {
        let b = 21299 / fs as i32;
        let packed = (16384 - b - smulwb(strength, smulwb(39322, b))).wrapping_shl(16) | i32::from((b - 16384) as u16);
        out.lf_shaping_q14[..n].fill(packed);
        -16384
    };
    let harmonic = if p.signal_type == 2 {
        let gain = 19661 + smulwb(65536 - smulwb(262144 - (coding_quality << 4), input_quality), 13107);
        smulwb(gain << 1, sqrt_approx(p.ltp_correlation_q15 << 15))
    } else {
        0
    };
    for k in 0..4 {
        state.harmonic_shape_gain_smth_q16 = state
            .harmonic_shape_gain_smth_q16
            .wrapping_add(smulwb(harmonic.wrapping_sub(state.harmonic_shape_gain_smth_q16), 26214));
        state.tilt_smth_q16 = state
            .tilt_smth_q16
            .wrapping_add(smulwb(tilt.wrapping_sub(state.tilt_smth_q16), 26214));
        out.harmonic_shape_gain_q14[k] = rshift_round(state.harmonic_shape_gain_smth_q16, 2);
        out.tilt_q14[k] = rshift_round(state.tilt_smth_q16, 2);
    }
    Ok(out)
}
