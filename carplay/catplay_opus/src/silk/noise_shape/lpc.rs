//! Fixed-point SILK LPC helpers.
use super::super::math::{bwexpander32, div32_var_q, inverse32_var_q, rshift_round, smmul, smulwb, smulww};

pub(super) struct Workspace {
    state: [i32; 25],
    accumulated: [i64; 25],
    schur: [[i32; 2]; 25],
}
impl Workspace {
    pub(super) const fn new() -> Self {
        Self {
            state: [0; 25],
            accumulated: [0; 25],
            schur: [[0; 2]; 25],
        }
    }
}

pub(super) fn warped_autocorrelation(input: &[i16], corr: &mut [i32], warp: i32, workspace: &mut Workspace) -> i32 {
    let order = corr.len() - 1;
    let state = &mut workspace.state;
    let accum = &mut workspace.accumulated;
    state.fill(0);
    accum.fill(0);
    for &x in input {
        let mut tmp1 = i32::from(x) << 13;
        for i in (0..order).step_by(2) {
            let tmp2 = state[i].wrapping_add(smulwb(state[i + 1].wrapping_sub(tmp1), warp));
            state[i] = tmp1;
            accum[i] += (i64::from(tmp1) * i64::from(state[0])) >> 16;
            tmp1 = state[i + 1].wrapping_add(smulwb(state[i + 2].wrapping_sub(tmp2), warp));
            state[i + 1] = tmp2;
            accum[i + 1] += (i64::from(tmp2) * i64::from(state[0])) >> 16;
        }
        state[order] = tmp1;
        accum[order] += (i64::from(tmp1) * i64::from(state[0])) >> 16;
    }
    let shift = (accum[0].leading_zeros() as i32 - 35).clamp(-22, 20);
    for (out, &v) in corr.iter_mut().zip(accum.iter()) {
        *out = if shift >= 0 { (v << shift) as i32 } else { (v >> -shift) as i32 };
    }
    -(10 + shift)
}
pub(super) fn schur64(corr: &[i32], rc: &mut [i32], workspace: &mut Workspace) -> i32 {
    let order = rc.len();
    rc.fill(0);
    if corr[0] <= 0 {
        return 0;
    }
    let c = &mut workspace.schur;
    for i in 0..=order {
        c[i] = [corr[i]; 2];
    }
    for k in 0..order {
        if c[k + 1][0].wrapping_abs() >= c[0][1] {
            rc[k] = if c[k + 1][0] > 0 { -64881 } else { 64881 };
            break;
        }
        let reflection = div32_var_q(c[k + 1][0].wrapping_neg(), c[0][1], 31);
        rc[k] = rshift_round(reflection, 15);
        for n in 0..order - k {
            let first = c[n + k + 1][0];
            let second = c[n][1];
            c[n + k + 1][0] = first.wrapping_add(smmul(second.wrapping_shl(1), reflection));
            c[n][1] = second.wrapping_add(smmul(first.wrapping_shl(1), reflection));
        }
    }
    c[0][1].max(1)
}
pub(super) fn k2a(rc: &[i32], a: &mut [i32]) {
    for (k, &reflection) in rc.iter().enumerate() {
        for n in 0..(k + 1) >> 1 {
            let first = a[n];
            let second = a[k - n - 1];
            a[n] = first.wrapping_add(smulww(second, reflection));
            a[k - n - 1] = second.wrapping_add(smulww(first, reflection));
        }
        a[k] = reflection.wrapping_shl(8).wrapping_neg();
    }
}
pub(super) fn warped_gain(a: &[i32], warp: i32) -> i32 {
    let mut gain = a[a.len() - 1];
    for &coef in a[..a.len() - 1].iter().rev() {
        gain = coef.wrapping_add(smulwb(gain, -warp));
    }
    gain = (1i32 << 24).wrapping_add(smulwb(gain, warp));
    inverse32_var_q(gain, 40)
}
fn to_monic(a: &mut [i32], warp: i32) -> i32 {
    for i in (1..a.len()).rev() {
        a[i - 1] = a[i - 1].wrapping_add(smulwb(a[i], -warp));
    }
    let nom = 65536 + smulwb(-warp, warp);
    let den = (1i32 << 24).wrapping_add(smulwb(a[0], warp));
    let gain = div32_var_q(nom, den, 24);
    for v in a {
        *v = smulww(gain, *v);
    }
    gain
}
pub(super) fn limit_warped(a: &mut [i32], warp: i32) {
    let mut gain = to_monic(a, warp);
    let limit_q20 = 67092087 >> 4;
    for iter in 0..10 {
        let mut maximum = -1;
        let mut index = 0;
        for (i, &v) in a.iter().enumerate() {
            if v.wrapping_abs() > maximum {
                maximum = v.wrapping_abs();
                index = i;
            }
        }
        let max_q20 = maximum >> 4;
        if max_q20 <= limit_q20 {
            return;
        }
        for i in 1..a.len() {
            a[i - 1] = a[i - 1].wrapping_add(smulwb(a[i], warp));
        }
        gain = inverse32_var_q(gain, 32);
        for v in a.iter_mut() {
            *v = smulww(gain, *v);
        }
        let chirp = 64881 - div32_var_q(smulwb(max_q20 - limit_q20, 819 + 102 * iter), max_q20 * (index as i32 + 1), 22);
        bwexpander32(a, chirp);
        gain = to_monic(a, warp);
    }
    // Upstream asserts here; valid encoder correlations converge within ten iterations.
    debug_assert!(false, "warped shaping coefficients did not converge");
}
