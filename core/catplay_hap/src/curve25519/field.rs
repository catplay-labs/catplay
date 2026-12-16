//! Arithmetic modulo 2^255 - 19. Limb i starts at bit ceil(25.5*i).
use core::ops::{Add, Mul, Sub};
use subtle::{Choice, ConditionallySelectable};

// All limbs fit their radix except limb 1, which may exceed it by <4096.
// A single carry pass and one wrap suffice for each field operation.
#[derive(Clone, Copy)]
pub(super) struct F(pub(super) [u32; 10]);

// At most 3 * radix + 3 * 4096 per limb. A Loose value can only
// participate in a product or square, which returns a reduced F.
#[derive(Clone, Copy)]
pub(super) struct Loose([u32; 10]);

fn bits(i: usize) -> usize {
    26 - (i & 1)
}
fn mask(i: usize) -> u64 {
    (1 << bits(i)) - 1
}

// Use one accumulator for all products of each column.
#[inline(always)]
fn dot<const N: usize>(terms: [(u32, u32); N]) -> u64 {
    #[cfg(not(target_arch = "mips"))]
    {
        terms.into_iter().map(|(x, y)| x as u64 * y as u64).sum()
    }
    #[cfg(target_arch = "mips")]
    {
        // LLVM saves and restores HI/LO after every maddu on MIPS32r2.
        // SAFETY: integer operations only. The original HI/LO are restored
        // before exit. The bounds on each column keep the sum within u64.
        macro_rules! accumulate {
            ($($x:ident $y:ident $i:literal),*) => {{
                let (lo, hi): (u32, u32);
                unsafe {
                    core::arch::asm!(
                        ".set push",
                        ".set noat",
                        "mfhi {saved_hi}",
                        "mflo {saved_lo}",
                        "multu {x0}, {y0}",
                        $(concat!("maddu {", stringify!($x), "}, {", stringify!($y), "}"),)*
                        "mfhi {hi}",
                        "mflo {lo}",
                        "mthi {saved_hi}",
                        "mtlo {saved_lo}",
                        ".set pop",
                        saved_hi = out(reg) _,
                        saved_lo = out(reg) _,
                        hi = lateout(reg) hi,
                        lo = lateout(reg) lo,
                        x0 = in(reg) terms[0].0,
                        y0 = in(reg) terms[0].1,
                        $($x = in(reg) terms[$i].0, $y = in(reg) terms[$i].1,)*
                        options(pure, nomem, nostack)
                    );
                }
                (hi as u64) << 32 | lo as u64
            }};
        }
        match N {
            5 => accumulate!(x1 y1 1, x2 y2 2, x3 y3 3, x4 y4 4),
            6 => accumulate!(x1 y1 1, x2 y2 2, x3 y3 3, x4 y4 4, x5 y5 5),
            10 => accumulate!(x1 y1 1, x2 y2 2, x3 y3 3, x4 y4 4, x5 y5 5, x6 y6 6, x7 y7 7, x8 y8 8, x9 y9 9),
            _ => unreachable!(),
        }
    }
}

fn select(a: &[u32; 10], b: &[u32; 10], c: Choice) -> [u32; 10] {
    core::array::from_fn(|i| u32::conditional_select(&a[i], &b[i], c))
}

impl F {
    pub const ZERO: Self = Self([0; 10]);
    pub const ONE: Self = Self::small(1);
    pub const fn small(x: u32) -> Self {
        Self([x, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        let mut acc = 0u64;
        let mut n = 0;
        let mut pos = 0;
        Self(core::array::from_fn(|i| {
            while n < bits(i) {
                acc |= (bytes[pos] as u64) << n;
                pos += 1;
                n += 8;
            }
            let v = acc & mask(i);
            acc >>= bits(i);
            n -= bits(i);
            v as u32
        }))
    }

    fn carry(mut h: [u64; 10]) -> Self {
        // Each loose limb is < 3.001 times its radix. A product column
        // sums at most 10 * 19 * 3.001^2 * 2^52 < 2^63, including carries.
        // Column 9 has neither wrap factors nor odd-odd terms and is < 2^58.
        // Its carry is 33 bits. Limb 1 gains < 1 + 19 * 2^33 / 2^26 < 4096.
        for i in 0..9 {
            h[i + 1] += h[i] >> bits(i);
            h[i] &= mask(i);
        }
        h[0] += 19 * (h[9] >> 25);
        h[9] &= mask(9);
        h[1] += h[0] >> 26;
        h[0] &= mask(0);
        Self(h.map(|v| v as u32))
    }

    fn carry_sum(mut h: [u32; 10]) -> Self {
        for i in 0..9 {
            h[i + 1] += h[i] >> bits(i);
            h[i] &= mask(i) as u32;
        }
        h[0] += 19 * (h[9] >> 25);
        h[9] &= mask(9) as u32;
        h[1] += h[0] >> 26;
        h[0] &= mask(0) as u32;
        Self(h)
    }

    pub fn encode(self) -> [u8; 32] {
        // If h+19 overflows 255 bits, keep the low bits of h+19.
        let mut q = 19;
        for i in 0..10 {
            q = (self.0[i] as u64 + q) >> bits(i);
        }
        let mut acc = 19 * q;
        let mut out = [0; 32];
        let (mut n, mut pos) = (0, 0);
        for i in 0..10 {
            acc += (self.0[i] as u64) << n;
            n += bits(i);
            while n >= 8 {
                out[pos] = acc as u8;
                pos += 1;
                acc >>= 8;
                n -= 8;
            }
        }
        out[31] = acc as u8 & 127;
        out
    }

    pub fn select(a: Self, b: Self, bit: u8) -> Self {
        Self(select(&a.0, &b.0, Choice::from(bit)))
    }

    pub fn sum(self, b: Self) -> Loose {
        Loose(core::array::from_fn(|i| self.0[i] + b.0[i]))
    }

    pub fn difference(self, b: Self) -> Loose {
        Loose(core::array::from_fn(|i| {
            let p = mask(i) as u32 - if i == 0 { 18 } else { 0 };
            self.0[i] + 2 * p - b.0[i]
        }))
    }

    pub fn add_double(self, b: Self) -> Loose {
        Loose(core::array::from_fn(|i| self.0[i] + 2 * b.0[i]))
    }

    pub fn square(self) -> Self {
        Loose(self.0).square()
    }

    fn square_n(mut self, count: usize) -> Self {
        for _ in 0..count {
            self = self.square();
        }
        self
    }

    // Build z^(2^250 - 1) by concatenating runs of ones in the exponent.
    // The second result is z^11, used to finish the inversion chain.
    fn pow250(self) -> (Self, Self) {
        let z2 = self.square();
        let z9 = z2.square_n(2) * self;
        let z11 = z9 * z2;
        let p5 = z11.square() * z9;
        let p10 = p5.square_n(5) * p5;
        let p20 = p10.square_n(10) * p10;
        let p40 = p20.square_n(20) * p20;
        let p50 = p40.square_n(10) * p10;
        let p100 = p50.square_n(50) * p50;
        let p200 = p100.square_n(100) * p100;
        (p200.square_n(50) * p50, z11)
    }

    pub fn pow2523(self) -> Self {
        self.pow250().0.square_n(2) * self
    }

    pub fn invert(self) -> Self {
        let (p250, z11) = self.pow250();
        p250.square_n(5) * z11
    }
}

impl Add for F {
    type Output = Self;
    fn add(self, b: Self) -> Self {
        Self::carry_sum(self.sum(b).0)
    }
}
impl Sub for F {
    type Output = Self;
    fn sub(self, b: Self) -> Self {
        Self::carry_sum(self.difference(b).0)
    }
}
impl Mul for F {
    type Output = Self;
    fn mul(self, b: Self) -> Self {
        Loose(self.0) * Loose(b.0)
    }
}

impl Mul<F> for Loose {
    type Output = F;
    fn mul(self, b: F) -> F {
        self * Loose(b.0)
    }
}

impl Loose {
    pub fn select(a: Self, b: Self, choice: Choice) -> Self {
        Self(select(&a.0, &b.0, choice))
    }

    #[inline(never)]
    pub fn square(self) -> F {
        // The symmetric terms have i+j equal to K or K+10. Keep i <= j
        // from both runs and double the terms off the diagonal.
        // Split the scale factors so both operands fit in u32.
        #[inline(always)]
        fn column<const K: usize>(a: &Loose) -> u64 {
            let term = |n: usize| {
                // Rotate the products to reuse operands between adjacent columns.
                let n = (n + K.div_ceil(2)) % (6 - (K & 1));
                let (i, j, factor) = if n <= K / 2 {
                    (n, K - n, 1)
                } else {
                    let i = n + K.div_ceil(2);
                    (i, K + 10 - i, 19)
                };
                let shift = (i != j) as usize + (i & j & 1);
                (a.0[i] << shift, a.0[j] * factor)
            };
            if K & 1 == 0 {
                dot([term(0), term(1), term(2), term(3), term(4), term(5)])
            } else {
                dot([term(0), term(1), term(2), term(3), term(4)])
            }
        }
        F::carry([
            column::<0>(&self),
            column::<1>(&self),
            column::<2>(&self),
            column::<3>(&self),
            column::<4>(&self),
            column::<5>(&self),
            column::<6>(&self),
            column::<7>(&self),
            column::<8>(&self),
            column::<9>(&self),
        ])
    }
    pub fn mul_121665(self) -> F {
        F::carry(self.0.map(|x| u64::from(x) * 121665))
    }
}

impl Mul for Loose {
    type Output = F;
    #[inline(never)]
    fn mul(self, b: Self) -> F {
        // A fixed column lets LLVM fold wrap factors and odd-odd shifts.
        // Apply the wrap factor 19 to the second operand so both scaled words fit u32.
        #[inline(always)]
        fn column<const K: usize>(a: &Loose, b: &Loose) -> u64 {
            let term = |i: usize| {
                // Alternate the scan direction to keep operands live across columns.
                let i = if K & 1 == 0 { 9 - i } else { i };
                let j = (K + 10 - i) % 10;
                let factor = if i > K { 19 } else { 1 };
                (a.0[i] << (i & j & 1), b.0[j] * factor)
            };
            dot([
                term(0),
                term(1),
                term(2),
                term(3),
                term(4),
                term(5),
                term(6),
                term(7),
                term(8),
                term(9),
            ])
        }
        F::carry([
            column::<0>(&self, &b),
            column::<1>(&self, &b),
            column::<2>(&self, &b),
            column::<3>(&self, &b),
            column::<4>(&self, &b),
            column::<5>(&self, &b),
            column::<6>(&self, &b),
            column::<7>(&self, &b),
            column::<8>(&self, &b),
            column::<9>(&self, &b),
        ])
    }
}
pub(super) const D: F = F([
    56195235, 13857412, 51736253, 6949390, 114729, 24766616, 60832955, 30306712, 48412415, 21499315,
]);
pub(super) const SQRT_M1: F = F([
    34513072, 25610706, 9377949, 3500415, 12389472, 33281959, 41962654, 31548777, 326685, 11406482,
]);
#[cfg(test)]
pub(super) const BASE_X: F = F([
    52811034, 25909283, 16144682, 17082669, 27570973, 30858332, 40966398, 8378388, 20764389, 8758491,
]);
#[cfg(test)]
pub(super) const BASE_Y: F = F([
    40265304, 26843545, 13421772, 20132659, 26843545, 6710886, 53687091, 13421772, 40265318, 26843545,
]);
#[cfg(test)]
pub(super) const BASE_T: F = F([
    28827043, 27438313, 39759291, 244362, 8635006, 11264893, 19351346, 13413597, 16611511, 27139452,
]);

#[test]
fn loose_products_preserve_the_33rd_carry_bit() {
    // All-ones encodes 18 mod p. Saturate the excess in limb 1 too.
    let x = F(core::array::from_fn(|i| mask(i) as u32 + if i == 1 { 4096 } else { 0 }));
    let n = 18u128 + (4096u128 << 26);
    let check = |actual: F, expected: u128| {
        let mut bytes = [0; 32];
        bytes[..16].copy_from_slice(&expected.to_le_bytes());
        assert_eq!(actual.encode(), bytes);
        for (i, limb) in actual.0.iter().enumerate() {
            assert!(*limb <= mask(i) as u32 + if i == 1 { 4096 } else { 0 });
        }
    };
    let triple = x.add_double(x);
    check(triple.square(), 9 * n * n);
    check(triple * triple, 9 * n * n);
    check(triple * x.difference(F::ZERO), 3 * n * n);
    check(x.sum(x) * triple, 6 * n * n);
    check(x.difference(F::ZERO).mul_121665(), 121665 * n);
}
