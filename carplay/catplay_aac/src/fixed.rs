//! Fixed-point operations with the truncation rules of the Fraunhofer FDK.

/// Q31 product divided by two. The discarded low word is deliberately not rounded.
#[inline]
pub fn f_mult_div2(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// FDK Q31 multiplication: discard the low word, then shift the result left.
/// This differs by one least-significant bit from `(a * b) >> 31`.
#[inline]
pub fn f_mult(a: i32, b: i32) -> i32 {
    f_mult_div2(a, b).wrapping_shl(1)
}

#[inline]
pub fn f_mult_div2_sgl(a: i32, b: i16) -> i32 {
    #[cfg(all(target_arch = "arm", target_feature = "v5te"))]
    {
        let result;
        // SAFETY: ARMv5TE signed word by low halfword, discarding 16 bits.
        unsafe {
            core::arch::asm!("smulwb {result}, {a}, {b}", result=out(reg)result,
                a=in(reg)a, b=in(reg)i32::from(b), options(pure,nomem,nostack,preserves_flags));
        }
        result
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
    {
        f_mult_div2(a, i32::from(b) << 16)
    }
}

#[inline]
pub fn f_mult_sgl(a: i32, b: i16) -> i32 {
    f_mult_div2_sgl(a, b).wrapping_shl(1)
}

// On RV32 without Zbb LLVM expands ctlz into bit propagation followed
// by software popcount. As in CatPlay CABAC, use a byte table. Here
// the inputs cover all 32 bits, so first select the highest occupied byte.
#[inline]
pub(crate) const fn clz(value: u32) -> u32 {
    #[cfg(all(target_arch = "riscv32", not(target_feature = "zbb")))]
    {
        byte_clz(value)
    }
    #[cfg(not(all(target_arch = "riscv32", not(target_feature = "zbb"))))]
    {
        value.leading_zeros()
    }
}

#[cfg(any(test, all(target_arch = "riscv32", not(target_feature = "zbb"))))]
#[inline]
const fn byte_clz(value: u32) -> u32 {
    const ZEROS: [u8; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            table[i] = (i as u8).leading_zeros() as u8;
            i += 1;
        }
        table
    };
    let hi = if value > 0xffff { 16 } else { 0 };
    let word = value >> hi;
    let lo = if word > 0xff { 8 } else { 0 };
    24 - hi - lo + ZEROS[(word >> lo) as u8 as usize] as u32
}

#[test]
fn byte_clz_matches_intrinsic() {
    for shift in 0..=24 {
        for byte in 0u32..256 {
            let value = byte << shift;
            assert_eq!(byte_clz(value), value.leading_zeros());
            let filled = value | ((1 << shift) - 1);
            assert_eq!(byte_clz(filled), filled.leading_zeros());
        }
    }
}

/// Number of redundant sign bits, excluding the sign bit itself. FDK defines
/// the special case zero as zero, rather than as thirty-one.
#[inline]
pub const fn count_leading_bits(value: i32) -> i32 {
    if value == 0 {
        0
    } else {
        clz((if value < 0 { !value } else { value }) as u32) as i32 - 1
    }
}

/// Arithmetic power-of-two scaling without saturation, as in FDK `scaleValue`.
#[inline]
pub const fn scale_value(value: i32, shift: i32) -> i32 {
    if shift >= 0 {
        value.wrapping_shl(if shift > 31 { 31 } else { shift as u32 })
    } else {
        value >> if shift < -31 { 31 } else { (-shift) as u32 }
    }
}

#[inline]
pub const fn scale_value_saturating(value: i32, shift: i32) -> i32 {
    // Keep ctlz visible so LLVM can fold comparisons for constant shifts.
    let headroom = (value ^ (value >> 31)).leading_zeros() as i32;
    let scaled = if shift < 0 {
        if 32 - headroom <= -shift { 0 } else { value >> (-shift as u32) }
    } else if headroom <= shift {
        if value > 0 { i32::MAX } else { i32::MIN + 1 }
    } else {
        value.wrapping_shl(shift as u32)
    };
    if scaled == i32::MIN { i32::MIN + 1 } else { scaled }
}

/// FDK saturating addition deliberately removes the low bit of each operand.
#[inline]
pub const fn add_saturating(a: i32, b: i32) -> i32 {
    let sum = (a >> 1) + (b >> 1);
    let clamped = if sum > i32::MAX >> 1 {
        i32::MAX >> 1
    } else if sum < i32::MIN >> 1 {
        i32::MIN >> 1
    } else {
        sum
    };
    clamped.wrapping_shl(1)
}

#[inline]
pub const fn q31_to_q15(value: i32) -> i16 {
    let rounded = ((value as i64 >> 15) + 1) >> 1;
    if rounded > i16::MAX as i64 { i16::MAX } else { rounded as i16 }
}

// FDK uses narrow coefficient tables on these platforms. MIPS deliberately keeps
// Q31 tables; this is a target property, not an optional Cargo feature.
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "riscv64"
))]
pub(crate) type Coef = i16;
#[cfg(not(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "arm",
    target_arch = "riscv32",
    target_arch = "riscv64"
)))]
pub(crate) type Coef = i32;

#[inline]
pub(crate) const fn coef(value: u32) -> Coef {
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    ))]
    {
        q31_to_q15(value as i32)
    }
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    )))]
    {
        value as i32
    }
}

#[inline]
pub(crate) fn mul_coef_div2(a: i32, b: Coef) -> i32 {
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    ))]
    {
        f_mult_div2_sgl(a, b)
    }
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    )))]
    {
        f_mult_div2(a, b)
    }
}

#[inline]
pub(crate) fn mul_coef(a: i32, b: Coef) -> i32 {
    mul_coef_div2(a, b).wrapping_shl(1)
}

#[inline]
pub(crate) fn mul_coefs_div2(a: Coef, b: Coef) -> i32 {
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    ))]
    {
        a as i32 * b as i32
    }
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    )))]
    {
        f_mult_div2(a, b)
    }
}

#[inline]
pub(crate) fn mul_pcm_coef_div2(a: i16, b: Coef) -> i32 {
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    ))]
    {
        a as i32 * b as i32
    }
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "riscv32",
        target_arch = "riscv64"
    )))]
    {
        f_mult_div2_sgl(b, a)
    }
}

#[inline]
pub(crate) fn complex_mul_div2(a: i32, b: i32, w: [Coef; 2]) -> (i32, i32) {
    #[cfg(target_arch = "mips")]
    {
        let real;
        let imag;
        // SAFETY: four base MIPS32 multiply/accumulate operations, no DSP ASE.
        // Rust cannot list HI/LO clobbers, so preserve both once around the
        // complete complex product. All general registers are declared early
        // outputs; no register may alias a still-live input. Full 64-bit sums
        // preserve the original MIPS FDK rounding before extraction of HI.
        unsafe {
            core::arch::asm!(
                ".set push", ".set noreorder", ".set noat",
                "mfhi {saved_hi}", "mflo {saved_lo}",
                "mult {a}, {wr}", "msub {b}, {wi}", "mfhi {real}",
                "mult {a}, {wi}", "madd {b}, {wr}", "mfhi {imag}",
                "mthi {saved_hi}", "mtlo {saved_lo}", ".set pop",
                a=in(reg)a,b=in(reg)b,wr=in(reg)w[0],wi=in(reg)w[1],
                real=out(reg)real,imag=out(reg)imag,saved_hi=out(reg)_,saved_lo=out(reg)_,
                options(pure,nomem,nostack),
            );
        }
        (real, imag)
    }
    #[cfg(not(target_arch = "mips"))]
    (
        mul_coef_div2(a, w[0]).wrapping_sub(mul_coef_div2(b, w[1])),
        mul_coef_div2(a, w[1]).wrapping_add(mul_coef_div2(b, w[0])),
    )
}

#[inline]
pub(crate) fn complex_mul(a: i32, b: i32, w: [Coef; 2]) -> (i32, i32) {
    #[cfg(target_arch = "mips")]
    {
        let (r, i) = complex_mul_div2(a, b, w);
        (r.wrapping_shl(1), i.wrapping_shl(1))
    }
    #[cfg(not(target_arch = "mips"))]
    (
        mul_coef(a, w[0]).wrapping_sub(mul_coef(b, w[1])),
        mul_coef(a, w[1]).wrapping_add(mul_coef(b, w[0])),
    )
}

/// Apply one Q31 gain with FDK's discard-low-word rule. ARM NEON processes
/// four samples at a time using widening products, preserving even low bits.
pub fn multiply_gain(values: &mut [i32], gain: i32) {
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    {
        let blocks = values.len() / 4;
        if blocks != 0 {
            // SAFETY: every iteration reads/writes four aligned i32 elements
            // within this exclusively borrowed slice. Widening products avoid
            // the MIN*MIN saturation difference of VQDMULH. All SIMD/general
            // registers and condition-code effects are declared.
            unsafe {
                core::arch::asm!(
                    "vdup.32 q1, {gain}",
                    "2:",
                    "vld1.32 {{d0, d1}}, [{pointer}]",
                    "vmull.s32 q2, d0, d2",
                    "vmull.s32 q3, d1, d3",
                    "vshrn.i64 d0, q2, #32",
                    "vshrn.i64 d1, q3, #32",
                    "vshl.i32 q0, q0, #1",
                    "vst1.32 {{d0, d1}}, [{pointer}]!",
                    "subs {count}, {count}, #1", "bne 2b",
                    gain=in(reg)gain,pointer=inout(reg)values.as_mut_ptr()=>_,count=inout(reg)blocks=>_,
                    out("q0")_,out("q1")_,out("q2")_,out("q3")_,options(nostack),
                );
            }
        }
        for value in &mut values[blocks * 4..] {
            *value = f_mult(*value, gain);
        }
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
    for value in values {
        *value = f_mult(*value, gain);
    }
}
