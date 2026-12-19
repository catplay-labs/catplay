//! ARMv5TE signed halfword products for aligned RGBA pixels.
use core::arch::asm;

#[inline(always)]
pub(super) fn luma(pixel: u32) -> u8 {
    let pixel = u32::from_le(pixel);
    let sum: i32;
    // SAFETY: v5te is enabled. Both halves of rb and the low half of g
    // are in 0..=255. No accumulator exceeds 56100 or sets the Q flag.
    unsafe {
        asm!(
            "smulbb {sum}, {rb}, {weights}",
            "smlatt {sum}, {rb}, {weights}, {sum}",
            "smlabb {sum}, {g}, {green}, {sum}",
            sum = out(reg) sum,
            rb = in(reg) (pixel & 0x00ff_00ff),
            g = in(reg) ((pixel >> 8) & 255),
            weights = in(reg) ((25 << 16) | 66),
            green = in(reg) 129,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    ((sum + 0x1080) >> 8) as u8
}

#[inline(always)]
pub(super) fn uv(rb: u32, green: u32) -> (u8, u8) {
    // Bias R-G and B-G by 2^14. The coefficient sums 74 and 94 both
    // contribute 32768 modulo 65536, the required chroma offset.
    let bias = 16384 - green;
    let diff = rb + bias + (bias << 16);
    let (u, v): (i32, i32);
    // SAFETY: v5te is enabled. Both halves are in 16129..=16639 and
    // the two signed dot products fit i32. No memory or flags are changed.
    unsafe {
        asm!(
            "smulbb {u}, {diff}, {uw}",
            "smulbb {v}, {diff}, {vw}",
            "smlatt {u}, {diff}, {uw}, {u}",
            "smlatt {v}, {diff}, {vw}, {v}",
            u = out(reg) u, v = out(reg) v,
            diff = in(reg) diff,
            uw = in(reg) ((112 << 16) | u32::from(-38i16 as u16)),
            vw = in(reg) ((-18i32 << 16) | 112),
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    ((u >> 8) as u8, (v >> 8) as u8)
}
