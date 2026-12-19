//! Fixed-point LPC front-end for SILK pitch analysis.
use super::{math::*, pitch, vad::Activity};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnalysisError {
    InvalidConfiguration,
    InvalidFrameLength,
    OutputTooSmall,
    Pitch(pitch::PitchError),
}
/// Fields supplied by the upstream encoder controller and VAD.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Config {
    pub fs_khz: u32,
    pub subframes: u8,
    pub lpc_order: u8,
    pub pitch_complexity: u8,
    pub threshold1_q16: i32,
    pub previous_lag: i32,
    pub correlation_q15: i32,
    pub signal_type: u8,
    pub previous_signal_type: u8,
    pub first_frame_after_reset: bool,
    pub activity: Activity,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Analysis {
    pub pitch: pitch::Pitch,
    pub signal_type: u8,
    pub prediction_gain_q16: i32,
}
pub struct Scratch {
    window: [i16; 384],
    scaled: [i16; 384],
    pitch: pitch::Scratch,
}
impl Scratch {
    pub const fn new() -> Self {
        Self {
            window: [0; 384],
            scaled: [0; 384],
            pitch: pitch::Scratch::new(),
        }
    }
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Analyse 20 ms history + 10/20 ms frame + 2 ms lookahead.
/// Writes the full LPC residual to the output prefix; its remaining tail is untouched.
/// Validation precedes all output/scratch writes.
pub fn analyse(input: &[i16], c: Config, residual: &mut [i16], s: &mut Scratch) -> Result<Analysis, AnalysisError> {
    if !matches!(c.fs_khz, 8 | 12 | 16)
        || !matches!(c.subframes, 2 | 4)
        || c.lpc_order < 6
        || !c.lpc_order.is_multiple_of(2)
        || c.lpc_order > if c.fs_khz == 16 { 16 } else { 10 }
        || c.pitch_complexity > 2
        || !(0..=65536).contains(&c.threshold1_q16)
        || !(0..=18 * c.fs_khz as i32).contains(&c.previous_lag)
        || !(0..=32768).contains(&c.correlation_q15)
        || c.signal_type > 2
        || c.previous_signal_type > 2
        || !(-32768..=32767).contains(&c.activity.input_tilt_q15)
    {
        return Err(AnalysisError::InvalidConfiguration);
    }
    let fs = c.fs_khz as usize;
    let sub = c.subframes as usize;
    let order = c.lpc_order as usize;
    let n = (22 + 5 * sub) * fs;
    if input.len() != n {
        return Err(AnalysisError::InvalidFrameLength);
    }
    if residual.len() < n {
        return Err(AnalysisError::OutputTooSmall);
    }
    let lookahead = 2 * fs;
    let win = (5 * sub + 4) * fs;
    let x = &input[n - win..];
    let window = &mut s.window[..win];
    sine_window(&x[..lookahead], &mut window[..lookahead], true);
    window[lookahead..win - lookahead].copy_from_slice(&x[lookahead..win - lookahead]);
    sine_window(&x[win - lookahead..], &mut window[win - lookahead..], false);
    let mut ac = [0_i32; 17];
    autocorrelation(window, &mut ac[..=order], &mut s.scaled[..win]);
    ac[0] = smlawb(ac[0], ac[0], 66).wrapping_add(1);
    let mut rc = [0_i16; 16];
    let energy = schur(&ac[..=order], &mut rc[..order]);
    let prediction_gain_q16 = div32_var_q(ac[0], energy.max(1), 16);
    let mut a = [0_i32; 16];
    step_up(&rc[..order], &mut a[..order]);
    let mut coefficients = [0_i16; 16];
    for i in 0..order {
        coefficients[i] = sat16(a[i] >> 12);
    }
    bwexpander(&mut coefficients[..order], 64881);
    lpc_analysis_filter(&mut residual[..n], input, &coefficients[..order]);
    let pitch = if c.signal_type != 0 && !c.first_frame_after_reset {
        // SILK_FIX_CONST adds0.5 even for negative constants before truncation.
        let mut threshold = 4915 - 32 * order as i32;
        threshold = smlawb(threshold, -209714, i32::from(c.activity.speech_activity_q8));
        threshold -= 1228 * i32::from(c.previous_signal_type >> 1);
        threshold = smlawb(threshold, -1637, c.activity.input_tilt_q15);
        pitch::estimate(
            &residual[..n - lookahead],
            pitch::Config {
                fs_khz: c.fs_khz,
                subframes: c.subframes,
                complexity: c.pitch_complexity,
                threshold1_q16: c.threshold1_q16,
                threshold2_q13: i32::from(sat16(threshold)),
                previous_lag: c.previous_lag,
                correlation_q15: c.correlation_q15,
            },
            &mut s.pitch,
        )
        .map_err(AnalysisError::Pitch)?
    } else {
        pitch::Pitch {
            voiced: false,
            lags: [0; 4],
            lag_index: 0,
            contour_index: 0,
            correlation_q15: 0,
        }
    };
    let signal_type = if c.signal_type != 0 && !c.first_frame_after_reset {
        if pitch.voiced { 2 } else { 1 }
    } else {
        c.signal_type
    };
    Ok(Analysis {
        pitch,
        signal_type,
        prediction_gain_q16,
    })
}

pub(crate) fn sine_window(input: &[i16], output: &mut [i16], rising: bool) {
    const FREQ: [i32; 27] = [
        12111, 9804, 8235, 7100, 6239, 5565, 5022, 4575, 4202, 3885, 3612, 3375, 3167, 2984, 2820, 2674, 2542, 2422, 2313, 2214, 2123,
        2038, 1961, 1889, 1822, 1760, 1702,
    ];
    let n = input.len();
    let frequency = FREQ[n / 4 - 4];
    let coefficient = smulwb(frequency, -frequency);
    let (mut s0, mut s1) = if rising {
        (0, frequency + (n as i32 >> 3))
    } else {
        (65536, 65536 + (coefficient >> 1) + (n as i32 >> 4))
    };
    for k in (0..n).step_by(4) {
        output[k] = smulwb((s0 + s1) >> 1, i32::from(input[k])) as i16;
        output[k + 1] = smulwb(s1, i32::from(input[k + 1])) as i16;
        s0 = (smulwb(s1, coefficient) + (s1 << 1) - s0 + 1).min(65536);
        output[k + 2] = smulwb((s0 + s1) >> 1, i32::from(input[k + 2])) as i16;
        output[k + 3] = smulwb(s0, i32::from(input[k + 3])) as i16;
        s1 = (smulwb(s0, coefficient) + (s0 << 1) - s1).min(65536);
    }
}
fn log2(x: i32) -> i32 {
    31 - x.leading_zeros() as i32
}
pub(crate) fn autocorrelation(input: &[i16], out: &mut [i32], scaled: &mut [i16]) -> i32 {
    let n = input.len();
    let estimate_shift = log2((n + n / 16) as i32) as u32;
    let mut energy = 1 + ((n as i32) << 7);
    for &x in input {
        energy = energy.wrapping_add((i32::from(x) * i32::from(x)) >> estimate_shift);
    }
    energy = energy.wrapping_add(energy >> 7);
    let shift = ((log2(energy) - 30 + estimate_shift as i32 + 1) / 2).max(0) as u32;
    let samples = if shift > 0 {
        for (out, &x) in scaled.iter_mut().zip(input) {
            *out = rshift_round(i32::from(x), shift) as i16;
        }
        &scaled[..]
    } else {
        input
    };
    let lag = out.len() - 1;
    let fast_n = n - lag;
    crate::dsp::pitch_xcorr(&samples[..fast_n], samples, out).expect("autocorrelation span");
    for (k, value) in out.iter_mut().enumerate() {
        let mut tail = 0_i32;
        for i in k + fast_n..n {
            tail = tail.wrapping_add(i32::from(samples[i]) * i32::from(samples[i - k]));
        }
        *value = value.wrapping_add(tail);
    }
    let mut scale = 2 * shift as i32;
    if shift == 0 {
        out[0] = out[0].wrapping_add(1);
    }
    if out[0] < 268435456 {
        let shift = (28 - log2(out[0])) as u32;
        scale -= shift as i32;
        for x in out {
            *x = x.wrapping_shl(shift);
        }
    } else if out[0] >= 536870912 {
        let shift = if out[0] >= 1073741824 { 2 } else { 1 };
        scale += shift;
        for x in out {
            *x >>= shift;
        }
    }
    scale
}

fn schur(ac: &[i32], rc: &mut [i16]) -> i32 {
    let order = rc.len();
    let zeros = ac[0].leading_zeros();
    let mut c = [[0_i32; 2]; 17];
    for (i, &x) in ac.iter().enumerate() {
        let value = if zeros < 2 { x >> 1 } else { x.wrapping_shl(zeros - 2) };
        c[i] = [value; 2];
    }
    rc.fill(0);
    for k in 0..order {
        if c[k + 1][0].wrapping_abs() >= c[0][1] {
            rc[k] = if c[k + 1][0] > 0 { -32440 } else { 32440 };
            break;
        }
        let reflection = i32::from(sat16(-(c[k + 1][0] / (c[0][1] >> 15).max(1))));
        rc[k] = reflection as i16;
        for n in 0..order - k {
            let first = c[n + k + 1][0];
            let second = c[n][1];
            c[n + k + 1][0] = smlawb(first, second.wrapping_shl(1), reflection);
            c[n][1] = smlawb(second, first.wrapping_shl(1), reflection);
        }
    }
    c[0][1].max(1)
}
fn step_up(rc: &[i16], a: &mut [i32]) {
    for k in 0..rc.len() {
        let reflection = i32::from(rc[k]);
        for n in 0..k.div_ceil(2) {
            let first = a[n];
            let second = a[k - n - 1];
            a[n] = smlawb(first, second.wrapping_shl(1), reflection);
            a[k - n - 1] = smlawb(second, first.wrapping_shl(1), reflection);
        }
        a[k] = -reflection.wrapping_shl(9);
    }
}
