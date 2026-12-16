//! Little-endian arithmetic modulo the order of the Edwards base point.
use subtle::{Choice, ConditionallySelectable};
const L: [u32; 8] = [0x5cf5d3ed, 0x5812631a, 0xa2f79cd6, 0x14def9de, 0, 0, 0, 0x10000000];

fn subtract_l(r: &mut [u32; 8]) -> u8 {
    let mut borrow = 0i64;
    let mut diff = [0; 8];
    for i in 0..8 {
        borrow += r[i] as i64 - L[i] as i64;
        diff[i] = borrow as u32;
        borrow >>= 32;
    }
    let take = (1 + borrow) as u8;
    for i in 0..8 {
        r[i] = u32::conditional_select(&r[i], &diff[i], Choice::from(take));
    }
    take
}
fn words(x: &[u8; 32]) -> [u32; 8] {
    core::array::from_fn(|i| u32::from_le_bytes(x[4 * i..4 * i + 4].try_into().unwrap()))
}
pub fn canonical(x: &[u8; 32]) -> bool {
    subtract_l(&mut words(x)) == 0
}

// Barrett reduction in radix 2^32, with mu = floor(2^512 / L).
// The quotient estimate q never exceeds floor(x/L) and is at most two
// short. Thus x-qL < 3L < 2^256, and we only need eight low limbs of qL.
fn reduce_words(x: &[u32; 16]) -> [u8; 32] {
    const MU: [u32; 9] = [
        0x0a2c131b, 0xed9ce5a3, 0x086329a7, 0x2106215d, 0xffffffeb, 0xffffffff, 0xffffffff, 0xffffffff, 0xf,
    ];
    let mut product = [0u32; 18];
    for (i, &word) in x[7..].iter().enumerate() {
        let mut carry = 0;
        for (j, &m) in MU.iter().enumerate() {
            let v = word as u64 * m as u64 + product[i + j] as u64 + carry;
            product[i + j] = v as u32;
            carry = v >> 32;
        }
        product[i + 9] = carry as u32;
    }

    let mut r = [0; 8];
    r.copy_from_slice(&x[..8]);
    for (i, &q) in product[9..17].iter().enumerate() {
        let mut borrow = 0;
        for (dst, &l) in r[i..].iter_mut().zip(&L) {
            let v = q as u64 * l as u64 + borrow;
            let (lo, underflow) = dst.overflowing_sub(v as u32);
            *dst = lo;
            borrow = (v >> 32) + u64::from(underflow);
        }
    }
    subtract_l(&mut r);
    subtract_l(&mut r);
    core::array::from_fn(|i| (r[i / 4] >> (8 * (i % 4))) as u8)
}

pub fn reduce(x: &[u8; 64]) -> [u8; 32] {
    reduce_words(&core::array::from_fn(|i| u32::from_le_bytes(x.as_chunks::<4>().0[i])))
}

#[cfg(test)]
fn reduce_bitwise(x: &[u8; 64]) -> [u8; 32] {
    let mut r = [0u32; 8];
    for byte in x.iter().rev() {
        for bit in (0..8).rev() {
            let mut carry = ((byte >> bit) & 1) as u32;
            for limb in &mut r {
                let top = *limb >> 31;
                *limb = (*limb << 1) | carry;
                carry = top;
            }
            subtract_l(&mut r);
        }
    }
    core::array::from_fn(|i| (r[i / 4] >> (8 * (i % 4))) as u8)
}
pub fn mul_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let (a, b) = (words(a), words(b));
    let mut h = [0u32; 16];
    h[..8].copy_from_slice(&words(c));
    for i in 0..8 {
        let mut carry = 0;
        for j in 0..8 {
            let v = a[i] as u64 * b[j] as u64 + h[i + j] as u64 + carry;
            h[i + j] = v as u32;
            carry = v >> 32;
        }
        h[i + 8] = carry as u32;
    }
    reduce_words(&h)
}

#[test]
fn barrett_matches_bitwise_reduction() {
    let check = |x: [u8; 64]| {
        let reduced = reduce(&x);
        assert!(canonical(&reduced));
        assert_eq!(reduced, reduce_bitwise(&x));
    };
    check([0; 64]);
    check([255; 64]);
    let mut x = [0; 64];
    for (chunk, limb) in x.as_chunks_mut::<4>().0.iter_mut().zip(L) {
        *chunk = limb.to_le_bytes();
    }
    check(x);
    x[0] -= 1;
    check(x);
    x[0] += 2;
    check(x);
    for _ in 0..256 {
        x = crate::sha::sha512(&x);
        check(x);
    }
}
