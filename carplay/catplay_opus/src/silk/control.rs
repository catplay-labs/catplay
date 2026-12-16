//! SILK encoder complexity, SNR and bandwidth transition filters.
use super::{SilkError, math::*};
mod tables;
use tables::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Complexity {
    pub level: u8,
    pub pitch_complexity: u8,
    pub pitch_threshold_q16: i32,
    pub pitch_lpc_order: u8,
    pub shaping_lpc_order: u8,
    pub shaping_lookahead: u16,
    pub delayed_decision_states: u8,
    pub interpolate_nlsfs: bool,
    pub nlsf_survivors: u8,
    pub warping_q16: i32,
    pub shape_window_length: u16,
}
/// Complexity setup for the reference's normal internal prediction order
/// (10 for narrow/medium band, 16 for wide band).
pub fn complexity(fs_khz: u32, level: u8) -> Result<Complexity, SilkError> {
    setup_complexity(fs_khz, if fs_khz == 16 { 16 } else { 10 }, level)
}
/// Exact helper including its prediction-order clamp.
pub fn setup_complexity(fs_khz: u32, prediction_order: u8, level: u8) -> Result<Complexity, SilkError> {
    if ![8, 12, 16].contains(&fs_khz) {
        return Err(SilkError::InvalidSampleRate);
    }
    if level > 10 || prediction_order == 0 || prediction_order > 16 {
        return Err(SilkError::InvalidPacket);
    }
    let (pitch, threshold, order, shape, lookahead, states, interp, survivors, warp) = match level {
        0 => (0, 52429, 6, 12, 3, 1, false, 2, false),
        1 => (1, 49807, 8, 14, 5, 1, false, 3, false),
        2 => (0, 52429, 6, 12, 3, 2, false, 2, false),
        3 => (1, 49807, 8, 14, 5, 2, false, 4, false),
        4..=5 => (1, 48497, 10, 16, 5, 2, true, 6, true),
        6..=7 => (1, 47186, 12, 20, 5, 3, true, 8, true),
        _ => (2, 45875, 16, 24, 5, 4, true, 16, true),
    };
    let la = lookahead * fs_khz as u16;
    Ok(Complexity {
        level,
        pitch_complexity: pitch,
        pitch_threshold_q16: threshold,
        pitch_lpc_order: order.min(prediction_order),
        shaping_lpc_order: shape,
        shaping_lookahead: la,
        delayed_decision_states: states,
        interpolate_nlsfs: interp,
        nlsf_survivors: survivors,
        warping_q16: if warp { fs_khz as i32 * 983 } else { 0 },
        shape_window_length: 5 * fs_khz as u16 + 2 * la,
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snr {
    pub target_rate_bps: i32,
    pub snr_db_q7: i32,
}
/// Preserve the requested bitrate separately from the adjusted lookup bitrate.
pub fn snr(fs_khz: u32, subframes: u8, target_rate_bps: i32) -> Result<Snr, SilkError> {
    if ![8, 12, 16].contains(&fs_khz) {
        return Err(SilkError::InvalidSampleRate);
    }
    if ![2, 4].contains(&subframes) {
        return Err(SilkError::InvalidDuration);
    }
    if !(0..=i32::MAX - 200).contains(&target_rate_bps) {
        return Err(SilkError::InvalidPacket);
    }
    let rate = target_rate_bps - if subframes == 2 { 2000 + fs_khz as i32 / 16 } else { 0 };
    let table: &[u8] = match fs_khz {
        8 => &NB,
        12 => &MB,
        _ => &WB,
    };
    let index = ((rate + 200) / 400 - 10).min(table.len() as i32 - 1);
    Ok(Snr {
        target_rate_bps,
        snr_db_q7: if index <= 0 { 0 } else { i32::from(table[index as usize]) * 21 },
    })
}
/// First adaptive high-pass log-frequency smoother. The C function updates only
/// this control parameter: it neither applies a filter nor updates smoother2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighPass {
    pub smoothed_log_q15: i32,
}
#[derive(Clone, Copy, Debug)]
pub struct HighPassInput {
    pub fs_khz: u32,
    pub previous_signal_type: u8,
    pub previous_lag: u32,
    pub quality_q15: i32,
    pub speech_activity_q8: u8,
}
impl Default for HighPass {
    fn default() -> Self {
        Self::new()
    }
}
impl HighPass {
    pub fn new() -> Self {
        Self {
            smoothed_log_q15: (lin2log(60 << 16) - (16 << 7)) << 8,
        }
    }
    pub fn update(&mut self, p: HighPassInput) -> Result<(), SilkError> {
        if ![8, 12, 16].contains(&p.fs_khz) {
            return Err(SilkError::InvalidSampleRate);
        }
        if p.previous_signal_type > 2
            || !(0..=32767).contains(&p.quality_q15)
            || (p.previous_signal_type == 2 && !(2 * p.fs_khz..=18 * p.fs_khz).contains(&p.previous_lag))
        {
            return Err(SilkError::InvalidPacket);
        }
        if p.previous_signal_type == 2 {
            let hz_q16 = ((p.fs_khz as i32 * 1000) << 16) / p.previous_lag as i32;
            let mut log = lin2log(hz_q16) - (16 << 7);
            log = smlawb(
                log,
                smulwb((-p.quality_q15) << 2, p.quality_q15),
                log - (lin2log(60 << 16) - (16 << 7)),
            );
            let mut delta = log.wrapping_sub(self.smoothed_log_q15 >> 8);
            if delta < 0 {
                delta = delta.wrapping_mul(3);
            }
            delta = delta.clamp(-51, 51);
            self.smoothed_log_q15 =
                smlawb(self.smoothed_log_q15, i32::from(p.speech_activity_q8) * delta, 6554).clamp(lin2log(60) << 8, lin2log(100) << 8);
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LowPass {
    pub filter_state: [i32; 2],
    /// Inclusive 0..=256 transition step.
    pub transition_frame: i32,
    /// Zero bypasses; negative switches down, positive switches up.
    pub mode: i32,
    /// Retained sampling rate used by the bandwidth-switch owner; untouched here.
    pub saved_fs_khz: i32,
}
impl LowPass {
    pub fn apply(&mut self, frame: &mut [i16]) -> Result<(), SilkError> {
        if !(0..=256).contains(&self.transition_frame)
            || self.mode.checked_add(self.transition_frame).is_none()
            || frame.len() > i32::MAX as usize
        {
            return Err(SilkError::InvalidPacket);
        }
        if self.mode == 0 {
            return Ok(());
        }
        let position = (256 - self.transition_frame) << 10;
        let index = (position >> 16) as usize;
        let factor = position & 65535;
        let b = interpolate(&LP_B, index, factor);
        let a = interpolate(&LP_A, index, factor);
        self.transition_frame = (self.transition_frame + self.mode).clamp(0, 256);
        biquad(frame, b, a, &mut self.filter_state);
        Ok(())
    }
}
fn interpolate<const N: usize>(table: &[[i32; N]; 5], index: usize, factor: i32) -> [i32; N] {
    let mut out = table[index];
    if index < 4 && factor > 0 {
        for k in 0..N {
            let difference = table[index + 1][k] - table[index][k];
            out[k] = if factor < 32768 {
                smlawb(table[index][k], difference, factor)
            } else {
                smlawb(table[index + 1][k], difference, factor - 65536)
            };
        }
    }
    out
}
fn biquad(frame: &mut [i16], b: [i32; 3], a: [i32; 2], state: &mut [i32; 2]) {
    let a0 = a[0].wrapping_neg();
    let a1 = a[1].wrapping_neg();
    for x in frame {
        let input = i32::from(*x);
        let out = smlawb(state[0], b[0], input).wrapping_shl(2);
        state[0] = state[1].wrapping_add(rshift_round(smulwb(out, a0 & 16383), 14));
        state[0] = smlawb(state[0], out, a0 >> 14);
        state[0] = smlawb(state[0], b[1], input);
        state[1] = rshift_round(smulwb(out, a1 & 16383), 14);
        state[1] = smlawb(state[1], out, a1 >> 14);
        state[1] = smlawb(state[1], b[2], input);
        *x = sat16(out.wrapping_add(16383) >> 14);
    }
}
