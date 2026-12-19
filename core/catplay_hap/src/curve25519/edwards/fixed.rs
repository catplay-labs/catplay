//! Four passes over a signed radix-16 base table. Only the column and
//! row indices determine table addresses, even for zero digits.

use super::{F, Point};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
pub(super) struct AffineNiels {
    pub(super) plus: F,
    pub(super) minus: F,
    pub(super) xy2d: F,
}

include!("base_table.rs");

// Reduced and clamped scalars have bit 255 clear. The final digit can
// therefore absorb the last carry, giving digits in -8..=8.
pub(super) fn radix16(k: &[u8; 32]) -> Zeroizing<[i8; 64]> {
    let mut digits = Zeroizing::new([0i8; 64]);
    for (pair, &byte) in digits.as_chunks_mut::<2>().0.iter_mut().zip(k) {
        *pair = [(byte & 15) as i8, (byte >> 4) as i8];
    }
    for i in 0..63 {
        let carry = (digits[i] + 8) >> 4;
        digits[i] -= carry << 4;
        digits[i + 1] += carry;
    }
    digits
}

fn magnitude(digit: i8) -> u8 {
    let sign = (digit >> 7) as u8;
    ((digit as u8) ^ sign).wrapping_sub(sign)
}

fn selection_mask(index: u8, i: usize) -> u32 {
    (index.ct_eq(&(i as u8 + 1)).unwrap_u8() as u32).wrapping_neg()
}

// The runtime verification table also stores a projective Z coordinate.
pub(super) fn select_coordinate(table: &[F; 8], digit: i8) -> F {
    let index = magnitude(digit);
    let mut z = F::small(index.ct_eq(&0).unwrap_u8() as u32);
    for (i, p) in table.iter().enumerate() {
        let mask = selection_mask(index, i);
        for j in 0..10 {
            z.0[j] |= p.0[j] & mask;
        }
    }
    z
}

impl AffineNiels {
    pub(super) fn negate(self) -> Self {
        Self {
            plus: self.minus,
            minus: self.plus,
            xy2d: F::ZERO - self.xy2d,
        }
    }

    #[inline(never)]
    pub(super) fn select(row: &[Self; 8], digit: i8) -> Self {
        let index = magnitude(digit);
        // The zero digit selects (1,1,0), the identity in this representation.
        let zero = index.ct_eq(&0).unwrap_u8() as u32;
        let mut plus = F::ZERO;
        let mut minus = F::ZERO;
        let mut xy2d = F::ZERO;
        // Accumulate one limb at a time to keep the eight masks in registers.
        let masks: [u32; 8] = core::array::from_fn(|i| selection_mask(index, i));
        for j in 0..10 {
            plus.0[j] = (0..8).fold(0, |acc, i| acc | (row[i].plus.0[j] & masks[i]));
            minus.0[j] = (0..8).fold(0, |acc, i| acc | (row[i].minus.0[j] & masks[i]));
            xy2d.0[j] = (0..8).fold(0, |acc, i| acc | (row[i].xy2d.0[j] & masks[i]));
        }
        plus.0[0] |= zero;
        minus.0[0] |= zero;
        let negative = (digit as u8) >> 7;
        Self {
            plus: F::select(plus, minus, negative),
            minus: F::select(minus, plus, negative),
            xy2d: F::select(xy2d, F::ZERO - xy2d, negative),
        }
    }
}

impl Point {
    pub(super) fn add_mixed(self, q: AffineNiels) -> Self {
        self.add_niels(q, self.z)
    }

    pub(super) fn add_mixed_z(self, q: AffineNiels, z: F) -> Self {
        self.add_niels(q, self.z * z)
    }

    fn add_niels(self, q: AffineNiels, zz: F) -> Self {
        let a = self.y.difference(self.x) * q.minus;
        let b = self.y.sum(self.x) * q.plus;
        let c = self.t * q.xy2d;
        let d = zz + zz;
        let (e, f, g, h) = (b.difference(a), d.difference(c), d.sum(c), b.sum(a));
        Self {
            x: e * f,
            y: g * h,
            z: f * g,
            t: e * h,
        }
    }

    pub fn mul_base(k: &[u8; 32]) -> Self {
        let digits = radix16(k);
        let mut r = Self::ID;
        // Row i already includes 16^(4i). Horner's rule supplies the
        // four remaining powers of 16 with just twelve doublings in total.
        for col in (0..4).rev() {
            if col != 3 {
                r = r.double_xyz().double_xyz().double_xyz().double();
            }
            for (row, group) in TABLE.iter().zip(digits.as_chunks::<4>().0) {
                r = r.add_mixed(AffineNiels::select(row, group[col]));
            }
        }
        r
    }

    // The Edwards base point y = 4/5 maps to Montgomery u = 9.
    pub fn montgomery(self) -> [u8; 32] {
        ((self.z + self.y) * (self.z - self.y).invert()).encode()
    }
}

#[test]
fn base_tables_match_edwards_addition() {
    fn check(p: Point, q: AffineNiels) {
        assert_eq!((q.plus * p.z).encode(), (p.y + p.x).encode());
        assert_eq!((q.minus * p.z).encode(), (p.y - p.x).encode());
        let dt = p.t * super::D;
        assert_eq!((q.xy2d * p.z).encode(), (dt + dt).encode());
    }
    let mut step = Point::BASE;
    for row in &TABLE {
        let mut p = step;
        for &q in row {
            check(p, q);
            p = p.add(step);
        }
        for _ in 0..16 {
            step = step.double();
        }
    }

    let mut p = Point::BASE;
    let step = p.double();
    for q in ODD {
        check(p, q);
        p = p.add(step);
    }
}

#[test]
fn signed_digits_cover_zero_and_final_carry() {
    assert_eq!(Point::mul_base(&[0; 32]).encode(), Point::ID.encode());
    let mut max = [255; 32];
    max[31] = 127;
    // 2^255 - 1 recodes to -1 in the first position and +8 in the last.
    let mut next = Point::BASE;
    for _ in 0..255 {
        next = next.double();
    }
    assert_eq!(Point::mul_base(&max).add(Point::BASE).encode(), next.encode());
}
