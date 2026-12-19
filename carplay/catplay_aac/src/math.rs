//! FDK fixed-point logarithm, exponent and division approximations.
use crate::fixed::*;

const LD: [Coef; 10] = [
    coef(0x80000000),
    coef(0xc0000000),
    coef(0xd5555555),
    coef(0xe0000000),
    coef(0xe6666666),
    coef(0xeaaaaaab),
    coef(0xedb6db6e),
    coef(0xf0000000),
    coef(0xf1c71c72),
    coef(0xf3333333),
];
const POW: [Coef; 8] = [
    coef(0x58b90bfc),
    coef(0x1ebfbe00),
    coef(0x071ac236),
    coef(0x013b2ab7),
    coef(0x002bb100),
    coef(0x00050c24),
    coef(0x00007ff3),
    coef(0x00000b16),
];

/// Base-two logarithm with normalized mantissa and explicit exponent.
pub fn log2(mut mantissa: i32, mut exponent: i32) -> (i32, i32) {
    if mantissa <= 0 {
        return (i32::MIN, 31);
    }
    let norm = clz(mantissa as u32) as i32 - 1;
    mantissa = mantissa.wrapping_shl(norm as u32);
    exponent -= norm;
    let result = log_fraction(mantissa);
    if exponent != 0 {
        let e = 32 - count_leading_bits(exponent);
        ((result >> (e - 1)).wrapping_add(exponent.wrapping_shl((31 - e) as u32)), e)
    } else {
        (result, 1)
    }
}

fn log_fraction(mantissa: i32) -> i32 {
    let x = mantissa.wrapping_add(i32::MIN).wrapping_neg();
    let mut p = x;
    let mut result = 0i32;
    for &c in &LD {
        result = result.wrapping_add(mul_coef_div2(p, c));
        p = f_mult(p, x);
    }
    result.wrapping_add(f_mult_div2(result, 0x71547653))
}

/// Log2 in Q25, corresponding to FDK `CalcLdData`: the implicit exponent is 6.
pub fn calc_ld_data(value: i32) -> i32 {
    if value <= 0 {
        i32::MIN
    } else {
        // For zero input exponent, the normalized exponent is -30..=0.
        // log2 therefore returns e <= 6. Both shifts of the fractional
        // part are right shifts and the integer part is exact in Q25.
        let norm = clz(value as u32) - 1;
        (log_fraction(value << norm) >> 5) - ((norm as i32) << 25)
    }
}

/// 2 raised to a Q31 mantissa with an explicit binary exponent. Returns a Q31
/// mantissa and an exponent. Valid exponent input range is -31 through 30.
pub fn power2(mantissa: i32, exponent: i32) -> (i32, i32) {
    let (mut integer, mut frac) = if exponent > 0 {
        let bits = 31 - exponent;
        let integer = mantissa >> bits;
        (
            integer,
            mantissa
                .wrapping_sub(integer.wrapping_shl(bits as u32))
                .wrapping_shl(exponent as u32),
        )
    } else {
        (0, mantissa >> (-exponent).min(31))
    };
    if frac > 0x40000000 {
        integer += 1;
        frac = frac.wrapping_add(i32::MIN);
    }
    if frac < -0x40000000 {
        integer -= 1;
        frac = i32::MIN.wrapping_sub(frac).wrapping_neg();
    }
    let mut result = 0x40000000i32;
    let mut p = frac;
    let precision = if core::mem::size_of::<Coef>() == 2 { 5 } else { 8 };
    for &c in &POW[..precision] {
        result = result.wrapping_add(mul_coef_div2(p, c));
        p = f_mult(p, frac);
    }
    (result, integer + 1)
}

pub fn power2_value(mantissa: i32, exponent: i32) -> i32 {
    let (m, e) = power2(mantissa, exponent);
    scale_value(m, e.clamp(-31, 31))
}

/// Restoring fractional division, with the original selectable precision.
pub fn schur_div(num: i32, den: i32, precision: u32) -> i32 {
    debug_assert!(num >= 0 && den > 0 && num <= den && (2..=31).contains(&precision));
    let (mut n, d) = (num >> 1, den >> 1);
    let mut result = 0i32;
    if n != 0 {
        for _ in 1..precision {
            result = result.wrapping_shl(1);
            n = n.wrapping_shl(1);
            if n >= d {
                n -= d;
                result += 1;
            }
        }
    }
    result.wrapping_shl(32 - precision)
}

pub fn div_norm(num: i32, den: i32) -> (i32, i32) {
    debug_assert!(num >= 0 && den > 0);
    if num == 0 {
        return (0, 0);
    }
    let n = count_leading_bits(num);
    let d = count_leading_bits(den);
    (
        schur_div(num.wrapping_shl(n as u32) >> 1, den.wrapping_shl(d as u32), 16),
        1 - n + d,
    )
}

/// Fractional base raised to a fractional exponent, with explicit scale factors.
pub fn power(base: i32, base_e: i32, exponent: i32, exponent_e: i32) -> (i32, i32) {
    if base <= 0 {
        return (0, 0);
    }
    let (log, log_e) = log2(base, base_e);
    let leading = count_leading_bits(exponent.wrapping_abs());
    power2(f_mult(log, exponent.wrapping_shl(leading as u32)), exponent_e - leading + log_e)
}

/// FDK arctangent approximation. Input is Q25; output is Q30 radians.
pub fn atan(value: i32) -> i32 {
    let sign = value < 0;
    let mut x = value.wrapping_abs();
    let result = if x < 0x02000000 {
        x = x.wrapping_shl(6);
        let x2 = f_mult(x, x);
        let mut t = (0x128ec940i32 >> 1).wrapping_add(f_mult_div2(x2, 0xfb1a7a4au32 as i32));
        t = ((0xd6f8c3c0u32 as i32) >> 2).wrapping_add(f_mult_div2(x2, t));
        t = (0x7fe39b00i32 >> 3).wrapping_add(f_mult_div2(x2, t));
        f_mult(x, t.wrapping_shl(2))
    } else if x < 0x028f5c29 {
        let d = (x - 0x02000000).wrapping_shl(5);
        (0x6487ed34i32 >> 1)
            .wrapping_add(d >> 1)
            .wrapping_sub(f_mult_div2(d, d))
    } else {
        let den = f_mult_div2(x, x).wrapping_add(0x00013000);
        let (m, e) = div_norm(x, den);
        0x6487ef00i32.wrapping_sub(scale_value(m, e - 8))
    };
    if sign { result.wrapping_neg() } else { result }
}

/// FDK reciprocal square root. Input is a nonnegative Q31 value; output is
/// a normalized Q31 mantissa and its binary exponent. Zero maps to (MAX,16).
pub fn inv_sqrt_norm2(value: i32) -> (i32, i32) {
    if value == 0 {
        return (i32::MAX, 16);
    }
    debug_assert!(value > 0);
    let mut exponent = clz(value as u32) as i32 - 1;
    let normalized = value << exponent;
    exponent += 2;
    let index = ((normalized >> 23) & 127) as usize;
    let mut fraction = (normalized & 0x7fffff) << 8;
    let mut difference = crate::decoder_tables::INV_SQRT[index + 1] - crate::decoder_tables::INV_SQRT[index];
    let mut result = crate::decoder_tables::INV_SQRT[index].wrapping_add(f_mult(difference, fraction));
    if fraction != 0 {
        fraction = f_mult(fraction, 0x80000000u32.wrapping_sub(fraction as u32) as i32);
        difference -= crate::decoder_tables::INV_SQRT[index + 2] - crate::decoder_tables::INV_SQRT[index + 1];
        result = result.wrapping_add(f_mult_div2(fraction, difference));
    }
    if exponent & 1 != 0 {
        result = f_mult_div2(result, 0x5a827999).wrapping_shl(2);
    }
    (result, exponent >> 1)
}

/// FDK square root of a nonnegative Q31 value, returned in Q31.
pub fn sqrt_fixed(value: i32) -> i32 {
    if value <= 0 {
        return 0;
    }
    let (mantissa, exponent) = inv_sqrt_norm2(value);
    f_mult_div2(value.wrapping_shl((exponent - 1) as u32), mantissa).wrapping_shl(2)
}

#[test]
fn q25_matches_explicit_exponent() {
    for shift in 0..31 {
        for mantissa in 0..1024 {
            let value = (0x4000_0000 | (mantissa << 20) | 0xfffff) >> shift;
            let (m, e) = log2(value, 0);
            assert_eq!(calc_ld_data(value), scale_value(m, e - 6));
        }
    }
    assert_eq!(calc_ld_data(0), i32::MIN);
    assert_eq!(calc_ld_data(-1), i32::MIN);
}
