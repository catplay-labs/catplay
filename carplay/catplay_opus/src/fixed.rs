//! Fixed-point operations used by CELT, with explicit wrapping semantics.
//!
//! The `*_fast` and `*_split` 32-by-32 operations are deliberately separate:
//! libopus' `OPUS_FAST_INT64=0` Q31/Q32/P31 formulas do not always give the
//! same low bits as an exact 64-bit multiplication. Generic builds select the
//! family from `celt/arch.h` without `OPUS_ARM_INLINE_*` overrides.
//! ARM targets with the `v5te` feature use the ARM overrides for
//! truncated high-word multiplication in Q15 and exact Q31.

/// Whether the default operations follow libopus' fast-64-bit arithmetic.
pub const FAST_INT64: bool = cfg!(any(target_pointer_width = "64", target_arch = "x86_64", target_arch = "mips"));

/// Wrapping left shift. Panics if `shift` is not in `0..32`.
#[inline]
pub const fn shl32(a: i32, shift: u32) -> i32 {
    assert!(shift < 32);
    a.wrapping_shl(shift)
}

/// Arithmetic right shift. Panics if `shift` is not in `0..32`.
#[inline]
pub const fn shr32(a: i32, shift: u32) -> i32 {
    assert!(shift < 32);
    a >> shift
}

/// Round by adding half a unit, then arithmetic-shift; the addition wraps.
///
/// This follows `PSHR32_ovflw`, including negative half-way values rounding
/// toward positive infinity. Panics unless `shift` is in 0..=30: the original
/// C bias expression has a signed left shift outside its valid range at 31.
#[inline]
pub const fn pshr32(a: i32, shift: u32) -> i32 {
    assert!(shift < 31);
    let bias = if shift == 0 { 0 } else { 1i32 << (shift - 1) };
    a.wrapping_add(bias) >> shift
}

/// Arithmetic right shift for positive counts, wrapping left shift otherwise.
/// `shift` must be between -31 and 31 inclusive.
#[inline]
pub const fn vshr32(a: i32, shift: i32) -> i32 {
    assert!(shift > -32 && shift < 32);
    if shift > 0 { a >> shift } else { a.wrapping_shl((-shift) as u32) }
}

#[inline]
pub const fn saturate16(a: i32) -> i16 {
    if a > i16::MAX as i32 {
        i16::MAX
    } else if a < i16::MIN as i32 {
        i16::MIN
    } else {
        a as i16
    }
}

#[inline]
pub const fn mul16_16(a: i16, b: i16) -> i32 {
    a as i32 * b as i32
}
#[inline]
pub const fn mac16_16(acc: i32, a: i16, b: i16) -> i32 {
    acc.wrapping_add(mul16_16(a, b))
}
#[inline]
pub const fn mul16_16_q15(a: i16, b: i16) -> i32 {
    mul16_16(a, b) >> 15
}
#[inline]
pub const fn mul16_16_p15(a: i16, b: i16) -> i32 {
    mul16_16(a, b).wrapping_add(16384) >> 15
}

/// Signed 32-by-low-16 product, shifted right 16 with arithmetic rounding.
#[inline]
pub(crate) fn smulwb(a: i32, b: i32) -> i32 {
    #[cfg(all(target_arch = "arm", target_feature = "v5te"))]
    {
        let result;
        // SAFETY: The v5te target feature guarantees ARM DSP support.
        // Separate output prevents forbidden Rd/Rm aliasing on ARMv5TE.
        unsafe {
            core::arch::asm!("smulwb {result}, {a}, {b}",
                result = out(reg) result, a = in(reg) a, b = in(reg) b,
                options(pure, nomem, nostack, preserves_flags));
        }
        result
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
    mul16_32_q16(b as i16, a)
}

// These operations have identical values in both arithmetic families. Select
// a canonical signed high-word product on every architecture.
#[inline]
pub const fn mul16_32_q16(a: i16, b: i32) -> i32 {
    // Exact Q16 in either arithmetic profile. Expose a signed high-word product
    // so targets can select MULH/SMULL-high instead of combining product halves.
    (((a as i32).wrapping_shl(16) as i64 * b as i64) >> 32) as i32
}

#[inline]
pub const fn mul16_32_p16(a: i16, b: i32) -> i32 {
    if FAST_INT64 {
        ((a as i64 * b as i64 + 32768) >> 16) as i32
    } else {
        (a as i32 * (b >> 16)).wrapping_add((a as i32 * (b as u16 as i32)).wrapping_add(32768) >> 16)
    }
}
#[inline]
pub const fn mul16_32_q15(a: i16, b: i32) -> i32 {
    if cfg!(all(target_arch = "arm", target_feature = "v5te")) {
        // fixed_armv5e.h: SMULWB then SHL32 by one intentionally drops
        // the low Q15 bit. This is not the ARM MAC16_32_Q15 operation.
        mul16_32_q16(a, b).wrapping_shl(1)
    } else if FAST_INT64 {
        ((a as i64 * b as i64) >> 15) as i32
    } else {
        (a as i32 * (b >> 16))
            .wrapping_shl(1)
            .wrapping_add((a as i32 * (b as u16 as i32)) >> 15)
    }
}

#[inline]
pub const fn mul32_32_q16(a: i32, b: i32) -> i32 {
    if FAST_INT64 {
        ((a as i64 * b as i64) >> 16) as i32
    } else {
        let lo = (a as u16 as u32 * b as u16 as u32) >> 16;
        (lo as i32)
            .wrapping_add((a >> 16) * b as u16 as i32)
            .wrapping_add((b >> 16) * a as u16 as i32)
            .wrapping_add(((a >> 16) * (b >> 16)).wrapping_shl(16))
    }
}

#[inline]
pub const fn mul32_32_q31_fast(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 31) as i32
}
#[inline]
pub const fn mul32_32_p31_fast(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64 + (1i64 << 30)) >> 31) as i32
}
#[inline]
pub const fn mul32_32_q32_fast(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 32) as i32
}

#[inline]
pub const fn mul32_32_q31_split(a: i32, b: i32) -> i32 {
    ((a >> 16) * (b >> 16))
        .wrapping_shl(1)
        .wrapping_add(((a >> 16) * b as u16 as i32) >> 15)
        .wrapping_add(((b >> 16) * a as u16 as i32) >> 15)
}
#[inline]
pub const fn mul32_32_p31_split(a: i32, b: i32) -> i32 {
    let low = (a as u16 as u32 * b as u16 as u32) >> 23;
    let cross = 128i32
        .wrapping_add(low as i32)
        .wrapping_add(((a >> 16) * b as u16 as i32) >> 7)
        .wrapping_add(((b >> 16) * a as u16 as i32) >> 7);
    ((a >> 16) * (b >> 16))
        .wrapping_shl(1)
        .wrapping_add(cross >> 8)
}
#[inline]
pub const fn mul32_32_q32_split(a: i32, b: i32) -> i32 {
    ((a >> 16) * (b >> 16))
        .wrapping_add(((a >> 16) * b as u16 as i32) >> 16)
        .wrapping_add(((b >> 16) * a as u16 as i32) >> 16)
}

#[inline]
pub const fn mul32_32_q31(a: i32, b: i32) -> i32 {
    // fixed_armv4.h, also included by fixed_armv5e.h, overrides the
    // generic 32-bit split Q31 formula with the exact 64-bit product.
    if FAST_INT64 || cfg!(all(target_arch = "arm", target_feature = "v5te")) {
        mul32_32_q31_fast(a, b)
    } else {
        mul32_32_q31_split(a, b)
    }
}
#[inline]
pub const fn mul32_32_p31(a: i32, b: i32) -> i32 {
    if FAST_INT64 {
        mul32_32_p31_fast(a, b)
    } else {
        mul32_32_p31_split(a, b)
    }
}
#[inline]
pub const fn mul32_32_q32(a: i32, b: i32) -> i32 {
    if FAST_INT64 {
        mul32_32_q32_fast(a, b)
    } else {
        mul32_32_q32_split(a, b)
    }
}

/// Exact signed high word, distinct from upstream's approximate split Q32.
#[inline]
pub fn mul32_high(a: i32, b: i32) -> i32 {
    #[cfg(all(target_arch = "riscv32", target_feature = "m"))]
    {
        let out: i32;
        // SAFETY: MULH uses only declared registers; the target enables M.
        unsafe {
            core::arch::asm!(
                "mulh {out}, {a}, {b}",
                out = lateout(reg) out, a = in(reg) a, b = in(reg) b,
                options(pure, nomem, nostack),
            );
        }
        out
    }
    #[cfg(not(all(target_arch = "riscv32", target_feature = "m")))]
    {
        mul32_32_q32_fast(a, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_and_overflow_contracts() {
        assert_eq!(i32::MAX.wrapping_add(1), i32::MIN);
        assert_eq!(i32::MIN.wrapping_sub(1), i32::MAX);
        assert_eq!(i32::MIN.wrapping_neg(), i32::MIN);
        assert_eq!(pshr32(-3, 1), -1);
        assert_eq!(pshr32(-1, 1), 0);
        assert_eq!(pshr32(i32::MAX, 1), i32::MIN >> 1);
        assert_eq!(vshr32(-1, -31), i32::MIN);
        assert_eq!(saturate16(-40000), i16::MIN);
        assert_eq!(saturate16(40000), i16::MAX);
        assert_eq!(mul16_32_q15(i16::MIN, i32::MIN), i32::MIN);
    }

    #[test]
    fn selected_q15_and_q31_profile_boundaries() {
        let arm = cfg!(all(target_arch = "arm", target_feature = "v5te"));
        assert_eq!(mul16_32_q15(1, 32768), if arm { 0 } else { 1 });
        assert_eq!(mul16_32_q15(-1, 1), if arm { -2 } else { -1 });
        assert_eq!(mul16_32_q15(i16::MIN, i32::MIN), i32::MIN);
        assert_eq!(mul32_32_q31(-1, -1), if arm || FAST_INT64 { 0 } else { -2 });
        assert_eq!(mul32_32_q31(i32::MIN, i32::MIN), i32::MIN);
    }

    #[test]
    fn split_q32_is_not_exact_mul_high() {
        // Retaining this difference is essential to matching upstream on RV32.
        assert_eq!(mul32_32_q32_fast(-1, -1), 0);
        assert_eq!(mul32_32_q32_split(-1, -1), -1);
        assert_eq!(mul32_high(-1, -1), 0);
    }

    #[test]
    #[should_panic]
    fn oversized_shift_is_rejected() {
        let _ = shl32(1, 32);
    }

    #[test]
    #[should_panic]
    fn signed_c_bias_overflow_is_rejected() {
        let _ = pshr32(1, 31);
    }
}
