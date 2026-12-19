// SILK fixed-point arithmetic.
// This module uses explicit wrapping where the reference relies on two's-complement C.

pub(crate) use crate::fixed::smulwb;

/// Wrapping addition of the exact signed Q16 product.
#[inline]
pub(crate) fn smlawb(acc: i32, a: i32, b: i32) -> i32 {
    #[cfg(all(target_arch = "arm", target_feature = "v5te"))]
    {
        let result;
        // SAFETY: same target contract as smulwb. SMLAWB may set the Q flag.
        unsafe {
            core::arch::asm!("smlawb {result}, {a}, {b}, {acc}",
                result = out(reg) result, a = in(reg) a, b = in(reg) b,
                acc = in(reg) acc, options(pure, nomem, nostack));
        }
        result
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
    acc.wrapping_add(smulwb(a, b))
}
#[inline]
pub(crate) fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}
#[inline]
pub(crate) fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}
#[inline]
pub(crate) fn rshift_round(a: i32, shift: u32) -> i32 {
    if shift == 0 {
        a
    } else if shift == 1 {
        (a >> 1).wrapping_add(a & 1)
    } else {
        (a >> (shift - 1)).wrapping_add(1) >> 1
    }
}
#[inline]
pub(crate) fn rshift_round64(a: i64, shift: u32) -> i64 {
    if shift == 0 {
        a
    } else if shift == 1 {
        (a >> 1).wrapping_add(a & 1)
    } else {
        (a >> (shift - 1)).wrapping_add(1) >> 1
    }
}
#[inline]
pub(crate) fn lshift_sat(a: i32, shift: u32) -> i32 {
    if shift >= 31 {
        if a > 0 {
            i32::MAX
        } else if a < 0 {
            i32::MIN
        } else {
            0
        }
    } else {
        a.clamp(i32::MIN >> shift, i32::MAX >> shift) << shift
    }
}
#[inline]
pub(crate) fn sat16(a: i32) -> i16 {
    a.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}
#[inline]
pub(crate) fn random(seed: i32) -> i32 {
    seed.wrapping_mul(196314165).wrapping_add(907633515)
}

/// The reference's leading-zero normalization followed by one reciprocal refinement.
pub fn div32_var_q(a: i32, b: i32, q: u32) -> i32 {
    assert!(b != 0 && b != i32::MIN && a != i32::MIN);
    if a == 0 {
        return 0;
    }
    let ah = a.unsigned_abs().leading_zeros() as i32 - 1;
    let bh = b.unsigned_abs().leading_zeros() as i32 - 1;
    let mut an = a.wrapping_shl(ah as u32);
    let bn = b.wrapping_shl(bh as u32);
    let bi = (i32::MAX >> 2) / (bn >> 16);
    let mut result = smulwb(an, bi);
    an = an.wrapping_sub(smmul(bn, result).wrapping_shl(3));
    result = result.wrapping_add(smulwb(an, bi));
    let shift = 29 + ah - bh - q as i32;
    if shift < 0 {
        lshift_sat(result, (-shift) as u32)
    } else if shift < 32 {
        result >> shift
    } else {
        0
    }
}

pub fn inverse32_var_q(b: i32, q: u32) -> i32 {
    assert!(b != 0 && b != i32::MIN);
    let head = b.unsigned_abs().leading_zeros() as i32 - 1;
    let bn = b.wrapping_shl(head as u32);
    let bi = (i32::MAX >> 2) / (bn >> 16);
    let mut result = bi.wrapping_shl(16);
    let err = (1_i32 << 29).wrapping_sub(smulwb(bn, bi)).wrapping_shl(3);
    result = result.wrapping_add(smulww(err, bi));
    let shift = 61 - head - q as i32;
    if shift <= 0 {
        lshift_sat(result, (-shift) as u32)
    } else if shift < 32 {
        result >> shift
    } else {
        0
    }
}

pub fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let lz = (x as u32).leading_zeros();
    let frac = (x as u32).rotate_right(24_u32.wrapping_sub(lz)) & 127;
    let y = if lz & 1 != 0 { 32768 } else { 46214 } >> (lz >> 1);
    y + smulwb(y, 213 * frac as i32)
}

pub fn log2lin(log_q7: i32) -> i32 {
    if log_q7 < 0 {
        return 0;
    }
    if log_q7 >= 3967 {
        return i32::MAX;
    }
    let out = 1_i32 << (log_q7 >> 7);
    let frac = log_q7 & 127;
    let correction = frac + smulwb(frac * (128 - frac), -174);
    if log_q7 < 2048 {
        out + ((out * correction) >> 7)
    } else {
        out.wrapping_add((out >> 7).wrapping_mul(correction))
    }
}

pub fn lin2log(x: i32) -> i32 {
    assert!(x > 0);
    let lz = (x as u32).leading_zeros();
    let frac = ((x as u32).rotate_right(24_u32.wrapping_sub(lz)) & 127) as i32;
    frac + smulwb(frac * (128 - frac), 179) + ((31 - lz) << 7) as i32
}

pub fn bwexpander(a: &mut [i16], mut chirp_q16: i32) {
    let delta = chirp_q16 - 65536;
    for value in a {
        *value = rshift_round(chirp_q16.wrapping_mul(i32::from(*value)), 16) as i16;
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(delta), 16));
    }
}
pub fn bwexpander32(a: &mut [i32], mut chirp_q16: i32) {
    let delta = chirp_q16 - 65536;
    for value in a {
        *value = smulww(chirp_q16, *value);
        chirp_q16 = chirp_q16.wrapping_add(rshift_round(chirp_q16.wrapping_mul(delta), 16));
    }
}

pub fn lpc_fit(out: &mut [i16], a: &mut [i32], qout: u32, qin: u32) {
    assert!(out.len() == a.len() && qin > qout && qin - qout < 32);
    let mut fit = false;
    for _ in 0..10 {
        let mut maximum = 0;
        let mut index = 0;
        for (k, &value) in a.iter().enumerate() {
            let magnitude = value.wrapping_abs();
            if magnitude > maximum {
                maximum = magnitude;
                index = k;
            }
        }
        maximum = rshift_round(maximum, qin - qout);
        if maximum <= 32767 {
            fit = true;
            break;
        }
        maximum = maximum.min(163838);
        let chirp = 65470 - (((maximum - 32767) << 14) / ((maximum * (index as i32 + 1)) >> 2));
        bwexpander32(a, chirp);
    }
    for (value, input) in out.iter_mut().zip(a) {
        let rounded = rshift_round(*input, qin - qout);
        if fit {
            *value = rounded as i16;
        } else {
            *value = sat16(rounded);
            *input = i32::from(*value) << (qin - qout);
        }
    }
}

pub fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    assert!(a_q12.len() <= 16 && !a_q12.is_empty());
    let mut a = [0_i32; 16];
    let mut dc = 0;
    for (k, &value) in a_q12.iter().enumerate() {
        a[k] = i32::from(value) << 12;
        dc += i32::from(value);
    }
    if dc >= 4096 {
        return 0;
    }
    let mut inv_gain = 1_i32 << 30;
    for k in (0..a_q12.len()).rev() {
        if a[k] > 16773022 || a[k] < -16773022 {
            return 0;
        }
        let rc = a[k].wrapping_shl(7).wrapping_neg();
        let mult1 = (1_i32 << 30) - smmul(rc, rc);
        inv_gain = smmul(inv_gain, mult1) << 2;
        if inv_gain < 107374 {
            return 0;
        }
        if k == 0 {
            break;
        }
        let mult_q = 32 - mult1.unsigned_abs().leading_zeros();
        let mult2 = inverse32_var_q(mult1, mult_q + 30);
        for n in 0..((k + 1) >> 1) {
            let tmp1 = a[n];
            let tmp2 = a[k - n - 1];
            let v1 = tmp1.saturating_sub(rshift_round64(i64::from(tmp2) * i64::from(rc), 31) as i32);
            let v2 = tmp2.saturating_sub(rshift_round64(i64::from(tmp1) * i64::from(rc), 31) as i32);
            let next1 = rshift_round64(i64::from(v1) * i64::from(mult2), mult_q);
            let next2 = rshift_round64(i64::from(v2) * i64::from(mult2), mult_q);
            if next1 < i32::MIN as i64 || next1 > i32::MAX as i64 || next2 < i32::MIN as i64 || next2 > i32::MAX as i64 {
                return 0;
            }
            a[n] = next1 as i32;
            a[k - n - 1] = next2 as i32;
        }
    }
    inv_gain
}

pub fn lpc_analysis_filter(out: &mut [i16], input: &[i16], coeff: &[i16]) {
    assert!(out.len() <= input.len() && coeff.len() <= out.len());
    let order = coeff.len();
    out[..order].fill(0);
    let output = &mut out[order..];
    // SILK uses even orders 6..=16. Pass fixed lengths through the
    // slice boundary so LLVM can unroll the dot product on all targets.
    match order {
        6 => filter_lpc(output, input, &coeff[..6]),
        8 => filter_lpc(output, input, &coeff[..8]),
        10 => filter_lpc(output, input, &coeff[..10]),
        12 => filter_lpc(output, input, &coeff[..12]),
        14 => filter_lpc(output, input, &coeff[..14]),
        16 => filter_lpc(output, input, &coeff[..16]),
        _ => filter_lpc(output, input, coeff),
    }
}

#[inline(always)]
fn filter_lpc(output: &mut [i16], input: &[i16], coeff: &[i16]) {
    let order = coeff.len();
    for (sample, window) in output.iter_mut().zip(input.windows(order + 1)) {
        let mut prediction = 0_i32;
        for (&x, &a) in window[..order].iter().rev().zip(coeff) {
            prediction = prediction.wrapping_add(i32::from(x) * i32::from(a));
        }
        let residual = (i32::from(window[order]) << 12).wrapping_sub(prediction);
        *sample = sat16(rshift_round(residual, 12));
    }
}

#[test]
fn lpc_analysis_matches_wrapping_dot_product() {
    let x = core::array::from_fn::<_, 96, _>(|i| [i16::MIN, i16::MAX, 1, -32760, 0, 17081, -3][i % 7]);
    for order in 0..=24 {
        let coeff = &x[1..=order];
        for len in [order, order + 1, 80] {
            let mut out = [123_i16; 96];
            lpc_analysis_filter(&mut out[..len], &x, coeff);
            assert!(out[..order].iter().all(|&v| v == 0));
            for i in order..len {
                let mut residual = i64::from(x[i]) << 12;
                for j in 0..order {
                    residual -= i64::from(x[i - j - 1]) * i64::from(coeff[j]);
                }
                let rounded = (i64::from(residual as i32) + 2048) >> 12;
                assert_eq!(out[i], rounded.clamp(-32768, 32767) as i16);
            }
            assert!(out[len..].iter().all(|&v| v == 123));
        }
    }
}

/// Sum squares with the reference's pairwise rounding and two bits of headroom.
pub fn sum_sqr_shift(input: &[i16]) -> (i32, u32) {
    assert!(!input.is_empty() && input.len() <= i32::MAX as usize);
    let mut shift = 31 - (input.len() as u32).leading_zeros();
    let mut energy = input.len() as u32;
    for pair in input.chunks(2) {
        let mut value = (i32::from(pair[0]) * i32::from(pair[0])) as u32;
        if pair.len() == 2 {
            value = value.wrapping_add((i32::from(pair[1]) * i32::from(pair[1])) as u32);
        }
        energy = energy.wrapping_add(value >> shift);
    }
    shift = (shift + 3).saturating_sub(energy.leading_zeros());
    energy = 0;
    for pair in input.chunks(2) {
        let mut value = (i32::from(pair[0]) * i32::from(pair[0])) as u32;
        if pair.len() == 2 {
            value = value.wrapping_add((i32::from(pair[1]) * i32::from(pair[1])) as u32);
        }
        energy = energy.wrapping_add(value >> shift);
    }
    (energy as i32, shift)
}
