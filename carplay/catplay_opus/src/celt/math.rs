//! Integer approximations used by the fixed-point CELT codec.
//!
//! These preserve the original polynomial order, intermediate narrowing and
//! rounding. [`crate::fixed`] selects the multiplication profile, including
//! the ARMv5TE overrides for Q15 and Q31 products.

use crate::celt::mul16_32_q15;
use crate::fixed::{mul16_16_p15 as p15, mul16_16_q15 as q15, mul32_32_q31 as q31, pshr32, vshr32};

/// Floor of log2 for a positive integer. Panics when `x <= 0`.
#[inline]
pub const fn ilog2(x: i32) -> i16 {
    assert!(x > 0);
    (31 - x.leading_zeros()) as i16
}

/// Floor of log2, returning zero for zero or negative input, like CELT.
#[inline]
pub const fn zlog2(x: i32) -> i16 {
    if x <= 0 { 0 } else { ilog2(x) }
}

/// Exact floor of the square root, including the extension `isqrt32(0) = 0`.
pub fn isqrt32(mut value: u32) -> u32 {
    if value == 0 {
        return 0;
    }
    let mut root = 0u32;
    let mut shift = (31 - value.leading_zeros()) / 2;
    let mut bit = 1u32 << shift;
    loop {
        let trial = ((root << 1) + bit) << shift;
        if trial <= value {
            root += bit;
            value -= trial;
        }
        if shift == 0 {
            return root;
        }
        bit >>= 1;
        shift -= 1;
    }
}

/// Reciprocal square root: Q16 input in `16384..65536`, Q14 output.
pub fn rsqrt_norm(x: i32) -> i16 {
    assert!((16384..65536).contains(&x));
    let n = (x - 32768) as i16;
    let r = 23557i16.wrapping_add(q15(n, (-13490 + q15(n, 6713)) as i16) as i16);
    let r2 = q15(r, r) as i16;
    let y = (q15(r2, n) as i16)
        .wrapping_add(r2)
        .wrapping_sub(16384)
        .wrapping_shl(1);
    r.wrapping_add(q15(r, q15(y, (q15(y, 12288) - 16384) as i16) as i16) as i16)
}

/// Reciprocal square root: Q31 input in `[0.25, 1)`, Q29 output.
pub fn rsqrt_norm32(x: i32) -> i32 {
    assert!(x >= 1 << 29);
    let r = (rsqrt_norm(x >> 15) as i32) << 15;
    let tmp = q31(x, q31(1073741824, q31(r, r)));
    q31(r, 201326592i32.wrapping_sub(tmp)).wrapping_shl(4)
}

/// Square-root approximation with a QX input and Q(X/2) output.
/// Inputs must be nonnegative; inputs >= 2^30 saturate to 32767.
pub fn sqrt(mut x: i32) -> i32 {
    assert!(x >= 0);
    if x == 0 {
        return 0;
    }
    if x >= 1 << 30 {
        return 32767;
    }
    let k = (ilog2(x) as i32 >> 1) - 7;
    x = vshr32(x, 2 * k);
    let n = (x - 32768) as i16;
    let mut poly = (-1002i16).wrapping_add(q15(n, 336) as i16);
    poly = 1592i16.wrapping_add(q15(n, poly) as i16);
    poly = (-2901i16).wrapping_add(q15(n, poly) as i16);
    poly = 11574i16.wrapping_add(q15(n, poly) as i16);
    vshr32(23171 + q15(n, poly), 7 - k)
}

/// Square-root approximation with QX input and Q(X/2 + 16) output.
/// Inputs must be nonnegative; inputs >= 2^30 saturate to `i32::MAX`.
pub fn sqrt32(x: i32) -> i32 {
    assert!(x >= 0);
    if x == 0 {
        return 0;
    }
    if x >= 1 << 30 {
        return i32::MAX;
    }
    let k = ilog2(x) as i32 >> 1;
    let frac = vshr32(x, 2 * (k - 14) - 1);
    let frac = q31(rsqrt_norm32(frac), frac);
    if k < 12 {
        pshr32(frac, (12 - k) as u32)
    } else {
        frac.wrapping_shl((k - 12) as u32)
    }
}

#[inline]
fn cos_quarter(x: i16) -> i16 {
    let x2 = p15(x, x) as i16;
    let inner = 8277 + p15(-626, x2);
    let inner = -7651 + p15(x2, inner as i16);
    (1 + (32767 - x2 as i32 + p15(x2, inner as i16)).min(32766)) as i16
}

/// Cosine of `(pi/2) * x`, Q15 input and output; periodic for all `i32` inputs.
pub fn cos_norm(mut x: i32) -> i16 {
    x &= 0x1ffff;
    if x > 65536 {
        x = 131072 - x;
    }
    if x & 0x7fff != 0 {
        if x < 32768 {
            cos_quarter(x as i16)
        } else {
            cos_quarter((65536 - x) as i16).wrapping_neg()
        }
    } else if x & 0xffff != 0 {
        0
    } else if x & 0x1ffff != 0 {
        -32767
    } else {
        32767
    }
}

/// Cosine of `(pi/2) * x`, Q30 input in `[-1, 1]`, Q31 output.
pub fn cos_norm32(x: i32) -> i32 {
    assert!((-(1 << 30)..=1 << 30).contains(&x));
    if x == 1 << 30 || x == -(1 << 30) {
        return 0;
    }
    let x2 = q31(x, x);
    let mut poly = (-178761936i32).wrapping_add(q31(x2, 29487206));
    poly = 544710848i32.wrapping_add(q31(x2, poly));
    poly = (-662336704i32).wrapping_add(q31(x2, poly));
    134217720i32.wrapping_add(q31(x2, poly)).wrapping_shl(4)
}

/// Normalized reciprocal of `1 + x` for nonnegative Q15 `x`, Q15 output.
pub fn rcp_norm16(x: i16) -> i16 {
    assert!(x >= 0);
    let mut r = 30840i16.wrapping_add(q15(-15420, x) as i16);
    let residual = (q15(r, x) as i16).wrapping_add(r.wrapping_add(-32768));
    r = r.wrapping_sub(q15(r, residual) as i16);
    let residual = (q15(r, x) as i16).wrapping_add(r.wrapping_add(-32768));
    r.wrapping_sub(1i16.wrapping_add(q15(r, residual) as i16))
}

/// Reciprocal of Q31 input in `[0.5, 1)`, Q30 output.
pub fn rcp_norm32(x: i32) -> i32 {
    assert!(x >= 1 << 30);
    let r = (rcp_norm16(((x >> 15) - 32768) as i16) as i32) << 16;
    r.wrapping_sub(
        q31(q31(r, x).wrapping_sub(1073741824), r)
            .wrapping_shl(1)
            .wrapping_add(1),
    )
}

/// Reciprocal approximation, positive Q15 input, Q16 output.
pub fn rcp(x: i32) -> i32 {
    assert!(x > 0);
    let i = ilog2(x) as i32;
    let r = rcp_norm16((vshr32(x, i - 15) - 32768) as i16);
    vshr32(r as i32, i - 16)
}

/// Fractional division with a positive denominator and Q29 result.
/// As in CELT, callers must choose `a/b` so that intermediates fit the codec's
/// fixed-point range. All arithmetic has deterministic wrapping semantics.
pub fn frac_div32_q29(mut a: i32, mut b: i32) -> i32 {
    assert!(b > 0);
    let shift = ilog2(b) as i32 - 29;
    a = vshr32(a, shift);
    b = vshr32(b, shift);
    let reciprocal = pshr32(rcp(pshr32(b, 16) as i16 as i32), 3) as i16;
    let result = mul16_32_q15(reciprocal, a);
    let rem = pshr32(a, 2).wrapping_sub(q31(result, b));
    result.wrapping_add(mul16_32_q15(reciprocal, rem).wrapping_shl(2))
}

/// Fractional division with a positive denominator and saturating Q31 result.
pub fn frac_div32(a: i32, b: i32) -> i32 {
    let result = frac_div32_q29(a, b);
    if result >= 536870912 {
        i32::MAX
    } else if result <= -536870912 {
        -i32::MAX
    } else {
        result.wrapping_shl(2)
    }
}

/// CELT's scaled division: `a * rcp(b) >> 31`, for a positive `b`.
#[inline]
pub fn div(a: i32, b: i32) -> i32 {
    q31(a, rcp(b))
}

/// Base-2 logarithm, nonnegative Q14 input, Q10 output; zero maps to -32767.
pub fn log2(x: i32) -> i16 {
    assert!(x >= 0);
    if x == 0 {
        return -32767;
    }
    let i = ilog2(x) as i32;
    let n = (vshr32(x, i - 15) - 49152) as i16;
    let mut poly = 2545i16.wrapping_add(q15(n, -1401) as i16);
    poly = (-5217i16).wrapping_add(q15(n, poly) as i16);
    poly = 15746i16.wrapping_add(q15(n, poly) as i16);
    let frac = (-6793i16).wrapping_add(q15(n, poly) as i16);
    (((i - 13) << 10) + (frac as i32 >> 4)) as i16
}

/// Fractional base-2 exponential for Q10 input in `0..=1024`, Q14 output.
pub fn exp2_frac(x: i16) -> i32 {
    assert!((0..=1024).contains(&x));
    let frac = x << 4;
    let poly = 14819i16.wrapping_add(q15(10204, frac) as i16);
    let poly = 22804i16.wrapping_add(q15(frac, poly) as i16);
    16383i16.wrapping_add(q15(frac, poly) as i16) as i32
}

/// Base-2 exponential, Q10 input, Q16 output, including CELT's saturation.
pub fn exp2(x: i16) -> i32 {
    let integer = x as i32 >> 10;
    if integer > 14 {
        return 0x7f000000;
    }
    if integer < -15 {
        return 0;
    }
    let frac = exp2_frac((x as i32 - (integer << 10)) as i16);
    vshr32(frac, -integer - 2)
}

/// Arctangent multiplied by `2/pi`; Q30 input in `[-1, 1]`, Q30 output.
pub fn atan_norm(x: i32) -> i32 {
    assert!((-(1 << 30)..=1 << 30).contains(&x));
    if x == 1 << 30 {
        return 1 << 29;
    }
    if x == -(1 << 30) {
        return -(1 << 29);
    }
    let x_q31 = x.wrapping_shl(1);
    let x2 = q31(x_q31, x);
    let mut poly = q31(x2, -598602432);
    for coefficient in [1583306112i32, -1985085440, 1682636672, -1200579328, 857391616, -715791936] {
        poly = q31(x2, coefficient.wrapping_add(poly));
    }
    q31(1367130551, x.wrapping_add(q31(x_q31, poly)))
}

/// Positive-quadrant atan2 multiplied by `2/pi`, nonnegative inputs, Q30 output.
pub fn atan2p_norm(y: i32, x: i32) -> i32 {
    assert!(x >= 0 && y >= 0);
    if x == 0 && y == 0 {
        0
    } else if y < x {
        atan_norm(frac_div32(y, x) >> 1)
    } else {
        (1 << 30) - atan_norm(frac_div32(x, y) >> 1)
    }
}

/// CELT's legacy atan polynomial, nonnegative Q15 input and Q15 output.
pub fn atan01(x: i16) -> i16 {
    assert!(x >= 0);
    let poly = -11943 + p15(4936, x);
    let poly = -21 + p15(x, poly as i16);
    let poly = 32767 + p15(x, poly as i16);
    p15(x, poly as i16) as i16
}

/// CELT's legacy positive-quadrant atan2 approximation, nonnegative inputs.
pub fn atan2p(y: i16, x: i16) -> i16 {
    assert!(x >= 0 && y >= 0);
    if x == 0 && y == 0 {
        0
    } else if y < x {
        atan01(div((y as i32) << 15, x as i32).min(32767) as i16) >> 1
    } else {
        25736 - (atan01(div((x as i32) << 15, y as i32).min(32767) as i16) >> 1)
    }
}

/// Bit-exact cosine approximation used for bit allocation; input `0..16384`.
pub fn bitexact_cos(x: i16) -> i16 {
    assert!((0..16384).contains(&x));
    let x2 = ((4096 + x as i32 * x as i32) >> 13) as i16;
    let poly = 8277 + p15(-626, x2);
    let poly = -7651 + p15(x2, poly as i16);
    (1 + (32767 - x2 as i32 + p15(x2, poly as i16))) as i16
}

/// Bit-exact log2(sin/cos), Q11 output, positive 15-bit sine/cosine values.
pub fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    assert!((1..=32767).contains(&isin) && (1..=32767).contains(&icos));
    let ls = ilog2(isin) as i32 + 1;
    let lc = ilog2(icos) as i32 + 1;
    let isin = (isin << (15 - ls)) as i16;
    let icos = (icos << (15 - lc)) as i16;
    (ls - lc) * 2048 + p15(isin, (p15(isin, -2597) + 7932) as i16) - p15(icos, (p15(icos, -2597) + 7932) as i16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_sqrt_covers_boundaries() {
        for root in 0u32..=65535 {
            let square = root * root;
            assert_eq!(isqrt32(square), root);
            if square > 0 {
                assert_eq!(isqrt32(square - 1), root - 1);
            }
        }
        assert_eq!(isqrt32(u32::MAX), 65535);
    }

    #[test]
    fn exact_endpoints() {
        assert_eq!(cos_norm(0), 32767);
        assert_eq!(cos_norm(32768), 0);
        assert_eq!(cos_norm(65536), -32767);
        assert_eq!(cos_norm(98304), 0);
        assert_eq!(cos_norm32(1 << 30), 0);
        assert_eq!(atan_norm(-(1 << 30)), -(1 << 29));
        assert_eq!(atan2p_norm(0, 0), 0);
        assert_eq!(log2(0), -32767);
        assert_eq!(sqrt(0), 0);
        assert_eq!(sqrt32(i32::MAX), i32::MAX);
    }
}
