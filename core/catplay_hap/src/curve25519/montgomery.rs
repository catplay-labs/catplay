use super::{
    clamp,
    field::{F, Loose},
};
use zeroize::Zeroizing;

// RFC 7748 section 5. The top bit of u is ignored by F::from_bytes.
pub(super) fn x25519(secret: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = Zeroizing::new(*secret);
    clamp(&mut k);
    let x1 = F::from_bytes(u);
    let (mut x2, mut z2, mut x3, mut z3) = (F::ONE, F::ZERO, x1, F::ONE);
    let mut prev = 0;
    for i in (0..255).rev() {
        let bit = (k[i / 8] >> (i % 8)) & 1;
        let swap = subtle::Choice::from(prev ^ bit);
        prev = bit;
        let (a, b) = (x2.sum(z2), x2.difference(z2));
        let (c, d) = (x3.sum(z3), x3.difference(z3));
        // Swapping the two points exchanges DA and CB. Both the sum
        // and the difference are squared, so only doubling needs a choice.
        let aa = Loose::select(a, c, swap).square();
        let bb = Loose::select(b, d, swap).square();
        let da = d * a;
        let cb = c * b;
        x3 = da.sum(cb).square();
        z3 = x1 * da.difference(cb).square();
        let e = aa.difference(bb);
        x2 = aa * bb;
        z2 = e * aa.sum(e.mul_121665());
    }
    // k is clamped, so the final swap bit is zero.
    (x2 * z2.invert()).encode()
}
