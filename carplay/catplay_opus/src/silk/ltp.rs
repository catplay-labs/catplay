//! Fixed-point SILK long-term prediction and gain quantization.
use super::{
    math::{lin2log, log2lin, rshift_round, sat16, smulwb, sum_sqr_shift},
    tables::*,
};

#[derive(Clone, Debug, PartialEq, Eq)]
/// Normalized correlations from [`find`]. Inactive subframe slots are zero.
pub struct Correlations {
    pub xx_q17: [i32; 100],
    pub xy_q17: [i32; 20],
}
impl Default for Correlations {
    fn default() -> Self {
        Self {
            xx_q17: [0; 100],
            xy_q17: [0; 20],
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
/// Quantized coefficients and updated state. Inactive subframe slots are zero.
pub struct Quantized {
    pub coefficients_q14: [i16; 20],
    pub indices: [i8; 4],
    pub periodicity_index: i8,
    pub sum_log_gain_q7: i32,
    pub prediction_gain_db_q7: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Buffer,
    History,
}
fn valid(len: usize, n: usize) -> bool {
    matches!(len, 40 | 60 | 80) && matches!(n, 2 | 4)
}
/// Find normalized Q17 correlations. `start` indexes the first current sample;
/// input includes preceding pitch history and five samples after the frame.
pub fn find(input: &[i16], start: usize, lags: &[i32; 4], len: usize, n: usize) -> Result<Correlations, Error> {
    if !valid(len, n) {
        return Err(Error::Configuration);
    }
    if start
        .checked_add(n * len + 5)
        .is_none_or(|end| end > input.len())
    {
        return Err(Error::Buffer);
    }
    if lags[..n]
        .iter()
        .enumerate()
        .any(|(k, &lag)| lag < 2 || lag as usize + 2 > start + k * len)
    {
        return Err(Error::History);
    }
    let mut out = Correlations::default();
    for (k, &lag) in lags[..n].iter().enumerate() {
        let pos = start + k * len;
        let lagpos = pos - lag as usize - 2;
        let (mut xx, sx) = sum_sqr_shift(&input[pos..pos + len + 5]);
        let (mut matrix, mut nrg, sm) = correlation_matrix(&input[lagpos..lagpos + len + 4], len);
        let shift = sx.max(sm);
        if sx > sm {
            for v in &mut matrix {
                *v >>= sx - sm;
            }
            nrg >>= sx - sm;
        } else {
            xx >>= sm - sx;
        }
        let denominator = xx.max(1 + smulwb(nrg, 1966)); // LTP_CORR_INV_MAX = .03 in Q16
        for (dst, &value) in out.xx_q17[k * 25..(k + 1) * 25].iter_mut().zip(&matrix) {
            *dst = ((i64::from(value) << 17) / i64::from(denominator)) as i32;
        }
        let cross = correlations::<5>(&input[pos..pos + len], &input[lagpos..lagpos + len + 4], shift);
        for (lag, value) in cross.into_iter().rev().enumerate() {
            out.xy_q17[k * 5 + lag] = ((i64::from(value) << 17) / i64::from(denominator)) as i32;
        }
    }
    Ok(out)
}
// corrVector_FIX and corrMatrix_FIX use the ordinary dot product only
// with zero shift. Otherwise each product must be shifted before summing.
fn correlations<const N: usize>(x: &[i16], y: &[i16], shift: u32) -> [i32; N] {
    let mut out = [0; N];
    if shift == 0 {
        crate::dsp::pitch_xcorr(x, y, &mut out).expect("validated LTP span");
    } else {
        for (sum, window) in out.iter_mut().zip(y.windows(x.len())) {
            for (&a, &b) in x.iter().zip(window) {
                *sum = sum.wrapping_add((i32::from(a) * i32::from(b)) >> shift);
            }
        }
    }
    out
}

fn correlation_matrix(x: &[i16], len: usize) -> ([i32; 25], i32, u32) {
    let (nrg, shift) = sum_sqr_shift(x);
    let mut m = [0; 25];
    let mut energy = nrg;
    let product = |i: usize, j: usize| (i32::from(x[i]) * i32::from(x[j])) >> shift;
    for i in 0..4 {
        energy = energy.wrapping_sub(product(i, i));
    }
    m[0] = energy;
    for j in 1..5 {
        energy = energy
            .wrapping_sub(product(4 + len - j, 4 + len - j))
            .wrapping_add(product(4 - j, 4 - j));
        m[j * 5 + j] = energy;
    }
    let cross = correlations::<4>(&x[4..], &x[..len + 3], shift);
    for lag in 1..5 {
        energy = cross[4 - lag];
        m[lag * 5] = energy;
        m[lag] = energy;
        for j in 1..5 - lag {
            energy = energy
                .wrapping_sub(product(4 + len - j, 4 - lag + len - j))
                .wrapping_add(product(4 - j, 4 - lag - j));
            m[(lag + j) * 5 + j] = energy;
            m[j * 5 + lag + j] = energy;
        }
    }
    (m, nrg, shift)
}
fn codebook(k: usize) -> (&'static [i8], &'static [u8], &'static [u8]) {
    match k {
        0 => (&LTP_GAIN_VQ_0, &LTP_GAIN_VQ_0_GAIN, &LTP_GAIN_BITS_Q5_0),
        1 => (&LTP_GAIN_VQ_1, &LTP_GAIN_VQ_1_GAIN, &LTP_GAIN_BITS_Q5_1),
        _ => (&LTP_GAIN_VQ_2, &LTP_GAIN_VQ_2_GAIN, &LTP_GAIN_BITS_Q5_2),
    }
}
fn vq(xx: &[i32], xy: &[i32], k: usize, len: usize, max_gain: i32) -> (i8, i32, i32, i32) {
    let (cb, gains, bits) = codebook(k);
    let mut best = (0, i32::MAX, i32::MAX, 0);
    for (index, b) in cb.as_chunks::<5>().0.iter().enumerate() {
        let gain = i32::from(gains[index]);
        let penalty = (gain.wrapping_sub(max_gain)).max(0).wrapping_shl(11);
        let mut energy = 32801i32; // SILK_FIX_CONST(1.001,15)
        for row in 0..5 {
            let mut sum = xy[row].wrapping_shl(7).wrapping_neg();
            for col in row + 1..5 {
                sum = sum.wrapping_add(xx[row * 5 + col].wrapping_mul(i32::from(b[col])));
            }
            sum = sum
                .wrapping_shl(1)
                .wrapping_add(xx[row * 5 + row].wrapping_mul(i32::from(b[row])));
            energy = energy.wrapping_add(smulwb(sum, i32::from(b[row])));
        }
        if energy >= 0 {
            let residual = energy.wrapping_add(penalty);
            // C lin2log also accepts zero (its CLZ convention returns -128).
            let log = if residual == 0 { -128 } else { lin2log(residual) };
            let rate = (len as i16 as i32)
                .wrapping_mul((log - (15 << 7)) as i16 as i32)
                .wrapping_add(i32::from(bits[index]) << 2);
            if rate <= best.2 {
                best = (index as i8, residual, rate, gain);
            }
        }
    }
    best
}
/// Entropy constrained LTP gain quantization, preserving cumulative gain state.
/// Correlations must be normalized SILK correlations produced by [`find`].
pub fn quantize(c: &Correlations, len: usize, n: usize, sum_log_gain_q7: i32) -> Result<Quantized, Error> {
    if !valid(len, n) {
        return Err(Error::Configuration);
    }
    // Bound the cumulative state before calculating the log-domain gain limit.
    if !(0..=32767).contains(&sum_log_gain_q7) {
        return Err(Error::Configuration);
    }
    let mut out = Quantized {
        coefficients_q14: [0; 20],
        indices: [0; 4],
        periodicity_index: 0,
        sum_log_gain_q7: 0,
        prediction_gain_db_q7: 0,
    };
    let mut best_rate = i32::MAX;
    let mut residual = 0i32;
    for k in 0..3 {
        let mut indices = [0i8; 4];
        let mut sum = sum_log_gain_q7;
        let mut rate = 0i32;
        residual = 0;
        for (j, index) in indices[..n].iter_mut().enumerate() {
            let max_gain = log2lin((5333 - sum) + 896) - 51;
            let (idx, energy, cost, gain) = vq(&c.xx_q17[j * 25..j * 25 + 25], &c.xy_q17[j * 5..j * 5 + 5], k, len, max_gain);
            *index = idx;
            // ADD_POS_SAT32 tests the sign of the wrapping sum, including negative rate values.
            residual = add_pos_sat(residual, energy);
            rate = add_pos_sat(rate, cost);
            sum = (sum + lin2log(51 + gain) - 896).max(0);
        }
        if rate <= best_rate {
            best_rate = rate;
            out.periodicity_index = k as i8;
            out.indices = indices;
            out.sum_log_gain_q7 = sum;
        }
    }
    let (cb, _, _) = codebook(out.periodicity_index as usize);
    for j in 0..n {
        for i in 0..5 {
            out.coefficients_q14[j * 5 + i] = i16::from(cb[out.indices[j] as usize * 5 + i]) << 7;
        }
    }
    // Upstream intentionally uses the final codebook's energy, not the winning one's.
    residual >>= if n == 2 { 1 } else { 2 };
    out.prediction_gain_db_q7 = -3 * (lin2log(residual) - (15 << 7));
    Ok(out)
}
fn add_pos_sat(a: i32, b: i32) -> i32 {
    let sum = a.wrapping_add(b);
    if sum < 0 { i32::MAX } else { sum }
}
/// Filter each subframe including its overlapping LPC prehistory, into caller output.
/// `start` points at the first prehistory sample (as in upstream `x`).
#[expect(clippy::too_many_arguments, reason = "Preserve the public LTP filter layout and history offsets")]
pub fn analysis_filter(
    out: &mut [i16],
    input: &[i16],
    start: usize,
    coeff: &[i16; 20],
    lags: &[i32; 4],
    inverse_gains_q16: &[i32; 4],
    len: usize,
    n: usize,
    pre: usize,
) -> Result<(), Error> {
    if !valid(len, n) || pre > 16 {
        return Err(Error::Configuration);
    }
    if out.len() < n * (len + pre)
        || start
            .checked_add(n * len + pre)
            .is_none_or(|end| end > input.len())
    {
        return Err(Error::Buffer);
    }
    if lags[..n]
        .iter()
        .enumerate()
        .any(|(k, &lag)| lag < 2 || lag as usize + 2 > start + k * len)
    {
        return Err(Error::History);
    }
    for k in 0..n {
        let pos = start + k * len;
        let lagpos = pos - lags[k] as usize;
        for i in 0..len + pre {
            let mut est = 0i32;
            for tap in 0..5 {
                est = est.wrapping_add(i32::from(input[lagpos + i + 2 - tap]) * i32::from(coeff[k * 5 + tap]));
            }
            let residual = sat16(i32::from(input[pos + i]) - rshift_round(est, 14));
            out[k * (len + pre) + i] = smulwb(inverse_gains_q16[k], i32::from(residual)) as i16;
        }
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scale {
    pub index: i8,
    pub scale_q14: i32,
}
/// Packet loss scaling. Inputs have the same valid domain as SILK encoder control.
pub fn scale_control(
    packet_loss_percent: i32,
    frames_per_packet: i32,
    lbrr: bool,
    snr_db_q7: i32,
    prediction_gain_db_q7: i32,
    conditional_coding: i32,
) -> Scale {
    let mut index = 0;
    if conditional_coding == 0 {
        let mut loss = packet_loss_percent * frames_per_packet;
        if lbrr {
            loss = 2 + (loss as i16 as i32) * (loss as i16 as i32) / 100;
        }
        let product = (prediction_gain_db_q7 as i16 as i32) * (loss as i16 as i32);
        index = i8::from(product > log2lin(896 + 2900 - snr_db_q7)) + i8::from(product > log2lin(896 + 3900 - snr_db_q7));
    }
    Scale {
        index,
        scale_q14: i32::from(LTPSCALES_TABLE_Q14[index as usize]),
    }
}
