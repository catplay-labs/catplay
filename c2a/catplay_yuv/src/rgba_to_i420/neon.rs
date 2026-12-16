//! Fused two-row NEON conversion. Reuse deinterleaved RGB for both Y and UV.
use core::arch::arm::*;

use super::{ConversionError, I420Mut, convert_pairs, scalar};

#[target_feature(enable = "neon,v7")]
#[inline]
fn luma(r: uint8x8_t, g: uint8x8_t, b: uint8x8_t) -> uint8x8_t {
    let y = vmull_u8(r, vdup_n_u8(66));
    let y = vmlal_u8(y, g, vdup_n_u8(129));
    let y = vmlal_u8(y, b, vdup_n_u8(25));
    vaddhn_u16(y, vdupq_n_u16(0x1080))
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn write_y(rgba: uint8x16x4_t, dst: &mut [u8; 16]) {
    let (r, g, b) = (rgba.0, rgba.1, rgba.2);
    let lo = luma(vget_low_u8(r), vget_low_u8(g), vget_low_u8(b));
    let hi = luma(vget_high_u8(r), vget_high_u8(g), vget_high_u8(b));
    // SAFETY: NEON is enabled for this module. The output holds exactly one vector.
    unsafe { vst1q_u8(dst.as_mut_ptr(), vcombine_u8(lo, hi)) }
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn average(top: uint8x16_t, bottom: uint8x16_t) -> uint16x8_t {
    // Round once after summing all four pixels of each 2×2 block.
    vrshrq_n_u16::<2>(vpadalq_u8(vpaddlq_u8(top), bottom))
}

#[target_feature(enable = "neon,v7")]
#[inline]
fn block(top: &[u8; 64], bottom: &[u8; 64], y0: &mut [u8; 16], y1: &mut [u8; 16], u: &mut [u8; 8], v: &mut [u8; 8]) {
    // SAFETY: NEON is enabled for this module. Each input contains 16 packed
    // RGBA pixels and the byte loads support unaligned addresses.
    let a = unsafe { vld4q_u8(top.as_ptr()) };
    write_y(a, y0);
    // SAFETY: the bottom row has the same 64-byte footprint as the top.
    let b = unsafe { vld4q_u8(bottom.as_ptr()) };
    write_y(b, y1);
    let r = average(a.0, b.0);
    // Fold the chroma bias into the green average. Both -74 and -94
    // are 2 mod 4, so multiplying either by 2^14 adds 2^15 mod 2^16.
    let g = vorrq_u16(average(a.1, b.1), vdupq_n_u16(0x4000));
    let b = average(a.2, b.2);
    // Express U and V in terms of B-G and R-G. The signed differences
    // lie in -16639..=-16129, so saturation cannot change the result.
    // vqsub keeps LLVM from distributing the four multiplies over R,G,B.
    // Wrap 16-bit products. The final biased numerators are in 4208..=61328.
    let g = vreinterpretq_s16_u16(g);
    let bg = vreinterpretq_u16_s16(vqsubq_s16(vreinterpretq_s16_u16(b), g));
    let rg = vreinterpretq_u16_s16(vqsubq_s16(vreinterpretq_s16_u16(r), g));
    let uu = vmlsq_n_u16(vmulq_n_u16(bg, 112), rg, 38);
    let vv = vmlsq_n_u16(vmulq_n_u16(rg, 112), bg, 18);
    let uu = vshrn_n_u16::<8>(uu);
    let vv = vshrn_n_u16::<8>(vv);
    // SAFETY: Each output contains exactly eight bytes and is exclusive.
    unsafe {
        vst1_u8(u.as_mut_ptr(), uu);
        vst1_u8(v.as_mut_ptr(), vv);
    }
}

// Isolate the hot loop so LLVM keeps both rows and their sums in NEON registers.
#[inline(never)]
fn prefix_blocks(top: &[u8], bottom: &[u8], y0: &mut [u8], y1: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    let src = top
        .as_chunks::<64>()
        .0
        .iter()
        .zip(bottom.as_chunks::<64>().0);
    let y = y0
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(y1.as_chunks_mut::<16>().0);
    let uv = u
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(v.as_chunks_mut::<8>().0);
    for (((a, b), (y0, y1)), (u, v)) in src.zip(y).zip(uv) {
        // SAFETY: this module only builds on ARMv7 with NEON enabled.
        unsafe { block(a, b, y0, y1, u, v) };
    }
}

fn rows(top: &[u8], bottom: &[u8], y0: &mut [u8], y1: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    prefix_blocks(top, bottom, y0, y1, u, v);
    let whole = top.len() / 64;
    if !top.len().is_multiple_of(64) {
        let a = &top[64 * whole..];
        let b = &bottom[64 * whole..];
        scalar::rows(
            a,
            b,
            &mut y0[16 * whole..],
            &mut y1[16 * whole..],
            &mut u[8 * whole..],
            &mut v[8 * whole..],
        );
    }
}

pub(super) fn convert(src: &[u8], stride: usize, dst: I420Mut<'_>) -> Result<(), ConversionError> {
    convert_pairs(src, stride, dst, rows)
}
