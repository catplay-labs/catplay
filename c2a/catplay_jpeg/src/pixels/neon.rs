//! ARMv7 NEON kernels for 4:2:0 interpolation and RGBA output.
use core::arch::arm::*;
use core::mem::MaybeUninit;
#[target_feature(enable = "neon,v7")]
#[inline]
pub(super) fn color(y: &[u8; 16], cb: &[u8; 16], cr: &[u8; 16], out: &mut [[MaybeUninit<u8>; 4]; 16]) {
    // SAFETY: each input holds 16 bytes. The byte loads accept unaligned rows.
    let (y, cb, cr) = unsafe { (vld1q_u8(y.as_ptr()), vld1q_u8(cb.as_ptr()), vld1q_u8(cr.as_ptr())) };
    let half = |y, cb, cr| {
        let center = |x| vreinterpretq_s16_u16(vsubl_u8(x, vdup_n_u8(128)));
        let cb = center(cb);
        let cr = center(cr);
        // Q14 rounds identically to the Q16 red and blue coefficients
        // for every byte. Double the centered samples for the Q15 multiply.
        let r = vqrdmulhq_n_s16(vshlq_n_s16::<1>(cr), 22970);
        let b = vqrdmulhq_n_s16(vshlq_n_s16::<1>(cb), 29033);
        // Both green coefficients are even. Accumulate in Q15, then round once.
        let green = |cb, cr| vrshrn_n_s32::<15>(vmlal_n_s16(vmull_n_s16(cb, -11277), cr, -23401));
        let g = vcombine_s16(
            green(vget_low_s16(cb), vget_low_s16(cr)),
            green(vget_high_s16(cb), vget_high_s16(cr)),
        );
        let clip = |offset| vqmovun_s16(vreinterpretq_s16_u16(vaddw_u8(vreinterpretq_u16_s16(offset), y)));

        (clip(r), clip(g), clip(b))
    };
    let (r0, g0, b0) = half(vget_low_u8(y), vget_low_u8(cb), vget_low_u8(cr));
    let (r1, g1, b1) = half(vget_high_u8(y), vget_high_u8(cb), vget_high_u8(cr));
    let rgba = uint8x16x4_t(vcombine_u8(r0, r1), vcombine_u8(g0, g1), vcombine_u8(b0, b1), vdupq_n_u8(255));
    // SAFETY: the exclusive output contains 16 packed pixels. The
    // interleaved byte store initializes all 64 bytes, including alpha.
    unsafe { vst4q_u8(out.as_mut_ptr().cast(), rgba) };
}

#[inline(always)]
pub(super) fn pairs(cur: &[u8], prev: &[u8], next: &[u8], a: &mut [[u8; 2]], b: &mut [[u8; 2]]) -> usize {
    let n = a.len();
    if n < 8 {
        return 0;
    }
    assert_eq!(n, b.len());
    assert_eq!(cur.len(), n + 1);
    assert_eq!(prev.len(), n + 1);
    assert_eq!(next.len(), n + 1);
    // Overlap the last group with its predecessor to keep the right
    // edge within the source slice. Repeated pairs are identical.
    for j in (0..n).step_by(8) {
        let i = j.min(n - 8);
        // SAFETY: NEON is enabled. Both 8-byte loads at i and i+1
        // fit the n+1 source bytes; each store replaces 8 complete
        // pairs within n pairs, including the overlapping last group.
        unsafe {
            let triple = |i| vmull_u8(vld1_u8(cur.as_ptr().add(i)), vdup_n_u8(3));
            let (left, right) = (triple(i), triple(i + 1));
            let line = |adj: &[u8], dst: &mut [[u8; 2]]| {
                let l = vaddw_u8(left, vld1_u8(adj.as_ptr().add(i)));
                let r = vaddw_u8(right, vld1_u8(adj.as_ptr().add(i + 1)));
                let sum = vaddq_u16(l, r);
                let odd = vaddq_u16(sum, vshlq_n_u16::<1>(l));
                let even = vaddq_u16(sum, vshlq_n_u16::<1>(r));
                let lo = vshrn_n_u16::<4>(vaddq_u16(odd, vdupq_n_u16(7)));
                let hi = vrshrn_n_u16::<4>(even);
                vst2_u8(dst.as_mut_ptr().add(i).cast(), uint8x8x2_t(lo, hi));
            };
            line(prev, a);
            line(next, b);
        }
    }
    n
}
