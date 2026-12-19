//! Montgomery arithmetic for 48 little-endian 64-bit limbs.

use super::{LIMBS, MODULUS, Uint, finish_square, reduce_once};

const _: () = assert!(LIMBS == 48 && MODULUS.0[0] == u64::MAX);

#[inline(always)]
fn scalar_row(dst: &mut [u64], src: &[u64], m: u64, mut carry: u64) -> u64 {
    // Separate product carries from the carry chain that adds dst.
    // With ADX the scalar prefix is shorter than eight limbs and falls through.
    let (outputs, tail) = dst.as_chunks_mut::<8>();
    let (inputs, rest) = src.as_chunks::<8>();
    for (out, input) in outputs.iter_mut().zip(inputs) {
        let mut lows = [0; 8];
        let mut overflow = false;
        for (low, &x) in lows.iter_mut().zip(input) {
            let (lo, hi) = m.carrying_mul_add(x, 0, 0);
            (*low, overflow) = lo.carrying_add(carry, overflow);
            carry = hi;
        }
        carry = carry.wrapping_add(u64::from(overflow));
        overflow = false;
        for (word, low) in out.iter_mut().zip(lows) {
            (*word, overflow) = low.carrying_add(*word, overflow);
        }
        carry = carry.wrapping_add(u64::from(overflow));
    }
    for (word, &x) in tail.iter_mut().zip(rest) {
        (*word, carry) = m.carrying_mul_add(x, carry, *word);
    }
    carry
}

/// Accumulate m * src + initial into dst and return the carry above the row.
/// Multiplication and reduction use one chain. The shrinking square rows use eight-word
/// chunks, with any partial chunk processed at the low end first.
#[inline(always)]
fn row<const BLOCK: usize>(dst: &mut [u64], src: &[u64], m: u64, initial: u64) -> u64 {
    assert_eq!(dst.len(), src.len());
    #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2", target_feature = "adx")))]
    {
        scalar_row(dst, src, m, initial)
    }

    #[cfg(all(target_arch = "x86_64", target_feature = "bmi2", target_feature = "adx"))]
    {
        const { assert!(BLOCK > 0 && BLOCK.is_multiple_of(2)) }
        let (low_dst, blocks_dst) = dst.as_rchunks_mut::<BLOCK>();
        let (low_src, blocks_src) = src.as_rchunks::<BLOCK>();
        let mut carry = scalar_row(low_dst, low_src, m, initial);
        for (out, input) in blocks_dst.iter_mut().zip(blocks_src) {
            // CF adds the preceding product's high word to the next low word.
            // OF accumulates the existing output. Neither chain is disturbed by MULX.
            // SAFETY: The target enables both BMI2 and ADX. Each expansion reads and writes
            // exactly one pair of limbs within the disjoint BLOCK-word arrays.
            unsafe {
                core::arch::asm!(
                    "xor {zero:e}, {zero:e}",
                    ".set .Lsrp_off,0",
                    ".rept {pairs}",
                    "mulx {hi}, {lo}, [{src} + .Lsrp_off]",
                    "adcx {c}, {lo}",
                    "adox {c}, [{dst} + .Lsrp_off]",
                    "mov [{dst} + .Lsrp_off], {c}",
                    "mulx {c}, {lo}, [{src} + .Lsrp_off + 8]",
                    "adcx {hi}, {lo}",
                    "adox {hi}, [{dst} + .Lsrp_off + 8]",
                    "mov [{dst} + .Lsrp_off + 8], {hi}",
                    ".set .Lsrp_off, .Lsrp_off + 16",
                    ".endr",
                    "adcx {c}, {zero}",
                    "adox {c}, {zero}",
                    c = inout(reg) carry,
                    lo = out(reg) _,
                    hi = out(reg) _,
                    zero = out(reg) _,
                    src = in(reg) input.as_ptr(),
                    dst = in(reg) out.as_mut_ptr(),
                    pairs = const BLOCK / 2,
                    in("rdx") m,
                    options(nostack),
                );
            }
        }
        carry
    }
}

#[inline(never)]
fn reduce(t: &mut [u64; LIMBS * 2]) -> Uint {
    let mut high = false;
    for i in 0..LIMBS {
        // t[i] + q * N[0] = q * 2^64. Skip the cancelled word and
        // start with carry q. The low scalar prefix handles N[1].
        let q = t[i];
        let carry = row::<{ LIMBS - 2 }>(&mut t[i + 1..i + LIMBS], &MODULUS.0[1..], q, q);
        (t[i + LIMBS], high) = t[i + LIMBS].carrying_add(carry, high);
    }
    // The unreduced result is < 2N. Keep the extra bit until subtraction.
    let words: &mut [u64; LIMBS] = (&mut t[LIMBS..]).try_into().unwrap();
    reduce_once(words, u64::from(high));
    Uint(*words)
}

#[inline(never)]
pub(super) fn montgomery_mul(a: &Uint, b: &Uint) -> Uint {
    let mut t = [0; LIMBS * 2];
    for (i, &bi) in b.0.iter().enumerate() {
        t[i + LIMBS] = row::<LIMBS>(&mut t[i..i + LIMBS], &a.0, bi, 0);
    }
    reduce(&mut t)
}

#[inline(never)]
pub(super) fn montgomery_square(a: &Uint) -> Uint {
    let mut t = [0; LIMBS * 2];
    for i in 0..LIMBS - 1 {
        let ai = a.0[i];
        t[i + LIMBS] = row::<8>(&mut t[2 * i + 1..i + LIMBS], &a.0[i + 1..], ai, 0);
    }
    finish_square(&mut t, a);
    reduce(&mut t)
}
