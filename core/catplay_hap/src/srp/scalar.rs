//! Scalar Montgomery products for 96 little-endian 32-bit words.
use super::{LIMBS, MODULUS, Uint, finish_square, reduce_once};

const _: () = assert!(LIMBS == 96 && MODULUS.0[0] == u32::MAX && MODULUS.0[1] == u32::MAX);

// The multiplier keeps two carry chains live. ARM926 spills at wider unrolls.
const MUL_BLOCK: usize = if cfg!(target_arch = "arm") { 2 } else { 8 };
const SQUARE_BLOCK: usize = if cfg!(target_arch = "arm") { 4 } else { 8 };

// N starts with two all-one words. For q = the low word of the accumulator,
// q + q*(2^64-1) = q*2^64. Word 1 stays intact and word 2 receives carry q.
// Keep full blocks and the fixed tail separate. Passing a closure here
// costs four extra stack accesses per full block on MIPS32.
macro_rules! remaining_words {
    ($block:ident, $j:ident, $step:block) => {{
        for block in 0..(LIMBS - 2) / $block {
            for k in 0..$block {
                let $j = 2 + block * $block + k;
                $step
            }
        }
        for $j in LIMBS - (LIMBS - 2) % $block..LIMBS $step
    }};
}

/// Fused multiplication and reduction for R=2^3072. Each iteration
/// T=(T+a*b_i+q*N)/2^32 stays below a+N. Keep the extra word until subtraction.
pub(super) fn montgomery_mul(a: &Uint, b: &Uint) -> Uint {
    let mut t = [0u32; LIMBS + 1];
    for &bi in &b.0 {
        let (q, mut carry_a) = bi.carrying_mul_add(a.0[0], 0, t[0]);
        let mut carry_n = q;
        (t[0], carry_a) = bi.carrying_mul_add(a.0[1], carry_a, t[1]);
        remaining_words!(MUL_BLOCK, j, {
            let (s, next_a) = bi.carrying_mul_add(a.0[j], carry_a, t[j]);
            carry_a = next_a;
            (t[j - 1], carry_n) = q.carrying_mul_add(MODULUS.0[j], carry_n, s);
        });
        let tail = u64::from(t[LIMBS]) + u64::from(carry_a) + u64::from(carry_n);
        t[LIMBS - 1] = tail as u32;
        t[LIMBS] = (tail >> 32) as u32;
    }
    let mut out = Uint(t[..LIMBS].try_into().unwrap());
    reduce_once(&mut out.0, t[LIMBS]);
    out
}

pub(super) fn montgomery_square(a: &Uint) -> Uint {
    let mut t = [0u32; LIMBS * 2];
    for i in 0..LIMBS - 1 {
        let ai = a.0[i];
        let mut carry = 0;
        // Advance the two pointers together to limit register pressure.
        let mut source = &a.0[i + 1..];
        let mut dest = &mut t[2 * i + 1..i + LIMBS];
        while source.len() >= SQUARE_BLOCK {
            let (src, source_rest) = source.split_at(SQUARE_BLOCK);
            let (dst, dest_rest) = dest.split_at_mut(SQUARE_BLOCK);
            for j in 0..SQUARE_BLOCK {
                (dst[j], carry) = ai.carrying_mul_add(src[j], carry, dst[j]);
            }
            source = source_rest;
            dest = dest_rest;
        }
        for (&src, dst) in source.iter().zip(dest) {
            (*dst, carry) = ai.carrying_mul_add(src, carry, *dst);
        }
        t[i + LIMBS] = carry;
    }
    finish_square(&mut t, a);

    let mut high = false;
    for i in 0..LIMBS {
        let q = t[i];
        let mut carry = q;
        remaining_words!(SQUARE_BLOCK, j, {
            (t[i + j], carry) = q.carrying_mul_add(MODULUS.0[j], carry, t[i + j]);
        });
        (t[i + LIMBS], high) = t[i + LIMBS].carrying_add(carry, high);
    }
    let words: &mut [u32; LIMBS] = (&mut t[LIMBS..]).try_into().unwrap();
    reduce_once(words, u32::from(high));
    Uint(*words)
}
