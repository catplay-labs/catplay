//! NEON Montgomery products for the 3072-bit SRP group.
//!
//! 112 radix-2^28 digits give R' = 2^3136. Shifting each input by 32 bits
//! cancels this extra factor. (a << 32) * (b << 32) / R' = a*b / 2^3072.
//! The modulus is unshifted. Each column sums at most 224 products below
//! 2^56 across multiplication and reduction. With the carry below 2^36,
//! each column fits in u64, so only the reduction prefix needs early carries.

use super::{LIMBS, MODULUS, Uint, reduce_once};

const DIGITS: usize = 112;
const MASK: u32 = 0x0fff_ffff;
const _: () = assert!(LIMBS == 96 && MODULUS.0[0] == u32::MAX && MODULUS.0[1] == u32::MAX);

// Slot zero pads the shifted NEON loads. The final digit is also zero
// because even shifted inputs occupy at most 3104 of the 3136 bits.
const MODULUS_28: [u32; DIGITS + 1] = {
    let mut buf = [0; DIGITS + 1];
    let mut i = 0;
    while i < LIMBS {
        let j = i * 32 / 28;
        let low = i * 32 % 28;
        let value = (MODULUS.0[i] as u64) << low;
        buf[1 + j] |= (value as u32) & MASK;
        buf[2 + j] |= (value >> 28) as u32;
        i += 1;
    }
    buf
};

// Seven words map to eight digits. Pad with one zero word at either end.
#[inline(always)]
fn expand(a: &Uint, buf: &mut [u32; DIGITS + 1]) {
    #[inline(always)]
    fn pack(x: &[u32; 7], y: &mut [u32; 8]) {
        y[0] = x[0] & MASK;
        for i in 1..7 {
            y[i] = ((x[i - 1] >> (32 - 4 * i)) | (x[i] << (4 * i))) & MASK;
        }
        y[7] = x[6] >> 4;
    }
    let w = &a.0;
    let out: &mut [[u32; 8]; 14] = buf[1..].as_chunks_mut::<8>().0.try_into().unwrap();
    pack(&[0, w[0], w[1], w[2], w[3], w[4], w[5]], &mut out[0]);
    for (x, y) in w[6..90].as_chunks::<7>().0.iter().zip(&mut out[1..13]) {
        pack(x, y);
    }
    pack(&[w[90], w[91], w[92], w[93], w[94], w[95], 0], &mut out[13]);
}

// Add one eight-digit multiplier times a run of eight-digit blocks.
// For each pair b[2k], b[2k+1], the second vector starts one digit earlier.
// This puts both products in the same pair of output columns. Alternate
// q8..q11 and q12..q15 to retain the upper half across consecutive blocks.
#[inline(never)]
fn add<const SQUARE: bool>(out: &mut [u64], a: &[u32], b: &[u32; 8], blocks: usize) {
    assert!((1..=DIGITS / 8).contains(&blocks) && out.len() >= 8 * blocks + 8 && a.len() > 8 * blocks);
    let base = out.as_mut_ptr();

    // SAFETY: NEON is enabled for this module. The input slices cover
    // eight multiplier digits and two overlapping 8*blocks word streams.
    // The disjoint output covers 8*(blocks+1) u64s, each read before writing.
    // Both paths declare all modified registers. No aligned-load hint is used.
    unsafe {
        core::arch::asm!(
            r"
            @ One digit pair updates four consecutive column pairs.
            .macro mac_pair b, w, x, y, z
                vmlal.u32 \w, d8,  \b[0]
                vmlal.u32 \x, d9,  \b[0]
                vmlal.u32 \y, d10, \b[0]
                vmlal.u32 \z, d11, \b[0]
                vmlal.u32 \w, d12, \b[1]
                vmlal.u32 \x, d13, \b[1]
                vmlal.u32 \y, d14, \b[1]
                vmlal.u32 \z, d15, \b[1]
            .endm
            .macro load_rows
                vld1.32 {{d8-d11}}, [{even}]!
                vld1.32 {{d12-d15}}, [{odd}]!
            .endm
            .macro cols op, ptr, lo, hi
                \op {{\lo}}, [\ptr]!
                \op {{\hi}}, [\ptr]!
            .endm

            @ Load the next four accumulator pairs and retire the first four.
            .macro tile a, b, c, d, e, f, g, h
                cols vld1.64, {inp}, \e-\f, \g-\h
                mac_pair d0, \a, \b, \c, \d
                mac_pair d1, \b, \c, \d, \e
                mac_pair d2, \c, \d, \e, \f
                mac_pair d3, \d, \e, \f, \g
                cols vst1.64, {out}, \a-\b, \c-\d
            .endm

            vld1.32 {{d0-d3}}, [{b}]
            load_rows
            cols vld1.64, {inp}, q8-q9, q10-q11
            .if {square}
                veor d4, d4, d4
                vext.32 d12, d4, d0, #1
                vext.32 d4, d3, d4, #1
            .endif
        2:
            tile q8, q9, q10, q11, q12, q13, q14, q15
            .if {square}
                @ Only the first tile is on the diagonal. Later tiles count twice.
                @ The next shifted load includes the diagonal's last digit, so subtract
                @ one copy of its odd-row products here. This wraps modulo 2^64 and
                @ is cancelled before those lanes leave the registers.
                cmp {n}, {init}
                bne 6f
                vmlsl.u32 q12, d4, d0[1]
                vmlsl.u32 q13, d4, d1[1]
                vmlsl.u32 q14, d4, d2[1]
                vmlsl.u32 q15, d4, d3[1]
                vshl.i32 q0, q0, #1
                vshl.i32 q1, q1, #1
            6:
            .endif
            subs {n}, {n}, #1
            beq 3f
            load_rows
            tile q12, q13, q14, q15, q8, q9, q10, q11
            subs {n}, {n}, #1
            beq 4f
            load_rows
            b 2b
        3:
            cols vst1.64, {out}, q12-q13, q14-q15
            b 5f
        4:
            cols vst1.64, {out}, q8-q9, q10-q11
        5:
            .purgem mac_pair
            .purgem tile
            .purgem load_rows
            .purgem cols
            ",
            square = const SQUARE as usize,
            init = in(reg) blocks,
            b = in(reg) b.as_ptr(),
            inp = inout(reg) base => _,
            out = inout(reg) base => _,
            even = inout(reg) a.as_ptr().add(1) => _,
            odd = inout(reg) a.as_ptr() => _,
            n = inout(reg) blocks => _,
            out("q0") _, out("q1") _, out("q2") _,
            out("q4") _, out("q5") _, out("q6") _, out("q7") _,
            out("q8") _, out("q9") _, out("q10") _, out("q11") _,
            out("q12") _, out("q13") _, out("q14") _, out("q15") _,
            options(nostack),
        );
    }
}

// Each prefix cancels eight low columns before the vector update. With
// N[0] = N[1] = 2^28-1, the quotient digit equals the low 28 bits and
// the previous digit's carry plus q*N[1] simplifies to q << 28.
#[inline(never)]
fn reduce(t: &mut [u64; 2 * DIGITS]) -> Uint {
    for i in (0..DIGITS).step_by(8) {
        let mut q = [0u32; 8];
        let mut c = 0;
        let v: &[u64; 8] = (&t[i..i + 8]).try_into().unwrap();
        for k in 0..8 {
            let mut tmp = v[k] + c;
            if k > 0 {
                tmp += u64::from(q[k - 1]) << 28;
            }
            for j in 2..=k {
                tmp += u64::from(MODULUS_28[j + 1]) * u64::from(q[k - j]);
            }
            q[k] = (tmp as u32) & MASK;
            c = tmp >> 28;
        }
        t[i + 8] += c + u64::from(q[7]);
        add::<false>(&mut t[i..], &MODULUS_28, &q, DIGITS / 8);
    }
    let mut carry = 0u64;
    let mut packed = [0u32; LIMBS + 2];
    for (v, w) in t[DIGITS..]
        .as_chunks::<8>()
        .0
        .iter()
        .zip(packed.as_chunks_mut::<7>().0)
    {
        let mut digits = [0u32; 8];
        for k in 0..8 {
            carry += v[k];
            digits[k] = carry as u32 & MASK;
            carry >>= 28;
        }
        for j in 0..7 {
            w[j] = (digits[j] >> (4 * j)) | (digits[j + 1] << (28 - 4 * j));
        }
    }
    // The result is below 2N. Retain the high bit until canonicalization.
    let high = packed[LIMBS];
    debug_assert!(high <= 1 && packed[LIMBS + 1] == 0 && carry == 0);
    let mut out = Uint(packed[..LIMBS].try_into().unwrap());
    reduce_once(&mut out.0, high);
    out
}

#[inline(never)]
pub(super) fn montgomery_mul(a: &Uint, b: &Uint) -> Uint {
    let mut left = [0; DIGITS + 1];
    let mut right = [0; DIGITS + 1];
    expand(a, &mut left);
    expand(b, &mut right);
    let mut acc = [0; 2 * DIGITS];
    for (i, digits) in right[1..].as_chunks::<8>().0.iter().enumerate() {
        add::<false>(&mut acc[i * 8..], &left, digits, DIGITS / 8);
    }
    reduce(&mut acc)
}

#[inline(never)]
pub(super) fn montgomery_square(a: &Uint) -> Uint {
    let mut input = [0; DIGITS + 1];
    expand(a, &mut input);
    let mut acc = [0; 2 * DIGITS];
    for (i, digits) in input[1..].as_chunks::<8>().0.iter().enumerate() {
        add::<true>(&mut acc[16 * i..], &input[8 * i..], digits, DIGITS / 8 - i);
    }
    reduce(&mut acc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifted_rows_match_schoolbook_at_every_block_count() {
        let mut a = core::array::from_fn::<_, { DIGITS + 1 }, _>(|i| MASK - 17 * i as u32);
        for blocks in (1..=DIGITS / 8).rev() {
            a[blocks * 8] = 0;
            let first = a[1..9].try_into().unwrap();
            for square in [false, true] {
                // A square row starts at an interior digit, so its left
                // padding can contain a previous nonzero digit.
                a[0] = if square { MASK } else { 0 };
                let b = if square { first } else { [MASK - 1; 8] };
                let mut expected = [17u64; 2 * DIGITS];
                let mut actual = expected;
                for (i, &v) in b.iter().enumerate() {
                    let start = if square { i } else { 0 };
                    for j in start..blocks * 8 {
                        let multiplier = if square && i != j { 2 * v } else { v };
                        expected[i + j] += u64::from(a[j + 1]) * u64::from(multiplier);
                    }
                }
                if square {
                    add::<true>(&mut actual, &a, &b, blocks);
                } else {
                    add::<false>(&mut actual, &a, &b, blocks);
                }
                assert_eq!(actual, expected, "blocks={blocks}, square={square}");
            }
        }
    }
}
