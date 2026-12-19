mod fixed;
mod verify;

#[cfg(test)]
use super::field::{BASE_T, BASE_X, BASE_Y};
use super::field::{D, F, SQRT_M1};

// Extended coordinates (X:Y:Z:T), x=X/Z, y=Y/Z, XY=ZT.
#[derive(Clone, Copy)]
pub(super) struct Point {
    x: F,
    y: F,
    z: F,
    t: F,
}

impl Point {
    #[cfg(test)]
    pub const BASE: Self = Self {
        x: BASE_X,
        y: BASE_Y,
        z: F::ONE,
        t: BASE_T,
    };
    const ID: Self = Self {
        x: F::ZERO,
        y: F::ONE,
        z: F::ONE,
        t: F::ZERO,
    };

    // Doubling consumes only X, Y and Z. During runs of doublings
    // reconstruct T only on the last step, before any addition.
    fn double_impl<const KEEP_T: bool>(self) -> Self {
        let a = self.x.square();
        let b = self.y.square();
        let zz = self.z.square();
        let h = a + b;
        let e = h.difference(self.x.sum(self.y).square());
        let g = a - b;
        let f = g.add_double(zz);
        Self {
            x: e * f,
            y: g * h,
            z: f * g,
            t: if KEEP_T { e * h } else { F::ZERO },
        }
    }

    fn double_xyz(self) -> Self {
        self.double_impl::<false>()
    }

    fn double(self) -> Self {
        self.double_impl::<true>()
    }

    #[cfg(test)]
    pub fn add(self, q: Self) -> Self {
        let a = (self.y - self.x) * (q.y - q.x);
        let b = (self.y + self.x) * (q.y + q.x);
        let c = self.t * q.t * D;
        let d = self.z * q.z;
        let (e, f, g, h) = (b - a, (d + d) - (c + c), (d + d) + (c + c), b + a);
        Self {
            x: e * f,
            y: g * h,
            z: f * g,
            t: e * h,
        }
    }

    #[cfg(test)]
    pub fn mul(self, k: &[u8; 32]) -> Self {
        let mut r = Self::ID;
        for i in (0..256).rev() {
            let a = r.add(r);
            let b = a.add(self);
            let bit = (k[i / 8] >> (i % 8)) & 1;
            r = Self {
                x: F::select(a.x, b.x, bit),
                y: F::select(a.y, b.y, bit),
                z: F::select(a.z, b.z, bit),
                t: F::select(a.t, b.t, bit),
            };
        }
        r
    }
    pub fn encode(self) -> [u8; 32] {
        let inv = self.z.invert();
        let mut y = (self.y * inv).encode();
        y[31] |= ((self.x * inv).encode()[0] & 1) << 7;
        y
    }
    // Inputs to decoding are public.
    pub fn decode(mut bytes: [u8; 32]) -> Option<Self> {
        let sign = bytes[31] >> 7;
        bytes[31] &= 127;
        let y = F::from_bytes(&bytes);
        if y.encode() != bytes {
            return None;
        }
        let yy = y.square();
        let u = yy - F::ONE;
        let v = D * yy + F::ONE;
        let v3 = v.square() * v;
        let mut x = u * v3 * (u * v3.square() * v).pow2523();
        if (x.square() * v).encode() != u.encode() {
            x = x * SQRT_M1;
        }
        if (x.square() * v).encode() != u.encode() {
            return None;
        }
        if sign == 1 && x.encode() == [0; 32] {
            return None;
        }
        if x.encode()[0] & 1 != sign {
            x = F::ZERO - x;
        }
        let point = Self { x, y, z: F::ONE, t: x * y };
        let multiple = point.double_xyz().double_xyz().double_xyz();
        if multiple.x.encode() == [0; 32] && multiple.y.encode() == multiple.z.encode() {
            return None;
        }
        Some(point)
    }
}
