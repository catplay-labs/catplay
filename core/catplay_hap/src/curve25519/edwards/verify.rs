//! Check [s]B - [k]A = R using a single sequence of doublings.
//! Only the signature scalar s uses variable-time recoding and indexing.
//! The challenge k can depend on confidential message material in HAP.

use super::{
    D, Point,
    fixed::{AffineNiels, ODD, radix16, select_coordinate},
};
use subtle::ConstantTimeEq;

// Width-6 non-adjacent form of the canonical signature scalar. An odd
// window contributes an odd digit in -31..=31 and five zero digits.
fn signature_digits(s: &[u8; 32]) -> [i8; 256] {
    let mut digits = [0; 256];
    let mut carry = 0;
    let mut i = 0;
    while i < digits.len() {
        let j = i / 8;
        let pair = u16::from_le_bytes([s[j], s.get(j + 1).copied().unwrap_or(0)]);
        let window = ((pair >> (i % 8)) & 63) + carry;
        if window & 1 == 0 {
            i += 1;
        } else {
            carry = window >> 5;
            digits[i] = window as i8 - ((carry << 6) as i8);
            i += 6;
        }
    }
    digits
}

impl Point {
    // Keep Z separately so addition can use the same signed table scan and
    // mixed-coordinate formulas for the dynamic multiples A through 8A.
    fn cached(self) -> AffineNiels {
        AffineNiels {
            plus: self.y + self.x,
            minus: self.y - self.x,
            xy2d: self.t * (D + D),
        }
    }

    pub fn verify_equation(a: Self, r: Self, s: &[u8; 32], k: &[u8; 32]) -> bool {
        let mut table = [a.cached(); 8];
        let mut z = [a.z; 8];
        let mut p = a;
        for i in 1..8 {
            p = p.add_mixed_z(table[0], z[0]);
            table[i] = p.cached();
            z[i] = p.z;
        }

        let digits = radix16(k);
        let mut q = Self::ID;
        for (i, &sd) in signature_digits(s).iter().enumerate().rev() {
            if sd == 0 && i % 4 != 0 {
                q = q.double_xyz();
                continue;
            }
            q = q.double();
            if sd != 0 {
                let b = ODD[usize::from(sd.unsigned_abs() / 2)];
                q = q.add_mixed(if sd < 0 { b.negate() } else { b });
            }
            if i % 4 == 0 {
                let digit = -digits[i / 4];
                q = q.add_mixed_z(AffineNiels::select(&table, digit), select_coordinate(&z, digit));
            }
        }

        // Cross multiplication avoids inverting either projective Z.
        let x = (q.x * r.z).encode().ct_eq(&(r.x * q.z).encode());
        let y = (q.y * r.z).encode().ct_eq(&(r.y * q.z).encode());
        bool::from(x & y)
    }
}
