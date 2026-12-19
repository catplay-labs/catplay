// SILK NLSF dequantization and stable LPC conversion.
use super::{math::*, models, tables::*};
use crate::range::StaticIcdf8;

#[derive(Clone, Copy)]
pub(crate) struct Codebook {
    pub order: usize,
    pub step_q16: i32,
    pub cb1_q8: &'static [u8],
    pub weights_q9: &'static [i16],
    pub cb1_icdf: &'static StaticIcdf8,
    pub pred_q8: &'static [u8],
    pub selection: &'static [u8],
    pub residual_icdf: &'static StaticIcdf8,
    pub min_delta_q15: &'static [i16],
}

pub(crate) const NB_MB: Codebook = Codebook {
    order: 10,
    step_q16: 11796,
    cb1_q8: &NLSF_CB1_NB_MB_Q8,
    weights_q9: &NLSF_CB1_WGHT_Q9,
    cb1_icdf: &models::NLSF_CB1_ICDF_NB_MB,
    pred_q8: &NLSF_PRED_NB_MB_Q8,
    selection: &NLSF_CB2_SELECT_NB_MB,
    residual_icdf: &models::NLSF_CB2_ICDF_NB_MB,
    min_delta_q15: &NLSF_DELTA_MIN_NB_MB_Q15,
};
pub(crate) const WB: Codebook = Codebook {
    order: 16,
    step_q16: 9830,
    cb1_q8: &NLSF_CB1_WB_Q8,
    weights_q9: &NLSF_CB1_WB_WGHT_Q9,
    cb1_icdf: &models::NLSF_CB1_ICDF_WB,
    pred_q8: &NLSF_PRED_WB_Q8,
    selection: &NLSF_CB2_SELECT_WB,
    residual_icdf: &models::NLSF_CB2_ICDF_WB,
    min_delta_q15: &NLSF_DELTA_MIN_WB_Q15,
};

pub(crate) fn unpack(cb: Codebook, index: usize, entropy: &mut [usize; 16], pred: &mut [u8; 16]) {
    for i in (0..cb.order).step_by(2) {
        let entry = cb.selection[index * cb.order / 2 + i / 2] as usize;
        entropy[i] = ((entry >> 1) & 7) * 9;
        pred[i] = cb.pred_q8[i + (entry & 1) * (cb.order - 1)];
        entropy[i + 1] = ((entry >> 5) & 7) * 9;
        pred[i + 1] = cb.pred_q8[i + ((entry >> 4) & 1) * (cb.order - 1) + 1];
    }
}

pub(crate) fn decode(indices: &[i8; 17], cb: Codebook, out: &mut [i16; 16]) {
    let mut entropy = [0; 16];
    let mut pred = [0; 16];
    unpack(cb, indices[0] as usize, &mut entropy, &mut pred);
    let mut residual = [0_i16; 16];
    let mut last = 0_i32;
    for i in (0..cb.order).rev() {
        let predicted = (i32::from(last as i16) * i32::from(pred[i])) >> 8;
        let mut current = i32::from(indices[i + 1]) << 10;
        if current > 0 {
            current -= 102;
        } else if current < 0 {
            current += 102;
        }
        last = predicted + smulwb(current, cb.step_q16);
        residual[i] = last as i16;
    }
    let start = indices[0] as usize * cb.order;
    for i in 0..cb.order {
        let value = ((i32::from(residual[i]) << 14) / i32::from(cb.weights_q9[start + i])) + (i32::from(cb.cb1_q8[start + i]) << 7);
        out[i] = value.clamp(0, 32767) as i16;
    }
    stabilize(&mut out[..cb.order], cb.min_delta_q15);
}

pub fn stabilize(nlsf: &mut [i16], min_delta: &[i16]) {
    let len = nlsf.len();
    assert!(len >= 2 && min_delta.len() == len + 1 && min_delta[len] >= 1);
    for _ in 0..20 {
        let mut smallest = i32::from(nlsf[0]) - i32::from(min_delta[0]);
        let mut index = 0;
        for i in 1..len {
            let distance = i32::from(nlsf[i]) - i32::from(nlsf[i - 1]) - i32::from(min_delta[i]);
            if distance < smallest {
                smallest = distance;
                index = i;
            }
        }
        let last = 32768 - i32::from(nlsf[len - 1]) - i32::from(min_delta[len]);
        if last < smallest {
            smallest = last;
            index = len;
        }
        if smallest >= 0 {
            return;
        }
        if index == 0 {
            nlsf[0] = min_delta[0];
        } else if index == len {
            nlsf[len - 1] = (32768 - i32::from(min_delta[len])) as i16;
        } else {
            let mut min_center = 0;
            for &d in &min_delta[..index] {
                min_center += i32::from(d);
            }
            min_center += i32::from(min_delta[index]) >> 1;
            let mut max_center = 32768;
            for &d in &min_delta[index + 1..] {
                max_center -= i32::from(d);
            }
            max_center -= i32::from(min_delta[index]) >> 1;
            let center = rshift_round(i32::from(nlsf[index - 1]) + i32::from(nlsf[index]), 1).clamp(min_center, max_center);
            nlsf[index - 1] = (center - (i32::from(min_delta[index]) >> 1)) as i16;
            nlsf[index] = (i32::from(nlsf[index - 1]) + i32::from(min_delta[index])) as i16;
        }
    }
    for i in 1..len {
        let value = nlsf[i];
        let mut k = i;
        while k > 0 && value < nlsf[k - 1] {
            nlsf[k] = nlsf[k - 1];
            k -= 1;
        }
        nlsf[k] = value;
    }
    nlsf[0] = nlsf[0].max(min_delta[0]);
    for i in 1..len {
        nlsf[i] = nlsf[i].max(nlsf[i - 1].saturating_add(min_delta[i]));
    }
    nlsf[len - 1] = nlsf[len - 1].min((32768 - i32::from(min_delta[len])) as i16);
    for i in (0..len - 1).rev() {
        nlsf[i] = nlsf[i].min(nlsf[i + 1] - min_delta[i + 1]);
    }
}

fn find_poly(out: &mut [i32; 9], cos: &[i32], half_order: usize) {
    out[0] = 65536;
    out[1] = -cos[0];
    for k in 1..half_order {
        let tmp = cos[2 * k];
        out[k + 1] = out[k - 1]
            .wrapping_shl(1)
            .wrapping_sub(rshift_round64(i64::from(tmp) * i64::from(out[k]), 16) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n]
                .wrapping_add(out[n - 2])
                .wrapping_sub(rshift_round64(i64::from(tmp) * i64::from(out[n - 1]), 16) as i32);
        }
        out[1] = out[1].wrapping_sub(tmp);
    }
}

/// Convert 10 or 16 sorted Q15 line spectral frequencies to stable Q12 LPC.
pub fn to_lpc(nlsf_q15: &[i16], out_q12: &mut [i16]) {
    const ORDER16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDER10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let len = nlsf_q15.len();
    assert!((len == 10 || len == 16) && out_q12.len() == len);
    let ordering: &[usize] = if len == 16 { &ORDER16 } else { &ORDER10 };
    let mut cos = [0_i32; 16];
    for k in 0..len {
        assert!(nlsf_q15[k] >= 0);
        let value = i32::from(nlsf_q15[k]);
        let integer = (value >> 8) as usize;
        let fraction = value & 255;
        let base = i32::from(LSFCOSTAB_FIX_Q12[integer]);
        let delta = i32::from(LSFCOSTAB_FIX_Q12[integer + 1]) - base;
        cos[ordering[k]] = rshift_round((base << 8) + delta * fraction, 4);
    }
    let half = len / 2;
    let mut p = [0; 9];
    let mut q = [0; 9];
    find_poly(&mut p, &cos, half);
    find_poly(&mut q, &cos[1..], half);
    let mut a = [0_i32; 16];
    for k in 0..half {
        let pt = p[k + 1].wrapping_add(p[k]);
        let qt = q[k + 1].wrapping_sub(q[k]);
        a[k] = qt.wrapping_neg().wrapping_sub(pt);
        a[len - k - 1] = qt.wrapping_sub(pt);
    }
    lpc_fit(out_q12, &mut a[..len], 12, 17);
    for i in 0..16 {
        if lpc_inverse_pred_gain(out_q12) != 0 {
            break;
        }
        bwexpander32(&mut a[..len], 65536 - (2 << i));
        for k in 0..len {
            out_q12[k] = rshift_round(a[k], 5) as i16;
        }
    }
}
