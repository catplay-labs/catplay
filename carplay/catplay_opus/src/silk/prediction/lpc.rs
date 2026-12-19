// SILK fixed LPC analysis.
use super::*;
use crate::silk::tables::LSFCOSTAB_FIX_Q12;

fn init(a: &[i32], p: &mut [[i32; 9]; 2]) {
    let h = a.len() / 2;
    for row in p.iter_mut() {
        row[h] = 65536;
    }
    for k in 0..h {
        p[0][k] = a[h - k - 1].wrapping_neg().wrapping_sub(a[h + k]);
        p[1][k] = a[h - k - 1].wrapping_neg().wrapping_add(a[h + k]);
    }
    for k in (1..=h).rev() {
        p[0][k - 1] = p[0][k - 1].wrapping_sub(p[0][k]);
        p[1][k - 1] = p[1][k - 1].wrapping_add(p[1][k]);
    }
    for row in p {
        for k in 2..=h {
            for n in (k + 1..=h).rev() {
                row[n - 2] = row[n - 2].wrapping_sub(row[n]);
            }
            row[k - 2] = row[k - 2].wrapping_sub(row[k].wrapping_shl(1));
        }
    }
}
fn eval(p: &[i32; 9], x: i32, h: usize) -> i32 {
    let mut y = p[h];
    for n in (0..h).rev() {
        y = p[n].wrapping_add(smulww(y, x << 4));
    }
    y
}
/// LPC Q16 to NLSF Q15, with the reference's progressive bandwidth expansion.
pub fn a2nlsf(a: &mut [i32], out: &mut [i16]) {
    let d = a.len();
    assert!((d == 10 || d == 16) && out.len() == d);
    let h = d / 2;
    let mut polys = [[0; 9]; 2];
    init(a, &mut polys);
    let mut which = 0;
    let mut xlo = i32::from(LSFCOSTAB_FIX_Q12[0]);
    let mut ylo = eval(&polys[which], xlo, h);
    let mut root = 0;
    if ylo < 0 {
        out[0] = 0;
        which = 1;
        ylo = eval(&polys[which], xlo, h);
        root = 1;
    }
    let mut k = 1;
    let mut iterations = 0;
    let mut threshold = 0;
    loop {
        let mut xhi = i32::from(LSFCOSTAB_FIX_Q12[k]);
        let mut yhi = eval(&polys[which], xhi, h);
        if (ylo <= 0 && yhi >= threshold) || (ylo >= 0 && yhi <= -threshold) {
            threshold = if yhi == 0 { 1 } else { 0 };
            let mut fraction = -256;
            for m in 0..3 {
                let mid = rshift_round(xlo + xhi, 1);
                let ym = eval(&polys[which], mid, h);
                if (ylo <= 0 && ym >= 0) || (ylo >= 0 && ym <= 0) {
                    xhi = mid;
                    yhi = ym;
                } else {
                    xlo = mid;
                    ylo = ym;
                    fraction += 128 >> m;
                }
            }
            if ylo.wrapping_abs() < 65536 {
                let den = ylo.wrapping_sub(yhi);
                let nom = ylo.wrapping_shl(5).wrapping_add(den >> 1);
                if den != 0 {
                    fraction += nom / den;
                }
            } else {
                fraction += ylo / (ylo.wrapping_sub(yhi) >> 5);
            }
            out[root] = (((k as i32) << 8) + fraction).min(32767) as i16;
            root += 1;
            if root >= d {
                return;
            }
            which = root & 1;
            xlo = i32::from(LSFCOSTAB_FIX_Q12[k - 1]);
            ylo = (1 - (root as i32 & 2)) << 12;
        } else {
            k += 1;
            xlo = xhi;
            ylo = yhi;
            threshold = 0;
            if k > 128 {
                iterations += 1;
                if iterations > 16 {
                    out[0] = (32768 / (d + 1)) as i16;
                    for j in 1..d {
                        out[j] = out[j - 1] + out[0];
                    }
                    return;
                }
                bwexpander32(a, 65536 - (1 << iterations));
                init(a, &mut polys);
                which = 0;
                xlo = i32::from(LSFCOSTAB_FIX_Q12[0]);
                ylo = eval(&polys[0], xlo, h);
                root = 0;
                if ylo < 0 {
                    out[0] = 0;
                    which = 1;
                    ylo = eval(&polys[1], xlo, h);
                    root = 1;
                }
                k = 1;
            }
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BurgEnergy {
    pub value: i32,
    pub q: i32,
}
// Called only for equal-length Burg subframes (at most384 samples). Each
// i16 product has magnitude <=2^30, so the exact sum fits in i64. Explicit
// wrapping avoids redundant per-product overflow checks without losing bits.
fn burg_inner_prod64(x: &[i16], y: &[i16]) -> i64 {
    x.iter()
        .zip(y)
        .fold(0i64, |sum, (&a, &b)| sum.wrapping_add(i64::from(i32::from(a) * i32::from(b))))
}
/// Modified Burg on stacked subframes, each including `order` preceding samples.
pub fn burg(
    x: &[i16],
    order: PredictionOrder,
    length: usize,
    subframes: usize,
    min_inverse_gain_q30: i32,
    a: &mut [i32; 16],
) -> BurgEnergy {
    let d = order.len();
    assert!(min_inverse_gain_q30 > 0 && min_inverse_gain_q30 <= 1 << 30);
    assert!((subframes == 2 || subframes == 4) && length > d && length * subframes <= 384 && x.len() == length * subframes);
    let c0wide = burg_inner_prod64(x, x).wrapping_add(1);
    let shifts = (36 - c0wide.leading_zeros() as i32).clamp(-16, 7);
    let scale = |v: i64| -> i32 {
        if shifts > 0 {
            (v >> shifts) as i32
        } else {
            (v as i32).wrapping_shl((-shifts) as u32)
        }
    };
    let mut c0 = scale(c0wide);
    let condition = smmul(42950, c0);
    let mut first = [0i32; 16];
    let mut last = [0i32; 16];
    let mut af = [0i32; 16];
    let mut caf = [0i32; 17];
    let mut cab = [0i32; 17];
    // The capped right shift can leave C0 near the signed endpoint.
    // Conditioning must retain the reference C two's-complement sum.
    caf[0] = c0.wrapping_add(condition).wrapping_add(1);
    cab[0] = caf[0];
    if shifts > 0 {
        for p in x.chunks_exact(length) {
            for (lag, correlation) in first[..d].iter_mut().enumerate() {
                let n = lag + 1;
                let value = burg_inner_prod64(&p[..length - n], &p[n..]);
                *correlation = correlation.wrapping_add((value >> shifts) as i32);
            }
        }
    } else {
        let mut correlations = [0i32; 16];
        for p in x.chunks_exact(length) {
            // Exactly the reference's shared length-D cross-correlations,
            // followed by the D-n scalar tail for each lag n.
            crate::dsp::pitch_xcorr(&p[..length - d], &p[1..], &mut correlations[..d]).unwrap();
            for (lag, correlation) in first[..d].iter_mut().enumerate() {
                let n = lag + 1;
                let mut tail = 0i32;
                for (&a, &b) in p[n + length - d..].iter().zip(&p[length - d..length - n]) {
                    tail = tail.wrapping_add(i32::from(a) * i32::from(b));
                }
                let value = correlations[lag].wrapping_add(tail);
                *correlation = correlation.wrapping_add(value.wrapping_shl((-shifts) as u32));
            }
        }
    }
    last.copy_from_slice(&first);
    let mut gain = 1 << 30;
    let mut reached = false;
    for n in 0..d {
        for s in 0..subframes {
            let p = &x[s * length..(s + 1) * length];
            if shifts > -2 {
                let x1 = i32::from(p[n])
                    .wrapping_shl((16 - shifts) as u32)
                    .wrapping_neg();
                let x2 = i32::from(p[length - n - 1])
                    .wrapping_shl((16 - shifts) as u32)
                    .wrapping_neg();
                let mut t1 = i32::from(p[n]) << 9;
                let mut t2 = i32::from(p[length - n - 1]) << 9;
                for k in 0..n {
                    first[k] = smlawb(first[k], x1, i32::from(p[n - k - 1]));
                    last[k] = smlawb(last[k], x2, i32::from(p[length - n + k]));
                    t1 = smlawb(t1, af[k], i32::from(p[n - k - 1]));
                    t2 = smlawb(t2, af[k], i32::from(p[length - n + k]));
                }
                t1 = t1.wrapping_neg().wrapping_shl((7 - shifts) as u32);
                t2 = t2.wrapping_neg().wrapping_shl((7 - shifts) as u32);
                for k in 0..=n {
                    caf[k] = smlawb(caf[k], t1, i32::from(p[n - k]));
                    cab[k] = smlawb(cab[k], t2, i32::from(p[length - n + k - 1]));
                }
            } else {
                let x1 = i32::from(p[n])
                    .wrapping_shl((-shifts) as u32)
                    .wrapping_neg();
                let x2 = i32::from(p[length - n - 1])
                    .wrapping_shl((-shifts) as u32)
                    .wrapping_neg();
                let mut t1 = i32::from(p[n]) << 17;
                let mut t2 = i32::from(p[length - n - 1]) << 17;
                for k in 0..n {
                    first[k] = first[k].wrapping_add(x1.wrapping_mul(i32::from(p[n - k - 1])));
                    last[k] = last[k].wrapping_add(x2.wrapping_mul(i32::from(p[length - n + k])));
                    let at = rshift_round(af[k], 8);
                    t1 = t1.wrapping_add(i32::from(p[n - k - 1]).wrapping_mul(at));
                    t2 = t2.wrapping_add(i32::from(p[length - n + k]).wrapping_mul(at));
                }
                t1 = t1.wrapping_neg();
                t2 = t2.wrapping_neg();
                for k in 0..=n {
                    caf[k] = caf[k].wrapping_add(smulww(t1, i32::from(p[n - k]).wrapping_shl((-shifts - 1) as u32)));
                    cab[k] = cab[k].wrapping_add(smulww(t2, i32::from(p[length - n + k - 1]).wrapping_shl((-shifts - 1) as u32)));
                }
            }
        }
        let mut t1 = first[n];
        let mut t2 = last[n];
        let mut numerator = 0i32;
        let mut energy = cab[0].wrapping_add(caf[0]);
        for k in 0..n {
            let lz = (af[k].unsigned_abs().leading_zeros() as i32 - 1).min(7);
            let at = af[k].wrapping_shl(lz as u32);
            let shift = (7 - lz) as u32;
            t1 = t1.wrapping_add(smmul(last[n - k - 1], at).wrapping_shl(shift));
            t2 = t2.wrapping_add(smmul(first[n - k - 1], at).wrapping_shl(shift));
            numerator = numerator.wrapping_add(smmul(cab[n - k], at).wrapping_shl(shift));
            energy = energy.wrapping_add(smmul(cab[k + 1].wrapping_add(caf[k + 1]), at).wrapping_shl(shift));
        }
        caf[n + 1] = t1;
        cab[n + 1] = t2;
        numerator = numerator.wrapping_add(t2).wrapping_neg().wrapping_shl(1);
        let mut rc = if numerator.wrapping_abs() < energy {
            div32_var_q(numerator, energy, 31)
        } else if numerator > 0 {
            i32::MAX
        } else {
            i32::MIN
        };
        t1 = (1i32 << 30) - smmul(rc, rc);
        t1 = smmul(gain, t1).wrapping_shl(2);
        if t1 <= min_inverse_gain_q30 {
            t2 = (1 << 30) - div32_var_q(min_inverse_gain_q30, gain, 30);
            rc = sqrt_approx(t2);
            if rc > 0 {
                rc = ((rc + t2 / rc) >> 1).wrapping_shl(16);
                if numerator < 0 {
                    rc = rc.wrapping_neg();
                }
            }
            gain = min_inverse_gain_q30;
            reached = true;
        } else {
            gain = t1;
        }
        for k in 0..n.div_ceil(2) {
            t1 = af[k];
            t2 = af[n - k - 1];
            af[k] = t1.wrapping_add(smmul(t2, rc).wrapping_shl(1));
            af[n - k - 1] = t2.wrapping_add(smmul(t1, rc).wrapping_shl(1));
        }
        af[n] = rc >> 6;
        if reached {
            af[n + 1..d].fill(0);
            break;
        }
        for k in 0..=n + 1 {
            t1 = caf[k];
            t2 = cab[n + 1 - k];
            caf[k] = t1.wrapping_add(smmul(t2, rc).wrapping_shl(1));
            cab[n + 1 - k] = t2.wrapping_add(smmul(t1, rc).wrapping_shl(1));
        }
    }
    if reached {
        for k in 0..d {
            a[k] = rshift_round(af[k], 9).wrapping_neg();
        }
        for s in 0..subframes {
            let mut e = 0i64;
            for &v in &x[s * length..s * length + d] {
                e += i64::from(v) * i64::from(v);
            }
            c0 = c0.wrapping_sub(scale(e));
        }
        BurgEnergy {
            value: smmul(gain, c0).wrapping_shl(2),
            q: -shifts,
        }
    } else {
        let mut energy = caf[0];
        let mut t = 65536i32;
        for k in 0..d {
            let at = rshift_round(af[k], 9);
            energy = energy.wrapping_add(smulww(caf[k + 1], at));
            t = t.wrapping_add(smulww(at, at));
            a[k] = at.wrapping_neg();
        }
        BurgEnergy {
            value: energy.wrapping_add(smulww(condition, t.wrapping_neg())),
            q: -shifts,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct FindLpcConfig {
    pub order: PredictionOrder,
    pub subframe_length: usize,
    pub subframes: usize,
    pub min_inverse_gain_q30: i32,
    pub interpolate: bool,
    pub first_frame_after_reset: bool,
}
/// Full-frame/last-half Burg and exact first-half NLSF interpolation search.
pub fn find_lpc(x: &[i16], previous: &[i16; 16], config: FindLpcConfig, out: &mut [i16; 16], scratch: &mut PredictionScratch) -> u8 {
    let c = config;
    let d = c.order.len();
    let length = c.subframe_length + d;
    let mut a = [0; 16];
    let mut energy = burg(x, c.order, length, c.subframes, c.min_inverse_gain_q30, &mut a);
    let mut index = 4;
    if c.interpolate && !c.first_frame_after_reset && c.subframes == 4 {
        let mut at = [0; 16];
        let second = burg(&x[2 * length..], c.order, length, 2, c.min_inverse_gain_q30, &mut at);
        let shift = second.q - energy.q;
        if shift >= 0 {
            if shift < 32 {
                energy.value -= second.value >> shift;
            }
        } else {
            energy.value = (energy.value >> -shift) - second.value;
            energy.q = second.q;
        }
        a2nlsf(&mut at[..d], &mut out[..d]);
        for k in (0..4).rev() {
            let mut n = [0; 16];
            interpolate(previous, out, k, &mut n, d);
            let mut coeff = [0; 16];
            nlsf::to_lpc(&n[..d], &mut coeff[..d]);
            let residual = &mut scratch.residual[..2 * length];
            lpc_analysis_filter(residual, &x[..2 * length], &coeff[..d]);
            let (mut e0, q0) = sum_sqr_shift(&residual[d..length]);
            let (mut e1, q1) = sum_sqr_shift(&residual[d + length..2 * length]);

            let q = if q0 >= q1 {
                e1 >>= q0 - q1;
                -(q0 as i32)
            } else {
                e0 >>= q1 - q0;
                -(q1 as i32)
            };
            let e = e0 + e1;
            let shift = q - energy.q;
            let lower = if shift >= 0 {
                (e >> shift) < energy.value
            } else {
                -shift < 32 && e < (energy.value >> -shift)
            };
            if lower {
                energy = BurgEnergy { value: e, q };
                index = k;
            }
        }
    }
    if index == 4 {
        a2nlsf(&mut a[..d], &mut out[..d]);
    }
    index
}
