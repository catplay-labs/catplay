use crate::storage::initialized;
use crate::{DecodeError as E, zeros};
use crate::{entropy::Plane, parser::Header};
use std::mem::MaybeUninit;

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
mod neon;

struct Tables {
    cr: [u32; 256],
    cb: [u32; 256],
}

impl Tables {
    const fn new() -> Self {
        let mut table = Self {
            cr: [0; 256],
            cb: [0; 256],
        };
        let mut i = 0;
        while i < 256 {
            let x = i as i32 - 128;
            table.cr[i] = pack((x * 91881 + 32768) >> 16, -46802 * x);
            table.cb[i] = pack((x * 116130 + 32768) >> 16, -22554 * x + 32768);
            i += 1;
        }
        table
    }
}

// Each word holds a signed red or blue offset biased by 256 in its
// high nine bits. The low 23 bits hold one green contribution, biased
// by 128 in Q15. Both Q16 coefficients and the rounding term are even,
// so this shift loses no precision. Only round green after summing.
const fn pack(offset: i32, green: i32) -> u32 {
    let other = (offset + 256) as u32;
    assert!(green & 1 == 0);
    let green = ((green >> 1) + (128 << 15)) as u32;
    assert!(other < 512 && green < 1 << 23);
    other << 23 | green
}

static TABLES: Tables = Tables::new();

static CLIP_LOOKUP: [u8; 768] = {
    let mut t = [0; 768];
    let mut i = 0;
    while i < 768 {
        let v = i as i32 - 256;
        t[i] = if v < 0 {
            0
        } else if v > 255 {
            255
        } else {
            v as u8
        };
        i += 1;
    }
    t
};
#[inline(always)]
fn write_pixel(out: &mut [MaybeUninit<u8>], pixel: [u8; 4]) {
    out[0].write(pixel[0]);
    out[1].write(pixel[1]);
    out[2].write(pixel[2]);
    out[3].write(pixel[3]);
}

// Keep the pixel loop independent of the entropy decoder and its live state.
#[inline(never)]
fn color(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [MaybeUninit<u8>], t: &Tables) {
    assert_eq!(cb.len(), y.len());
    assert_eq!(cr.len(), y.len());
    let (out, tail) = out.as_chunks_mut::<4>();
    assert!(tail.is_empty());
    assert_eq!(y.len(), out.len());
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    let start = {
        let y = y.as_chunks::<16>().0;
        let cb = cb.as_chunks::<16>().0;
        let cr = cr.as_chunks::<16>().0;
        let out = out.as_chunks_mut::<16>().0;
        for (((y, cb), cr), pixels) in y.iter().zip(cb).zip(cr).zip(out) {
            // SAFETY: this path is compiled only for ARM with NEON.
            unsafe { neon::color(y, cb, cr, pixels) };
        }
        y.len() * 16
    };
    #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
    let start = 0;
    // Every offset is in 0..512, including the sum of two Q15
    // contributions. Shift the clipping window by the current luma.
    for i in start..y.len() {
        let range = &CLIP_LOOKUP[y[i] as usize..][..512];
        let cr = t.cr[cr[i] as usize];
        let cb = t.cb[cb[i] as usize];
        let r = cr >> 23;
        let b = cb >> 23;
        let g = ((cb & 0x7f_ffff) + (cr & 0x7f_ffff)) >> 15;
        write_pixel(&mut out[i], [range[r as usize], range[g as usize], range[b as usize], 255]);
    }
}

fn upsample_pair(plane: &Plane, y: usize, height: usize, width: usize, out: &mut [u8]) {
    // The chroma ring contains two MCU rows of eight samples each.
    let line = |r: usize| &plane.data[(r & 15) * plane.stride..][..width.div_ceil(2)];
    let prev = line(y.saturating_sub(1));
    let cur = line(y);
    let next = line((y + 1).min(height - 1));
    let (a, b) = out.split_at_mut(width);
    // Process two output rows in parallel in the low/high halves of
    // one u32. Vertical sums fit in 10 bits, horizontal sums plus bias
    // are at most 16*255+8, so the lanes never carry into each other.
    let vertical = |i: usize| u32::from(cur[i]) * 0x0003_0003 + (u32::from(prev[i]) | (u32::from(next[i]) << 16));
    let mut left = vertical(0);
    let first = 4 * left + 0x0008_0008;
    a[0] = (first >> 4) as u8;
    b[0] = (first >> 20) as u8;
    // The first sample uses the clamped left edge. Interior pairs
    // straddle adjacent columns. An even width leaves one right edge.
    let (aa, a_tail) = a[1..].as_chunks_mut::<2>();
    let (bb, b_tail) = b[1..].as_chunks_mut::<2>();
    assert_eq!(aa.len(), bb.len());
    assert_eq!(aa.len() + 1, cur.len());
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    let start = neon::pairs(cur, prev, next, aa, bb);
    #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
    let start = 0;
    if start > 0 {
        left = vertical(start);
    }
    for i in start..aa.len() {
        let right = vertical(i + 1);
        let (a, b) = (&mut aa[i], &mut bb[i]);
        let odd = 3 * left + right + 0x0007_0007;
        let even = 3 * right + left + 0x0008_0008;
        a[0] = (odd >> 4) as u8;
        a[1] = (even >> 4) as u8;
        b[0] = (odd >> 20) as u8;
        b[1] = (even >> 20) as u8;
        left = right;
    }
    if let ([a], [b]) = (a_tail, b_tail) {
        let last = 4 * left + 0x0007_0007;
        *a = (last >> 4) as u8;
        *b = (last >> 20) as u8;
    }
}

pub(crate) fn render(h: &Header, data: &[u8]) -> Result<Vec<u8>, E> {
    let mut out = crate::storage::uninit(h.width * h.height * 4)?;
    let mut remaining = out.as_mut_slice();
    let scratch = if h.max_h == 2 { h.width * 2 } else { 0 };
    let mut cb = zeros(scratch)?;
    let mut cr = zeros(scratch)?;
    let mut start = 0;
    crate::entropy::decode(data, h, |my, planes| {
        // Keep two MCU rows in a ring. For 4:2:0, the last pair of
        // luma rows needs the first chroma sample of the next MCU row.
        let decoded = (my + 1) * h.max_v * 8;
        let end = if decoded >= h.height {
            h.height
        } else if h.max_v == 2 {
            decoded - 2
        } else {
            decoded
        };
        let rows = remaining
            .split_off_mut(..(end - start) * h.width * 4)
            .unwrap();
        let line = |p: usize, y: usize| &planes[p].data[y * planes[p].stride..][..h.width];
        if planes.len() == 1 {
            for (i, row) in rows.chunks_exact_mut(h.width * 4).enumerate() {
                for (&v, p) in line(0, (start + i) & 15)
                    .iter()
                    .zip(row.as_chunks_mut::<4>().0)
                {
                    write_pixel(p, [v, v, v, 255]);
                }
            }
        } else if h.max_h == 1 {
            for (i, row) in rows.chunks_exact_mut(h.width * 4).enumerate() {
                let y = (start + i) & 15;
                color(line(0, y), line(1, y), line(2, y), row, &TABLES);
            }
        } else {
            for (i, pair) in rows.chunks_mut(h.width * 8).enumerate() {
                let cy = start / 2 + i;
                upsample_pair(&planes[1], cy, h.height.div_ceil(2), h.width, &mut cb);
                upsample_pair(&planes[2], cy, h.height.div_ceil(2), h.width, &mut cr);
                for (j, row) in pair.chunks_exact_mut(h.width * 4).enumerate() {
                    let yy = line(0, (cy * 2 + j) & 31);
                    color(yy, &cb[j * h.width..][..h.width], &cr[j * h.width..][..h.width], row, &TABLES);
                }
            }
        }
        start = end;
    })
    .map_err(E::propagate)?;
    assert!(remaining.is_empty());
    // SAFETY: Each stripe consumes complete RGBA rows and initializes
    // all four bytes per pixel. The stripes cover the entire allocation.
    Ok(unsafe { initialized(out) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packed_tables_match_q16_for_every_chroma_pair() {
        for cb in 0..=255 {
            for cr in 0..=255 {
                let b = TABLES.cb[cb];
                let r = TABLES.cr[cr];
                let (cb, cr) = (cb as i32 - 128, cr as i32 - 128);
                assert_eq!((r >> 23) as i32 - 256, (cr * 91881 + 32768) >> 16);
                assert_eq!((b >> 23) as i32 - 256, (cb * 116130 + 32768) >> 16);
                let green = ((r & 0x7f_ffff) + (b & 0x7f_ffff)) >> 15;
                assert_eq!(green as i32 - 256, (cr * -46802 + cb * -22554 + 32768) >> 16);
            }
        }
    }

    #[test]
    fn clipping_window_covers_every_luma_and_channel_offset() {
        for y in 0..=255 {
            for offset in 0..512 {
                assert_eq!(CLIP_LOOKUP[y + offset], (y as i32 + offset as i32 - 256).clamp(0, 255) as u8);
            }
        }
    }

    #[test]
    fn color_matches_q16_across_blocks_and_tail() {
        let y: [u8; 273] = std::array::from_fn(|i| (i * 73) as u8);
        let cb: [u8; 273] = std::array::from_fn(|i| (i * 11) as u8);
        let cr: [u8; 273] = std::array::from_fn(|i| (i * 59) as u8);
        let mut out = [MaybeUninit::new(0x5a); 4 * 273 + 2];
        color(&y, &cb, &cr, &mut out[1..4 * 273 + 1], &TABLES);
        // SAFETY: every byte was initialized before calling color.
        let bytes = out.map(|v| unsafe { v.assume_init() });
        assert_eq!((bytes[0], bytes[4 * 273 + 1]), (0x5a, 0x5a));
        for (i, pixel) in bytes[1..].as_chunks::<4>().0.iter().enumerate() {
            let b = i32::from(cb[i]) - 128;
            let r = i32::from(cr[i]) - 128;
            let clip = |v: i32| (i32::from(y[i]) + ((v + 32768) >> 16)).clamp(0, 255) as u8;
            assert_eq!(*pixel, [clip(r * 91881), clip(-22554 * b - 46802 * r), clip(b * 116130), 255]);
        }
    }

    #[test]
    fn rgba_rows_preserve_channel_order_for_every_output_alignment() {
        let (y, cb, cr) = ([0, 100, 255], [128, 0, 255], [128, 255, 0]);
        for offset in 0..4 {
            let mut out = [MaybeUninit::new(0x5a); 16];
            color(&y, &cb, &cr, &mut out[offset..offset + 12], &TABLES);
            let actual = out.map(|v| unsafe { v.assume_init() });
            assert_eq!(&actual[offset..offset + 12], &[0, 0, 0, 255, 255, 53, 0, 255, 76, 255, 255, 255]);
            assert!(
                actual[..offset]
                    .iter()
                    .chain(&actual[offset + 12..])
                    .all(|&b| b == 0x5a)
            );
        }
    }
    #[test]
    fn fancy_420_matches_individual_samples_at_vector_boundaries() {
        for width in 1usize..=129 {
            let stride = width.div_ceil(2);
            let plane = Plane {
                stride,
                data: (0..3 * stride).map(|i| (i * 149 + 37) as u8).collect(),
            };
            let mut out = vec![0; 2 * width];
            upsample_pair(&plane, 1, 3, width, &mut out);
            for (row, neighbor) in out.chunks_exact(width).zip([0, 2]) {
                let v = |i| 3 * u32::from(plane.data[stride + i]) + u32::from(plane.data[neighbor * stride + i]);
                for (x, &value) in row.iter().enumerate() {
                    let i = x / 2;
                    let (j, bias) = if x % 2 == 0 {
                        (i.saturating_sub(1), 8)
                    } else {
                        ((i + 1).min(stride - 1), 7)
                    };
                    assert_eq!(value, ((3 * v(i) + v(j) + bias) >> 4) as u8);
                }
            }
        }
    }

    #[test]
    fn fancy_420_crosses_the_chroma_ring_boundary() {
        let plane = Plane {
            data: (0..16).map(|row| if row == 0 { 80 } else { 40 }).collect(),
            stride: 1,
        };
        let mut out = [0; 2];
        upsample_pair(&plane, 15, 17, 1, &mut out);
        assert_eq!(out, [40, 50]);
        upsample_pair(&plane, 16, 17, 1, &mut out);
        assert_eq!(out, [70, 80]);
    }

    #[test]
    fn fancy_420_handles_clamped_edges_and_odd_widths() {
        let plane = Plane {
            data: vec![10, 30, 50, 70],
            stride: 2,
        };
        let expected = [[10, 15, 25, 30], [20, 25, 35, 40], [40, 45, 55, 60], [50, 55, 65, 70]];
        for (y, want) in expected.iter().enumerate() {
            let mut out = [0; 8];
            upsample_pair(&plane, y / 2, 2, 4, &mut out);
            assert_eq!(&out[(y % 2) * 4..][..4], want);
            let mut odd = [0; 6];
            upsample_pair(&plane, y / 2, 2, 3, &mut odd);
            assert_eq!(odd[(y % 2) * 3..][..3], want[..3]);
        }
        let plane = Plane {
            data: vec![123],
            stride: 1,
        };
        let mut out = [0; 2];
        upsample_pair(&plane, 0, 1, 1, &mut out);
        assert_eq!(out, [123; 2]);
    }
}
