//! Fixed-point 8×8 inverse DCT with dequantization in the column pass.
//! Each pass rounds independently and skips the full transform for DC-only
//! inputs. The row pass shifts and clamps samples to the 8-bit output range.

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
mod neon;

#[inline(always)]
fn dequant(input: &[i16; 64], q: &[i16; 64], at: usize) -> i32 {
    i32::from(input[at]).wrapping_mul(i32::from(q[at]))
}
const SCALE_BITS: i32 = 512 + 65536 + (128 << 17);

#[inline(always)]
fn wa(a: i32, b: i32) -> i32 {
    a.wrapping_add(b)
}

#[inline(always)]
fn ws(a: i32, b: i32) -> i32 {
    a.wrapping_sub(b)
}

#[inline(always)]
fn wm(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}

#[inline]
pub fn idct_int_1x1(dc: i32, mut out_vector: &mut [u8], stride: usize) {
    let coeff = ((wa(wa(dc, 4), 1024) >> 3).clamp(0, 255)) as u8;

    out_vector[..8].fill(coeff);
    for _ in 0..7 {
        out_vector = &mut out_vector[stride..];
        out_vector[..8].fill(coeff);
    }
}

#[inline(always)]
fn transform(get: impl Fn(usize) -> i32, bias: i32) -> [i32; 8] {
    let p2 = get(2);
    let p3 = get(6);

    let p1 = wm(wa(p2, p3), 2217);
    let t2 = wa(p1, wm(p3, -7567));
    let t3 = wa(p1, wm(p2, 3135));

    let p2 = get(0);
    let p3 = get(4);

    let t0 = fsh(wa(p2, p3));
    let t1 = fsh(ws(p2, p3));

    let x0 = wa(wa(t0, t3), bias);
    let x3 = wa(ws(t0, t3), bias);
    let x1 = wa(wa(t1, t2), bias);
    let x2 = wa(ws(t1, t2), bias);

    let (t0, t1, t2, t3) = if cfg!(all(target_arch = "arm", not(target_feature = "neon"))) {
        // Expanding the odd part below over wrapping i32 arithmetic lets
        // ARMv5 use MLA and keep fewer partial sums live at once.

        let a = get(7);
        let b = get(5);
        let c = get(3);
        let d = get(1);
        let t0 = wa(wa(wm(a, -5680), wm(b, 4816)), wa(wm(c, -3218), wm(d, 1131)));
        let t1 = wa(wa(wm(a, 4816), wm(b, 1132)), wa(wm(c, -5681), wm(d, 3219)));
        let t2 = wa(wa(wm(a, -3218), wm(b, -5681)), wa(wm(c, -1129), wm(d, 4816)));
        let t3 = wa(wa(wm(a, 1131), wm(b, 3219)), wa(wm(c, 4816), wm(d, 5683)));

        (t0, t1, t2, t3)
    } else {
        let mut t0 = get(7);
        let mut t1 = get(5);
        let mut t2 = get(3);
        let mut t3 = get(1);

        let p3 = wa(t0, t2);
        let p4 = wa(t1, t3);
        let p1 = wa(t0, t3);
        let p2 = wa(t1, t2);
        let p5 = wm(wa(p3, p4), 4816);

        t0 = wm(t0, 1223);
        t1 = wm(t1, 8410);
        t2 = wm(t2, 12586);
        t3 = wm(t3, 6149);

        let p1 = wa(p5, wm(p1, -3685));
        let p2 = wa(p5, wm(p2, -10497));
        let p3 = wm(p3, -8034);
        let p4 = wm(p4, -1597);

        t3 = wa(t3, wa(p1, p4));
        t2 = wa(t2, wa(p2, p3));
        t1 = wa(t1, wa(p2, p4));
        t0 = wa(t0, wa(p1, p3));

        (t0, t1, t2, t3)
    };
    [
        wa(x0, t3),
        wa(x1, t2),
        wa(x2, t1),
        wa(x3, t0),
        ws(x3, t0),
        ws(x2, t1),
        ws(x1, t2),
        ws(x0, t3),
    ]
}

// Build whole columns without zeroing or assuming an initialized workspace.
// The reduced 2x2 and 4x4 transforms pad the missing frequencies at compile time.
#[cfg_attr(target_arch = "riscv32", inline(never))]
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
fn idct_square<const N: usize>(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    let columns: [[i32; 8]; N] = core::array::from_fn(|x| {
        if N > 2 && (1..N).all(|row| input[x + row * 8] == 0) {
            let dc = wa(fsh(dequant(input, q, x)), 512) >> 10;
            return [dc; 8];
        }
        transform(
            |y| {
                if y < N { dequant(input, q, 8 * y + x) } else { 0 }
            },
            512,
        )
        .map(|v| v >> 10)
    });
    let mut pos = 0;
    for (y, &vertical_dc) in columns[0].iter().enumerate() {
        if (1..N).all(|x| columns[x][y] == 0) {
            let dc = clamp(wa(fsh(vertical_dc), SCALE_BITS) >> 17);
            out[pos..pos + 8].fill(dc);
        } else {
            let dst = &mut out[pos..pos + 8];
            let values = transform(|x| if x < N { columns[x][y] } else { 0 }, SCALE_BITS);
            for i in 0..8 {
                dst[i] = clamp(values[i] >> 17);
            }
        }
        pos += stride;
    }
}

// With no mixed AC terms, all columns except column zero are
// constant across the eight rows. Evaluate those AC terms once.
// The column-zero result enters each horizontal output through
// the same 12-bit shift, after the usual vertical rounding.
#[inline(never)]
fn idct_axes<const N: usize>(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    let vertical = transform(|j| if j < N { dequant(input, q, 8 * j) } else { 0 }, 512);
    let horizontal = transform(
        |j| {
            if j > 0 && j < N {
                wa(fsh(dequant(input, q, j)), 512) >> 10
            } else {
                0
            }
        },
        SCALE_BITS,
    );
    let mut pos = 0;
    for value in vertical {
        let row: &mut [u8; 8] = (&mut out[pos..pos + 8]).try_into().unwrap();
        let base = fsh(value >> 10);
        for i in 0..8 {
            row[i] = clamp(wa(horizontal[i], base) >> 17);
        }
        pos += stride;
    }
}

// coeff[1][1] often rejects textured blocks immediately. On RV32,
// inlining the remaining check makes LLVM scan all 49 terms unconditionally.
#[cfg_attr(target_arch = "riscv32", inline(never))]
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
fn no_mixed_ac<const N: usize>(input: &[i16; 64]) -> bool {
    (1..N).all(|y| input[y * 8 + 1..y * 8 + N].iter().all(|&x| x == 0))
}

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
pub fn idct_int(input: &[i16; 64], q: &[i16; 64], out: &mut [u8], stride: usize) {
    // SAFETY: this module is selected only when the target enables NEON.
    unsafe { neon::idct(input, q, out, stride) }
}

#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
pub fn idct_int(input: &[i16; 64], q: &[i16; 64], out_vector: &mut [u8], stride: usize) {
    if input[9] == 0 && no_mixed_ac::<8>(input) {
        return idct_axes::<8>(input, q, out_vector, stride);
    }

    idct_square::<8>(input, q, out_vector, stride)
}

/// IDCT with nonzero coefficients restricted to the top left 4x4.
pub fn idct4x4(input: &[i16; 64], q: &[i16; 64], out_vector: &mut [u8], stride: usize) {
    if input[2..4] == [0; 2] && input[10..12] == [0; 2] && input[16..20] == [0; 4] && input[24..28] == [0; 4] {
        return idct_square::<2>(input, q, out_vector, stride);
    }

    if input[9] == 0 && no_mixed_ac::<4>(input) {
        return idct_axes::<4>(input, q, out_vector, stride);
    }

    idct_square::<4>(input, q, out_vector, stride)
}

#[inline]
/// Multiply a number by 4096
fn fsh(x: i32) -> i32 {
    x << 12
}

#[inline(always)]
fn clamp_lookup(value: i32) -> u8 {
    static CLIP_LOOKUP: [u8; 32768] = {
        let mut t = [0; 32768];
        let mut i = 0;
        while i < 16384 {
            t[i] = if i > 255 { 255 } else { i as u8 };
            i += 1;
        }
        t
    };
    // Every caller supplies i32>>17, so this is a lossless 15-bit index.
    // Its upper half represents negatives, its lower half nonnegative values.
    CLIP_LOOKUP[(value as usize) & 32767]
}

#[inline(always)]
fn clamp(a: i32) -> u8 {
    if cfg!(any(
        target_arch = "riscv32",
        target_arch = "mips",
        all(target_arch = "arm", not(target_feature = "neon"))
    )) {
        clamp_lookup(a)
    } else {
        a.clamp(0, 255) as u8
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idct_lookup_is_exact_for_every_shift17_result() {
        for v in -16384i32..=16383 {
            assert_eq!(clamp_lookup(v), v.clamp(0, 255) as u8);
        }
    }
    #[test]
    fn quantized_dc_uses_its_quantizer_and_preserves_output_padding() {
        let mut coeff = [0i16; 64];
        coeff[0] = 80;
        let q = [2; 64];
        let mut out = [0x5a; 88];
        idct_int(&coeff, &q, &mut out, 11);
        for row in out.as_chunks::<11>().0 {
            assert_eq!(&row[..8], &[148; 8]);
            assert_eq!(&row[8..], &[0x5a; 3]);
        }
    }
    #[test]
    fn vertical_only_coefficients_make_constant_rows_and_preserve_padding() {
        let mut coeff = [0; 64];
        for (i, v) in [(0, 80), (8, 16), (16, -8), (24, 2)] {
            coeff[i] = v;
        }
        let mut full = [0x5a; 88];
        let mut small = full;
        idct_int(&coeff, &[1; 64], &mut full, 11);
        idct4x4(&coeff, &[1; 64], &mut small, 11);
        assert_eq!(full, small);
        for row in full.as_chunks::<11>().0 {
            assert!(row[..8].iter().all(|&v| v == row[0]));
            assert_eq!(&row[8..], &[0x5a; 3]);
        }
        assert_ne!(full[0], full[77]);
    }
    #[test]
    fn sparse_paths_match_general_transform_with_stride_padding() {
        let q = core::array::from_fn(|i| ((17 * i + 41) % 255 + 1) as i16);
        for size in [2, 4, 8] {
            for sign in [-1, 1] {
                let mut input = [0i16; 64];
                for i in 0..size {
                    input[i] = sign * (i as i16 - 4);
                    input[8 * i] = sign * (2 - i as i16);
                }
                if size == 2 {
                    input[9] = -sign;
                }
                let mut expected = [0x5a; 88];
                let mut actual = expected;
                idct_square::<8>(&input, &q, &mut expected, 11);
                if size == 8 {
                    idct_int(&input, &q, &mut actual, 11);
                } else {
                    idct4x4(&input, &q, &mut actual, 11);
                }
                assert_eq!(expected, actual);
            }
        }
    }

    #[test]
    fn axis_only_blocks_match_both_rounding_steps_at_the_narrow_limit() {
        for mask in 0..256 {
            let mut input = [0; 64];
            for i in 0..8 {
                input[i] = if mask & (1 << i) == 0 { 1024 } else { -1024 };
                if i != 0 {
                    input[8 * i] = if mask & (128 >> i) == 0 { 1023 } else { -1023 };
                }
            }
            let mut expected = [0x5a; 88];
            let mut actual = expected;
            idct_square::<8>(&input, &[1; 64], &mut expected, 11);
            idct_int(&input, &[1; 64], &mut actual, 11);
            assert_eq!(expected, actual, "sign mask {mask}");
        }
    }

    #[test]
    fn one_large_product_in_any_lane_requires_the_wide_transform() {
        // Narrowing 257 * 255 without saturation would turn 65535 into -1.
        let q = [255; 64];
        for i in 0..64 {
            let mut input = [0; 64];
            input[i] = 257;
            let mut expected = [0; 64];
            let mut actual = [0; 64];
            idct_square::<8>(&input, &q, &mut expected, 8);
            idct_int(&input, &q, &mut actual, 8);
            assert_eq!(expected, actual, "coefficient {i}");
        }
    }

    #[test]
    fn full_blocks_match_wide_idct_across_narrowing_threshold() {
        let mut state = 0x9b6b_719fu32;
        for limit in [1, 1024, 1025, 32767] {
            for factor in [1, 255] {
                for sample in 0..128 {
                    let mut input = core::array::from_fn(|_| {
                        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                        (state as i32 % (limit + 1)) as i16
                    });
                    input[sample % 64] = if sample < 64 { limit as i16 } else { -(limit as i16) };
                    if sample == 127 {
                        input[0] = i16::MIN;
                    }
                    let q = [factor; 64];
                    let mut expected = [0x5a; 89];
                    let mut actual = expected;
                    idct_square::<8>(&input, &q, &mut expected[1..], 11);
                    idct_int(&input, &q, &mut actual[1..], 11);
                    assert_eq!(expected, actual);
                }
            }
        }
    }

    #[test]
    fn odd_frequency_basis_preserves_fixed_point_coefficients() {
        for (index, row) in [
            (1, [5683, 4816, 3219, 1131]),
            (3, [4816, -1129, -5681, -3218]),
            (5, [3219, -5681, 1132, 4816]),
            (7, [1131, -3218, 4816, -5680]),
        ] {
            let [a, b, c, d] = row;
            assert_eq!(transform(|x| i32::from(x == index), 0), [a, b, c, d, -d, -c, -b, -a]);
        }
    }
}
