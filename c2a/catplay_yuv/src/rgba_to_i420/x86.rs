//! Fused AVX2 conversion of two rows. Inputs and outputs may be unaligned.
use super::{ConversionError, I420Mut, convert_pairs, scalar};
use core::arch::x86_64::*;

pub(super) fn convert(src: &[u8], stride: usize, dst: I420Mut<'_>) -> Result<(), ConversionError> {
    if !is_x86_feature_detected!("avx2") {
        return super::packed::convert(src, stride, dst);
    }

    convert_pairs(src, stride, dst, |top, bottom, y0, y1, u, v| {
        // SAFETY: the AVX2 check dominates every invocation of this closure.
        unsafe { pair(top, bottom, y0, y1, u, v) }
    })
}

#[target_feature(enable = "avx2")]
fn pair(top: &[u8], bottom: &[u8], y0: &mut [u8], y1: &mut [u8], u: &mut [u8], v: &mut [u8]) {
    // AVX2 horizontal adds and packs operate within 128-bit lanes.
    let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let adjacent = _mm256_setr_epi8(
        0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15, 0, 4, 1, 5, 2, 6, 3, 7, 8, 12, 9, 13, 10, 14, 11, 15,
    );

    // maddubs takes unsigned coefficients and signed samples for Y. Center
    // RGBA on zero and compensate in the bias. 195 * 128 fits signed i16.
    let y_coeff = _mm256_set1_epi32(i32::from_le_bytes([66, 129, 25, 0]));
    let luma = |a, b| {
        let center = _mm256_set1_epi8(i8::MIN);
        let bias = _mm256_set1_epi16(0x1080 + 128 * (66 + 129 + 25));
        let p = _mm256_maddubs_epi16(y_coeff, _mm256_xor_si256(a, center));
        let q = _mm256_maddubs_epi16(y_coeff, _mm256_xor_si256(b, center));
        _mm256_srli_epi16::<8>(_mm256_add_epi16(bias, _mm256_hadd_epi16(p, q)))
    };

    // Sum adjacent pixels, then both rows. Round just once per 2x2 group.
    let mean = |a, b| {
        let ones = _mm256_set1_epi8(1);
        let p = _mm256_maddubs_epi16(_mm256_shuffle_epi8(a, adjacent), ones);
        let q = _mm256_maddubs_epi16(_mm256_shuffle_epi8(b, adjacent), ones);
        let sum = _mm256_add_epi16(p, q);
        _mm256_srli_epi16::<2>(_mm256_add_epi16(sum, _mm256_set1_epi16(2)))
    };

    // Unsigned samples and signed, negated chroma coefficients. Each term
    // pair and full dot product fit i16 (absolute maximum 112 * 255).
    let u_coeff = _mm256_set1_epi32(i32::from_le_bytes([38, 74, -112i8 as u8, 0]));
    let v_coeff = _mm256_set1_epi32(i32::from_le_bytes([-112i8 as u8, 94, 18, 0]));
    let chroma = |a, b, coefficients| {
        let p = _mm256_maddubs_epi16(a, coefficients);
        let q = _mm256_maddubs_epi16(b, coefficients);
        let biased = _mm256_sub_epi16(_mm256_set1_epi16(i16::MIN), _mm256_hadd_epi16(p, q));
        _mm256_srli_epi16::<8>(biased)
    };

    let blocks = top.len() / 128;
    let (a, top) = top.split_at(128 * blocks);
    let (b, bottom) = bottom.split_at(128 * blocks);
    let (y, y0) = y0.split_at_mut(32 * blocks);
    let (z, y1) = y1.split_at_mut(32 * blocks);
    let (cb, u) = u.split_at_mut(16 * blocks);
    let (cr, v) = v.split_at_mut(16 * blocks);

    let input = a.as_chunks::<128>().0.iter().zip(b.as_chunks::<128>().0);
    let lumas = y
        .as_chunks_mut::<32>()
        .0
        .iter_mut()
        .zip(z.as_chunks_mut::<32>().0);
    let chromas = cb
        .as_chunks_mut::<16>()
        .0
        .iter_mut()
        .zip(cr.as_chunks_mut::<16>().0);
    for (((a, b), (y, z)), (cb, cr)) in input.zip(lumas).zip(chromas) {
        // SAFETY: by-value bitcasts of initialized byte arrays. No pointer
        // casts or assumptions about alignment, all SIMD bit patterns valid.
        let load = |row: &[u8; 128]| unsafe { core::mem::transmute::<[u8; 128], [__m256i; 4]>(*row) };
        let (a, b) = (load(a), load(b));

        // Consume each half of both rows together to limit register pressure.
        let yt0 = luma(a[0], a[1]);
        let yb0 = luma(b[0], b[1]);
        let lo = _mm256_packus_epi16(mean(a[0], b[0]), mean(a[1], b[1]));
        let hi = _mm256_packus_epi16(mean(a[2], b[2]), mean(a[3], b[3]));
        let yt1 = luma(a[2], a[3]);
        let yb1 = luma(b[2], b[3]);
        let luma_top = _mm256_permutevar8x32_epi32(_mm256_packus_epi16(yt0, yt1), order);
        let luma_bottom = _mm256_permutevar8x32_epi32(_mm256_packus_epi16(yb0, yb1), order);
        let uv = _mm256_packus_epi16(chroma(lo, hi, u_coeff), chroma(lo, hi, v_coeff));
        // Reassemble the two chroma rows in pixel order across 128-bit lanes.
        let lower = _mm256_castsi256_si128(uv);
        let upper = _mm256_extracti128_si256::<1>(uv);

        let u_bytes = _mm_unpacklo_epi16(lower, upper);
        let v_bytes = _mm_unpackhi_epi16(lower, upper);
        // SAFETY: integer vectors have the same size as their byte arrays.
        unsafe {
            *y = core::mem::transmute::<__m256i, [u8; 32]>(luma_top);
            *z = core::mem::transmute::<__m256i, [u8; 32]>(luma_bottom);
            *cb = core::mem::transmute::<__m128i, [u8; 16]>(u_bytes);
            *cr = core::mem::transmute::<__m128i, [u8; 16]>(v_bytes);
        }
    }
    if !top.is_empty() {
        scalar::rows(top, bottom, y0, y1, u, v);
    }
}
