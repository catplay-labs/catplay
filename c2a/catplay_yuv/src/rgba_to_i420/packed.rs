//! Two 16-bit fields in a word hold red and blue. No SIMD is required.
use super::{ConversionError, I420Mut, convert_pairs, convert_rows, scalar};

const RB: u32 = 0x00ff_00ff;

#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
use super::dsp::{luma, uv};

#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
#[inline(always)]
fn luma(pixel: u32) -> u8 {
    // In the upper half, (R + B*65536) * (25 + 66*65536) gives
    // 66*R + 25*B. The low product 25*R cannot carry into it.
    // Distribute G_WEIGHT * (pixel - rb) over both terms. Alpha shifts
    // out of the word and MIPS32r2 can use MUL for the adjusted weight.
    const G_WEIGHT: u32 = 129 << 8;
    const RB_WEIGHT: u32 = ((66 << 16) | 25) - G_WEIGHT;
    let pixel = u32::from_le(pixel);
    let rb = (pixel & RB).wrapping_mul(RB_WEIGHT);
    let g = pixel.wrapping_mul(G_WEIGHT);
    (rb.wrapping_add(g).wrapping_add(0x1080_0000) >> 24) as u8
}

#[inline(always)]
fn chroma(a: u32, b: u32, c: u32, d: u32) -> (u8, u8) {
    let [a, b, c, d] = [a, b, c, d].map(u32::from_le);
    // Each field sums to at most 4 * 255 before rounding. Removing
    // the full red/blue sum also cancels any carry from red into green.
    let rb_sum = (a & RB) + (b & RB) + (c & RB) + (d & RB);
    let all = a.wrapping_add(b).wrapping_add(c).wrapping_add(d);
    let rb = ((rb_sum + 0x0002_0002) >> 2) & RB;
    let g = (all.wrapping_sub(rb_sum).wrapping_add(0x200) >> 10) & 255;
    uv(rb, g)
}

#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
#[inline(always)]
fn uv(rb: u32, g: u32) -> (u8, u8) {
    // Pack the U numerator in the low half and V in the high half.
    // After adding the bias, U is in 4208..=61328, so it cannot carry
    // or borrow across the boundary even when a difference is negative.
    let r = (rb & 255).wrapping_sub(g);
    let b = (rb >> 16).wrapping_sub(g);
    let uv = r
        .wrapping_mul((112 << 16) - 38)
        .wrapping_add(b.wrapping_mul(112u32.wrapping_sub(18 << 16)))
        .wrapping_add(0x8000_8000);
    ((uv >> 8) as u8, (uv >> 24) as u8)
}

#[inline(never)]
fn packed([a, b]: [&[u32]; 2], y0: &mut [u8], y1: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    let n = a.len() / 2;
    let input = a.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0);

    // Separate passes keep register pressure down on ARMv5. With more
    // registers, reuse each group of four loads for luma and chroma.
    if cfg!(target_arch = "arm") {
        for (src, dst) in [(a, &mut *y0), (b, &mut *y1)] {
            for (&pixel, out) in src.iter().zip(dst) {
                *out = luma(pixel);
            }
        }
        for (((a, b), u), v) in input.zip(u.iter_mut()).zip(v.iter_mut()) {
            (*u, *v) = chroma(a[0], a[1], b[0], b[1]);
        }
    } else {
        let y = y0
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(y1.as_chunks_mut::<2>().0);
        for ((((a, b), (y0, y1)), u), v) in input.zip(y).zip(u.iter_mut()).zip(v.iter_mut()) {
            *y0 = [luma(a[0]), luma(a[1])];
            *y1 = [luma(b[0]), luma(b[1])];
            (*u, *v) = chroma(a[0], a[1], b[0], b[1]);
        }
    }
    if !a.len().is_multiple_of(2) {
        let x = 2 * n;
        y0[x] = luma(a[x]);
        y1[x] = luma(b[x]);
        (u[x / 2], v[x / 2]) = chroma(a[x], a[x], b[x], b[x]);
    }
}

pub(super) fn convert(src: &[u8], stride: usize, dst: I420Mut<'_>) -> Result<(), ConversionError> {
    // SAFETY: u32 accepts every bit pattern. If stride is a multiple of
    // four, any trailing partial word is outside the visible footprint.
    if stride.is_multiple_of(4)
        && let ([], pixels, tail) = unsafe { src.align_to::<u32>() }
        && tail.len() < 4
    {
        return convert_rows(src, pixels, stride, dst, |a, b, y0, y1, u, v| packed([a, b], y0, y1, u, v));
    }
    convert_pairs(src, stride, dst, scalar::rows)
}
