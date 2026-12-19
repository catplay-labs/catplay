//! Full 8×8 IDCT in two groups of four lanes. Preserve the scalar
//! rounding between passes and widen before horizontal arithmetic.
use super::{SCALE_BITS, idct_square};
use core::arch::arm::*;
type H = int16x4_t;

// The odd basis is symmetric, so axes and regular blocks share it.
const ODD: [[i16; 4]; 4] = [
    [5683, 4816, 3219, 1131],
    [4816, -1129, -5681, -3218],
    [3219, -5681, 1132, 4816],
    [1131, -3218, 4816, -5680],
];

#[inline]
#[target_feature(enable = "neon,v7")]
pub(super) fn idct(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    if input[9] == 0 && no_mixed_ac(input) {
        axes(input, q, out, stride);
    } else {
        dense(input, q, out, stride);
    }
}

#[target_feature(enable = "neon,v7")]
#[inline(never)]
fn dense(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    // Separate even and odd columns. Narrow with saturation so a product
    // outside i16 cannot wrap into the accepted range. Unsigned magnitude
    // also catches abs(i16::MIN) == 0x8000.
    let mut left = [vdup_n_s16(0); 8];
    let mut right = [vdup_n_s16(0); 8];
    let mut peak = vdupq_n_u16(0);
    for y in 0..8 {
        // SAFETY: Each row contains exactly eight coefficients and quantizers.
        let p = unsafe { vld2_s16(input.as_ptr().add(8 * y)) };
        let c = unsafe { vld2_s16(q.as_ptr().add(8 * y)) };
        let a = vmull_s16(p.0, c.0);
        let b = vmull_s16(p.1, c.1);
        let row = vcombine_s16(vqmovn_s32(a), vqmovn_s32(b));
        peak = vmaxq_u16(peak, vreinterpretq_u16_s16(vabsq_s16(row)));
        left[y] = vget_low_s16(row);
        right[y] = vget_high_s16(row);
    }
    let peak = vmax_u16(vget_low_u16(peak), vget_high_u16(peak));
    let peak = vpmax_u16(peak, peak);
    // Each output row of the transform matrix has absolute coefficient
    // sum <= 30610. With |input| <= 1024, all intermediate products and
    // sums fit i32. The rounded results after the first pass and
    // division by 1024 fit i16. Larger inputs use the original wide math.
    if vget_lane_u16::<0>(vpmax_u16(peak, peak)) > 1024 {
        return idct_square::<8>(input, q, out, stride);
    }
    let [a, b] = vert(&left);
    let [c, d] = vert(&right);

    assert!(out.len() >= 8 && stride <= (out.len() - 8) / 7);
    let mut store = |base: usize, words: [uint8x8_t; 4]| {
        for (i, word) in words.into_iter().enumerate() {
            // SAFETY: base is 0 or 4 and the bound above covers all eight stores.
            unsafe { vst1_u8(out.as_mut_ptr().add((base + i) * stride), word) };
        }
    };
    store(0, horiz(&a, &c));
    store(4, horiz(&b, &d));
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn vert(input: &[H; 8]) -> [[H; 4]; 2] {
    let [a, b, c, d, e, f, g, h] = transform::<0>(input).map(|v| vrshrn_n_s32::<10>(v));
    [[a, b, c, d], [e, f, g, h]]
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn transform<const BIAS: i32>(input: &[H; 8]) -> [int32x4_t; 8] {
    let [v0, d, v2, c, v4, b, v6, a] = *input;
    let t2 = vmlal_n_s16(vmull_n_s16(v2, 2217), v6, -5350);
    let t3 = vmlal_n_s16(vmull_n_s16(v2, 5352), v6, 2217);
    let t0 = vaddq_s32(vshlq_n_s32::<12>(vaddl_s16(v0, v4)), vdupq_n_s32(BIAS));
    let t1 = vaddq_s32(vshlq_n_s32::<12>(vsubl_s16(v0, v4)), vdupq_n_s32(BIAS));
    let x0 = vaddq_s32(t0, t3);
    let x3 = vsubq_s32(t0, t3);
    let x1 = vaddq_s32(t1, t2);
    let x2 = vsubq_s32(t1, t2);
    // Expanded odd part from the scalar transform. Products accumulate
    // in i32, including when two vertical results would overflow i16.
    let dot = |[kd, kc, kb, ka]: [i16; 4]| {
        let v = vmull_n_s16(a, ka);
        let v = vmlal_n_s16(v, b, kb);
        let v = vmlal_n_s16(v, c, kc);
        vmlal_n_s16(v, d, kd)
    };
    let t0 = dot(ODD[3]);
    let t1 = dot(ODD[2]);
    let t2 = dot(ODD[1]);
    let t3 = dot(ODD[0]);
    [
        vaddq_s32(x0, t3),
        vaddq_s32(x1, t2),
        vaddq_s32(x2, t1),
        vaddq_s32(x3, t0),
        vsubq_s32(x3, t0),
        vsubq_s32(x2, t1),
        vsubq_s32(x1, t2),
        vsubq_s32(x0, t3),
    ]
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn horiz(left: &[H; 4], right: &[H; 4]) -> [uint8x8_t; 4] {
    // SAFETY: each array holds four contiguous four-lane i16 vectors.
    // The interleaved loads transpose them into four parallel rows.
    let int16x4x4_t(v0, v2, v4, v6) = unsafe { vld4_s16(left.as_ptr().cast()) };
    let int16x4x4_t(d, c, b, a) = unsafe { vld4_s16(right.as_ptr().cast()) };
    let h = transform::<SCALE_BITS>(&[v0, d, v2, c, v4, b, v6, a]);
    let pair = |a, b| vqshrn_n_u16::<1>(vcombine_u16(vqshrun_n_s32::<16>(a), vqshrun_n_s32::<16>(b)));

    let p = vzip_u8(pair(h[0], h[2]), pair(h[1], h[3]));
    let q = vzip_u8(pair(h[4], h[6]), pair(h[5], h[7]));
    let a = vzip_u16(vreinterpret_u16_u8(p.0), vreinterpret_u16_u8(p.1));
    let b = vzip_u16(vreinterpret_u16_u8(q.0), vreinterpret_u16_u8(q.1));
    let rows = vzipq_u32(
        vreinterpretq_u32_u16(vcombine_u16(a.0, a.1)),
        vreinterpretq_u32_u16(vcombine_u16(b.0, b.1)),
    );
    let ab = vreinterpretq_u8_u32(rows.0);
    let cd = vreinterpretq_u8_u32(rows.1);
    [vget_low_u8(ab), vget_high_u8(ab), vget_low_u8(cd), vget_high_u8(cd)]
}

#[inline]
#[target_feature(enable = "neon,v7")]
fn no_mixed_ac(input: &[i16; 64]) -> bool {
    let mut chk = vdupq_n_s16(0);
    for i in 1..8 {
        // SAFETY: i in 1..8 selects a complete row of the block.
        chk = vorrq_s16(chk, unsafe { vld1q_s16(input.as_ptr().add(8 * i)) });
    }
    let chk = vsetq_lane_s16::<0>(0, chk);
    let chk = vreinterpretq_u32_s16(chk);
    let chk = vorr_u32(vget_high_u32(chk), vget_low_u32(chk));
    vget_lane_u32::<0>(vpmax_u32(chk, chk)) == 0
}

#[inline]
#[target_feature(enable = "neon,v7")]
fn axes_col(x: &[i16; 64]) -> int16x8_t {
    // SAFETY: two groups of 32 contiguous i16 values in the 8x8 block.
    let top = unsafe { vld4q_s16(x.as_ptr()) }.0;
    let bottom = unsafe { vld4q_s16(x.as_ptr().add(32)) }.0;
    vuzpq_s16(top, bottom).0
}

#[inline]
#[target_feature(enable = "neon,v7")]
fn axes_dequant(x: int16x8_t, q: int16x8_t) -> int16x8_t {
    let a = vmull_s16(vget_low_s16(x), vget_low_s16(q));
    let b = vmull_s16(vget_high_s16(x), vget_high_s16(q));
    vcombine_s16(vqmovn_s32(a), vqmovn_s32(b))
}

#[inline]
#[target_feature(enable = "neon,v7")]
fn axes_transform(input: int16x8_t) -> [int32x4_t; 2] {
    let int16x4x2_t(ev, od) = vuzp_s16(vget_low_s16(input), vget_high_s16(input));
    // Each lane holds one output. The back half is mirrored, with
    // negated odd terms, so a pair of vectors covers all eight pixels.
    // SAFETY: the four weights exactly fill an int16x4_t.
    let weights = |w: [i16; 4]| unsafe { vld1_s16(w.as_ptr()) };
    let e = vmull_lane_s16::<0>(vdup_n_s16(4096), ev);
    let e = vmlal_lane_s16::<1>(e, weights([5352, 2217, -2217, -5352]), ev);
    let e = vmlal_lane_s16::<2>(e, weights([4096, -4096, -4096, 4096]), ev);
    let e = vmlal_lane_s16::<3>(e, weights([2217, -5350, 5350, -2217]), ev);
    let o = vmull_lane_s16::<0>(weights(ODD[0]), od);
    let o = vmlal_lane_s16::<1>(o, weights(ODD[1]), od);
    let o = vmlal_lane_s16::<2>(o, weights(ODD[2]), od);
    let o = vmlal_lane_s16::<3>(o, weights(ODD[3]), od);
    [vaddq_s32(e, o), vsubq_s32(e, o)]
}

#[inline(never)]
#[target_feature(enable = "neon,v7")]
fn axes(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    // SAFETY: both arrays contain a complete row. Include DC only
    // in the first column so that it contributes exactly once.
    let h = unsafe { vld1q_s16(input.as_ptr()) };
    let h = axes_dequant(vsetq_lane_s16::<0>(0, h), unsafe { vld1q_s16(q.as_ptr()) });
    let v = axes_dequant(axes_col(input), axes_col(q));
    let peak = vmaxq_u16(vreinterpretq_u16_s16(vabsq_s16(h)), vreinterpretq_u16_s16(vabsq_s16(v)));
    let peak = vmax_u16(vget_low_u16(peak), vget_high_u16(peak));
    let peak = vpmax_u16(peak, peak);
    if vget_lane_u16::<0>(vpmax_u16(peak, peak)) > 1024 {
        return dense(input, q, out, stride);
    }
    let [a, b] = axes_transform(v);
    let [l, r] = axes_transform(h);
    // For AC terms in row zero, the vertical pass simply multiplies by
    // four. Thus (4*H + (V << 12) + SCALE_BITS) >> 17 is exactly
    // (((H + SCALE_BITS/4) >> 10) + V) >> 5 with V already rounded.
    // The horizontal basis excludes DC, so its absolute sum is <=26514.
    // The bias contributes less than 4113 after shifting, so H fits i16.
    let l = vaddq_s32(l, vdupq_n_s32(SCALE_BITS / 4));
    let r = vaddq_s32(r, vdupq_n_s32(SCALE_BITS / 4));
    let h = vcombine_s16(vshrn_n_s32::<10>(l), vrev64_s16(vshrn_n_s32::<10>(r)));
    let a = vrshrn_n_s32::<10>(a);
    let b = vrshrn_n_s32::<10>(b);
    let bases = [
        vdupq_lane_s16::<0>(a),
        vdupq_lane_s16::<1>(a),
        vdupq_lane_s16::<2>(a),
        vdupq_lane_s16::<3>(a),
        vdupq_lane_s16::<3>(b),
        vdupq_lane_s16::<2>(b),
        vdupq_lane_s16::<1>(b),
        vdupq_lane_s16::<0>(b),
    ];
    assert!(out.len() >= 8 && stride <= (out.len() - 8) / 7);
    for (i, base) in bases.into_iter().enumerate() {
        // Saturation beyond i16 cannot change the final clipped byte.
        let y = vqshrun_n_s16::<5>(vqaddq_s16(h, base));
        // SAFETY: the bound above covers all eight stores and their offsets.
        unsafe {
            vst1_u8(out.as_mut_ptr().add(i * stride), y);
        }
    }
}
