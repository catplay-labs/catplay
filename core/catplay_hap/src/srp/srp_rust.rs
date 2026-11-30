//! SRP-3072 / SHA-512 proof of concept, with its own pure-Rust integer arithmetic.
//!
//! Requires Rust >= 1.91
//! (carrying_mul_add / carrying_add / borrowing_sub) and the existing ring crate.
//! Arithmetic, serialization and shared-trait implementations use core only. No OpenSSL, bigint crate, unsafe or asm.
//!
//! IMPORTANT: exponentiation and serialization are VARIABLE-TIME, like the
//! original wrapper's unflagged BN_mod_exp. This is not a constant-time backend.
//! Private a/b inputs are typed 64-byte arrays, including any leading zeroes.
//! Public inputs keep the original arbitrary-length / noncanonical semantics.
//!
//! Implements the shared SRP traits, but is not selected by the default factories.
//! SHA-512 is supplied by ring.
//!
//! Recommended performance build: opt-level=3, lto="fat", codegen-units=1.
//! Measure on the real target; -Oz and debug builds are not speed baselines.
//! The largest exponentiation table uses 12 KiB of stack, plus local buffers.
//! Run the included benchmark with:
//! cargo test --release poc_benchmark -- --ignored --nocapture
//!
//! Dedicated Montgomery squaring uses one product per off-diagonal pair.
//! Run the isolated generic-multiply versus dedicated-square A/B benchmark with:
//! cargo test --release specialized_square_chained_benchmark -- --ignored --nocapture

use super::{BufferTooSmall, Client as ClientTrait, Result as SrpResult, Server as ServerTrait, SmallVec, hash_public_ephemerals};
use core::{error::Error, fmt, mem};
use ring::digest;

const SRP_USERNAME_IN_X: bool = true;
const LIMBS: usize = 96;
const MODULUS_BYTES: usize = LIMBS * 4;
type Scalar = [u32; 16];
type ClientExponent = [u32; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrpError {
    InvalidPublicValue,
    BufferTooSmall(BufferTooSmall),
}

/// Local replacement for the old error type; this does not depend on OpenSSL.
pub type ErrorStack = SrpError;

impl fmt::Display for SrpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPublicValue => f.write_str("SRP public value is zero modulo N"),
            Self::BufferTooSmall(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl Error for SrpError {}

impl From<BufferTooSmall> for SrpError {
    fn from(err: BufferTooSmall) -> Self {
        Self::BufferTooSmall(err)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Client;

#[derive(Debug, Clone, Copy, Default)]
pub struct Server;

#[derive(Debug, Clone)]
pub struct ClientVerifier {
    key: SmallVec<MODULUS_BYTES>,
}

#[derive(Debug, Clone)]
pub struct LegacyServerVerifier {
    key: SmallVec<MODULUS_BYTES>,
}

impl Client {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    pub fn compute_verifier(&self, username: &[u8], password: &[u8], salt: &[u8]) -> Result<SmallVec<MODULUS_BYTES>, ErrorStack> {
        let x = compute_x(identity_username(username), password, salt);
        Ok(pow_generator(&x).decode().to_small_vec()?)
    }

    pub fn compute_public_ephemeral(&self, a: &[u8; 64]) -> Result<[u8; 384], ErrorStack> {
        let a = private_scalar(a);
        Ok(pow_generator(&a).decode().to_be_bytes())
    }

    pub fn process_reply(
        &self,
        a: &[u8; 64],
        username: &[u8],
        password: &[u8],
        salt: &[u8],
        b_pub_bytes: &[u8],
    ) -> Result<ClientVerifier, ErrorStack> {
        let a = private_scalar(a);
        let b_pub = Uint::from_be_reduced(b_pub_bytes);
        validate_pub(&b_pub)?;

        let a_pub_bytes = pow_generator(&a).decode().to_small_vec()?;
        // Keep the ORIGINAL received bytes in the transcript, including zeroes.
        let u = scalar_from_be(&hash_public_ephemerals(&a_pub_bytes, b_pub_bytes));
        let x = compute_x(identity_username(username), password, salt);
        let g_x = pow_generator(&x);
        let exp = client_exponent(&a, &u, &x);
        let kgx = K_MONT.mul(&g_x);
        let base = Mont::encode(&b_pub).sub(&kgx);
        let key = base.pow(&exp).decode().to_small_vec()?;
        Ok(ClientVerifier { key })
    }
}

impl Server {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    pub fn compute_public_ephemeral(&self, b: &[u8; 64], verifier: &[u8]) -> Result<[u8; 384], ErrorStack> {
        let b = private_scalar(b);
        let v = Mont::encode(&Uint::from_be_reduced(verifier));
        Ok(K_MONT
            .mul(&v)
            .add(&pow_generator(&b))
            .decode()
            .to_be_bytes())
    }

    pub fn process_reply_legacy(&self, b: &[u8; 64], verifier: &[u8], a_pub_bytes: &[u8]) -> Result<LegacyServerVerifier, ErrorStack> {
        let b = private_scalar(b);
        let v = Mont::encode(&Uint::from_be_reduced(verifier));
        let b_pub_bytes = K_MONT
            .mul(&v)
            .add(&pow_generator(&b))
            .decode()
            .to_small_vec()?;
        self.process_reply_legacy_with_b_pub_inner(&b, &v, a_pub_bytes, &b_pub_bytes)
    }

    pub fn process_reply_legacy_with_b_pub(
        &self,
        b: &[u8; 64],
        verifier: &[u8],
        a_pub_bytes: &[u8],
        b_pub_bytes: &[u8],
    ) -> Result<LegacyServerVerifier, ErrorStack> {
        let b = private_scalar(b);
        let v = Mont::encode(&Uint::from_be_reduced(verifier));
        self.process_reply_legacy_with_b_pub_inner(&b, &v, a_pub_bytes, b_pub_bytes)
    }

    fn process_reply_legacy_with_b_pub_inner(
        &self,
        b: &Scalar,
        v: &Mont,
        a_pub_bytes: &[u8],
        b_pub_bytes: &[u8],
    ) -> Result<LegacyServerVerifier, ErrorStack> {
        let a_pub = Uint::from_be_reduced(a_pub_bytes);
        validate_pub(&a_pub)?;
        let u = scalar_from_be(&hash_public_ephemerals(a_pub_bytes, b_pub_bytes));
        let v_u = v.pow(&u);
        let base = Mont::encode(&a_pub).mul(&v_u);
        let key = base.pow(b).decode().to_small_vec()?;
        Ok(LegacyServerVerifier { key })
    }
}

impl ClientVerifier {
    pub fn key(&self) -> &[u8] {
        &self.key
    }
}

impl LegacyServerVerifier {
    pub fn key(&self) -> &[u8] {
        &self.key
    }
}

impl ClientTrait for Client {
    fn compute_verifier(&self, username: &[u8], password: &[u8], salt: &[u8]) -> SrpResult<SmallVec<384>> {
        Ok(Self::compute_verifier(self, username, password, salt)?)
    }

    fn compute_public_ephemeral(&self, a: &[u8; 64]) -> SrpResult<[u8; 384]> {
        Ok(Self::compute_public_ephemeral(self, a)?)
    }

    fn process_reply(&self, a: &[u8; 64], username: &[u8], password: &[u8], salt: &[u8], b_pub: &[u8]) -> SrpResult<SmallVec<384>> {
        Ok(Self::process_reply(self, a, username, password, salt, b_pub)?.key)
    }
}

impl ServerTrait for Server {
    fn compute_public_ephemeral(&self, b: &[u8; 64], verifier: &[u8]) -> SrpResult<[u8; 384]> {
        Ok(Self::compute_public_ephemeral(self, b, verifier)?)
    }

    fn process_reply_legacy(&self, b: &[u8; 64], verifier: &[u8], a_pub: &[u8], b_pub: Option<&[u8]>) -> SrpResult<SmallVec<384>> {
        let state = match b_pub {
            Some(b_pub) => Self::process_reply_legacy_with_b_pub(self, b, verifier, a_pub, b_pub)?,
            None => Self::process_reply_legacy(self, b, verifier, a_pub)?,
        };
        Ok(state.key)
    }
}
fn identity_username(username: &[u8]) -> &[u8] {
    if SRP_USERNAME_IN_X { username } else { &[] }
}

fn compute_x(username: &[u8], password: &[u8], salt: &[u8]) -> Scalar {
    let identity_hash = sha512_parts(&[username, b":", password]);
    hash_to_scalar(&[salt, &identity_hash])
}

fn sha512_parts(parts: &[&[u8]]) -> [u8; 64] {
    let mut ctx = digest::Context::new(&digest::SHA512);
    for part in parts {
        ctx.update(part);
    }
    let mut out = [0u8; 64];
    out.copy_from_slice(ctx.finish().as_ref());
    out
}

fn hash_to_scalar(parts: &[&[u8]]) -> Scalar {
    scalar_from_be(&sha512_parts(parts))
}

fn private_scalar(bytes: &[u8; 64]) -> Scalar {
    scalar_from_be(bytes)
}

fn scalar_from_be(bytes: &[u8; 64]) -> Scalar {
    let mut out = [0u32; 16];
    for (word, chunk) in out.iter_mut().zip(bytes.rchunks_exact(4)) {
        *word = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    out
}

fn validate_pub(value: &Uint) -> Result<(), ErrorStack> {
    if value.is_zero() {
        Err(SrpError::InvalidPublicValue)
    } else {
        Ok(())
    }
}

/// Exact integer arithmetic: a + u*x, NOT arithmetic modulo N.
/// With all inputs <= 2^512-1 the maximum is 2^1024-2^512.
fn client_exponent(a: &Scalar, u: &Scalar, x: &Scalar) -> ClientExponent {
    let mut out = [0u32; 32];
    for (i, &ui) in u.iter().enumerate() {
        let mut carry = 0;
        for (j, &xj) in x.iter().enumerate() {
            (out[i + j], carry) = mul_accumulate(ui, xj, out[i + j], carry);
        }
        // This word has not been written by an earlier multiplication row.
        out[i + 16] = carry;
    }
    let mut carry = false;
    for i in 0..16 {
        (out[i], carry) = out[i].carrying_add(a[i], carry);
    }
    for word in &mut out[16..] {
        (*word, carry) = word.carrying_add(0, carry);
    }
    debug_assert!(!carry);
    out
}

// ---- Pure-Rust arithmetic. Little-endian u32 limbs on every architecture. ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Uint([u32; LIMBS]);

impl Uint {
    const ZERO: Self = Self([0; LIMBS]);
    const ONE: Self = {
        let mut words = [0; LIMBS];
        words[0] = 1;
        Self(words)
    };

    fn is_zero(&self) -> bool {
        self.0.iter().all(|&word| word == 0)
    }

    /// Numeric parsing may remove leading zeroes; callers retain original bytes
    /// separately for hashing. Arbitrarily long inputs are reduced, not truncated.
    fn from_be_reduced(bytes: &[u8]) -> Self {
        let first = bytes.iter().position(|&b| b != 0).unwrap_or(bytes.len());
        let bytes = &bytes[first..];
        if bytes.len() <= MODULUS_BYTES {
            return Self::from_be_short(bytes);
        }

        let (head, tail) = bytes.split_at(MODULUS_BYTES);
        let mut out = Self::from_be_short(head);
        for &byte in tail {
            for bit in (0..8).rev() {
                out.shift_in_bit(((byte >> bit) & 1) as u32);
            }
        }
        out
    }

    fn from_be_short(bytes: &[u8]) -> Self {
        debug_assert!(bytes.len() <= MODULUS_BYTES);
        let mut out = Self::ZERO;
        for (word, chunk) in out.0.iter_mut().zip(bytes.rchunks(4)) {
            let mut value = 0u32;
            for &byte in chunk {
                value = (value << 8) | u32::from(byte);
            }
            *word = value;
        }
        // N > R/2, so every 3072-bit input is below 2N.
        if ge_modulus(&out.0) {
            sub_words(&mut out.0, &MODULUS.0);
        }
        out
    }

    fn shift_in_bit(&mut self, bit: u32) {
        let mut carry = bit;
        for word in &mut self.0 {
            let next = *word >> 31;
            *word = (*word << 1) | carry;
            carry = next;
        }
        if carry != 0 || ge_modulus(&self.0) {
            sub_words(&mut self.0, &MODULUS.0);
        }
    }

    fn to_be_bytes(self) -> [u8; MODULUS_BYTES] {
        let mut out = [0; MODULUS_BYTES];
        for (chunk, word) in out.chunks_exact_mut(4).zip(self.0.iter().rev()) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn to_small_vec(self) -> Result<SmallVec<MODULUS_BYTES>, SrpError> {
        let mut out = SmallVec::default();
        self.to_bytes(&mut out)?;
        Ok(out)
    }

    /// Match BN_bn2bin: zero has an empty encoding. Check capacity before
    /// touching out so an undersized buffer remains unchanged on error.
    fn to_bytes<const N: usize>(self, out: &mut SmallVec<N>) -> Result<(), SrpError> {
        let required = self
            .0
            .iter()
            .rposition(|&word| word != 0)
            .map_or(0, |top| top * 4 + 4 - self.0[top].leading_zeros() as usize / 8);
        if required > N {
            return Err(BufferTooSmall { required, capacity: N }.into());
        }
        for (index, byte) in out.bytes[..required].iter_mut().enumerate() {
            let from_end = required - 1 - index;
            *byte = (self.0[from_end / 4] >> (8 * (from_end % 4))) as u8;
        }
        out.len = required;
        Ok(())
    }

    #[inline]
    fn add_mod(&self, rhs: &Self) -> Self {
        let mut out = Self::ZERO;
        let mut carry = false;
        for i in 0..LIMBS {
            (out.0[i], carry) = self.0[i].carrying_add(rhs.0[i], carry);
        }
        if carry || ge_modulus(&out.0) {
            sub_words(&mut out.0, &MODULUS.0);
        }
        out
    }

    #[inline]
    fn sub_mod(&self, rhs: &Self) -> Self {
        let mut out = *self;
        if sub_words(&mut out.0, &rhs.0) != 0 {
            let mut carry = false;
            for (word, &n) in out.0.iter_mut().zip(MODULUS.0.iter()) {
                (*word, carry) = word.carrying_add(n, carry);
            }
            // The wrapping carry cancels the borrow from the subtraction.
        }
        out
    }

    /// Multiply a canonical residue by 5; retain the carry above bit 3071.
    /// This also multiplies a Montgomery-encoded value by ordinary integer 5.
    #[inline]
    fn times_five(&mut self) {
        let mut high = 0;
        for word in &mut self.0 {
            (*word, high) = mul_accumulate(*word, 5, 0, high);
        }
        // The full result is < 5N, so at most four subtractions are needed.
        while high != 0 || ge_modulus(&self.0) {
            let borrow = sub_words(&mut self.0, &MODULUS.0);
            high -= borrow;
        }
    }
}

#[inline(always)]
fn mul_accumulate(a: u32, b: u32, acc: u32, carry: u32) -> (u32, u32) {
    a.carrying_mul_add(b, carry, acc)
}

#[inline]
fn ge_modulus(words: &[u32; LIMBS]) -> bool {
    for (&word, &n) in words.iter().zip(MODULUS.0.iter()).rev() {
        if word != n {
            return word > n;
        }
    }
    true
}

/// Return the borrow as 0 or 1. Wrap the result at 3072 bits.
#[inline]
fn sub_words(lhs: &mut [u32; LIMBS], rhs: &[u32; LIMBS]) -> u32 {
    let mut borrow = false;
    for (left, &right) in lhs.iter_mut().zip(rhs.iter()) {
        (*left, borrow) = left.borrowing_sub(right, borrow);
    }
    u32::from(borrow)
}

/// a*b/R mod N, for canonical a,b<N and R=2^3072.
///
/// Fused multiplication/reduction with two independent carry chains. Here
/// N[0]=2^32-1, hence -N[0]^-1 mod 2^32 = 1. If s is the low product word,
/// q=s and q*N[0]+s=q*2^32, so the first reduction word needs no multiply.
///
/// After each outer iteration T=(old_T+a*b_i+q*N)/2^32 < a+N < 2N.
/// Keep the 97th word until final subtraction; discarding it corrupts results.
fn montgomery_mul(a: &Uint, b: &Uint) -> Uint {
    let mut t = [0u32; LIMBS + 1];
    for &bi in &b.0 {
        let (q, mut carry_a) = mul_accumulate(a.0[0], bi, t[0], 0);
        let mut carry_n = q;
        let mut j = 1;
        while j < LIMBS {
            let (s, next_a) = mul_accumulate(a.0[j], bi, t[j], carry_a);
            carry_a = next_a;
            (t[j - 1], carry_n) = mul_accumulate(MODULUS.0[j], q, s, carry_n);
            j += 1;
        }
        let tail = u64::from(t[LIMBS]) + u64::from(carry_a) + u64::from(carry_n);
        t[LIMBS - 1] = tail as u32;
        t[LIMBS] = (tail >> 32) as u32;
    }

    let mut out = Uint::ZERO;
    out.0.copy_from_slice(&t[..LIMBS]);
    if t[LIMBS] != 0 || ge_modulus(&out.0) {
        let borrow = sub_words(&mut out.0, &MODULUS.0);
        debug_assert_eq!(t[LIMBS], borrow);
    }
    out
}

/// a^2/R mod N for canonical a<N. The exact square uses each off-diagonal
/// product once, doubles their sum, then adds the diagonal squares.
fn montgomery_square(a: &Uint) -> Uint {
    montgomery_square_with(a, |words| Uint(*words))
}

fn montgomery_square_into(out: &mut Uint, a: &Uint) {
    montgomery_square_with(a, |words| out.0.copy_from_slice(words));
}

// Specialize result delivery: returning a Uint must not require zeroing an
// output buffer, while the generator writes directly to its next accumulator.
fn montgomery_square_with<T>(a: &Uint, finish: impl FnOnce(&[u32; LIMBS]) -> T) -> T {
    let mut t = [0u32; LIMBS * 2];
    for i in 0..LIMBS {
        // Advance both slices together so LLVM needs only the current base
        // addresses while processing each group of eight dependent MACs.
        let ai = a.0[i];
        let mut carry = 0;
        let mut source = &a.0[i + 1..];
        let mut dest = &mut t[2 * i + 1..i + LIMBS];
        while source.len() >= 8 {
            let (src, source_rest) = source.split_at(8);
            let (dst, dest_rest) = dest.split_at_mut(8);
            macro_rules! cross {
                ($j:expr) => {
                    (dst[$j], carry) = mul_accumulate(ai, src[$j], dst[$j], carry);
                };
            }
            cross!(0);
            cross!(1);
            cross!(2);
            cross!(3);
            cross!(4);
            cross!(5);
            cross!(6);
            cross!(7);
            source = source_rest;
            dest = dest_rest;
        }
        for (&src, dst) in source.iter().zip(dest.iter_mut()) {
            (*dst, carry) = mul_accumulate(ai, src, *dst, carry);
        }
        // Earlier rows end at most at i+LIMBS-1, so this word is untouched.
        t[i + LIMBS] = carry;
    }

    let mut shift_carry = 0;
    for word in &mut t {
        let next = *word >> 31;
        *word = (*word << 1) | shift_carry;
        shift_carry = next;
    }
    debug_assert_eq!(shift_carry, 0);

    let mut add_carry = false;
    for i in 0..LIMBS {
        let (low, high) = mul_accumulate(a.0[i], a.0[i], 0, 0);
        (t[2 * i], add_carry) = t[2 * i].carrying_add(low, add_carry);
        (t[2 * i + 1], add_carry) = t[2 * i + 1].carrying_add(high, add_carry);
    }
    debug_assert!(!add_carry);

    let mut high = 0u32;
    for i in 0..LIMBS {
        // N[0] == -1 mod 2^32: t[i]+q*N[0] = q*2^32.
        let q = t[i];
        let mut carry = q;
        macro_rules! reduce {
            ($j:expr) => {
                (t[i + $j], carry) = mul_accumulate(q, MODULUS.0[$j], t[i + $j], carry);
            };
        }
        let mut j = 1;
        while j < LIMBS - 7 {
            reduce!(j);
            reduce!(j + 1);
            reduce!(j + 2);
            reduce!(j + 3);
            reduce!(j + 4);
            reduce!(j + 5);
            reduce!(j + 6);
            reduce!(j + 7);
            j += 8;
        }
        // There are 95 reduction words: eleven groups of eight, then seven.
        reduce!(LIMBS - 7);
        reduce!(LIMBS - 6);
        reduce!(LIMBS - 5);
        reduce!(LIMBS - 4);
        reduce!(LIMBS - 3);
        reduce!(LIMBS - 2);
        reduce!(LIMBS - 1);
        // The preceding row's overflow lands at this top word. Keeping it
        // separate avoids a carry-propagation loop through the upper buffer.
        let tail = u64::from(t[i + LIMBS]) + u64::from(carry) + u64::from(high);
        t[i + LIMBS] = tail as u32;
        high = (tail >> 32) as u32;
    }

    let words: &mut [u32; LIMBS] = (&mut t[LIMBS..]).try_into().unwrap();
    if high != 0 || ge_modulus(words) {
        let borrow = sub_words(words, &MODULUS.0);
        debug_assert_eq!(high, borrow);
    }
    finish(words)
}

/// The wrapped Uint stores x*R mod N. All arithmetic stays in this domain
/// throughout arithmetic and serialization; no heap allocation is needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mont(Uint);

impl Mont {
    #[inline]
    fn encode(value: &Uint) -> Self {
        Self(montgomery_mul(value, &R_SQUARED))
    }

    #[inline]
    fn decode(&self) -> Uint {
        montgomery_mul(&self.0, &Uint::ONE)
    }

    #[inline]
    fn mul(&self, rhs: &Self) -> Self {
        Self(montgomery_mul(&self.0, &rhs.0))
    }

    #[inline]
    fn square(&self) -> Self {
        Self(montgomery_square(&self.0))
    }

    #[inline]
    fn add(&self, rhs: &Self) -> Self {
        Self(self.0.add_mod(&rhs.0))
    }

    #[inline]
    fn sub(&self, rhs: &Self) -> Self {
        Self(self.0.sub_mod(&rhs.0))
    }

    /// VARIABLE-TIME sliding window. Exponent limb count is independent of N.
    fn pow(&self, exponent: &[u32]) -> Self {
        let bits = exponent_bits(exponent);
        if bits == 0 {
            return MONT_ONE;
        }
        if bits > 671 {
            self.pow_window::<32>(exponent, bits, 6)
        } else if bits > 239 {
            self.pow_window::<16>(exponent, bits, 5)
        } else if bits > 79 {
            self.pow_window::<8>(exponent, bits, 4)
        } else if bits > 23 {
            self.pow_window::<4>(exponent, bits, 3)
        } else {
            self.pow_window::<1>(exponent, bits, 1)
        }
    }

    fn pow_window<const TABLE: usize>(&self, exponent: &[u32], bits: usize, window: usize) -> Self {
        let mut odd = [Self(Uint::ZERO); TABLE];
        odd[0] = *self;
        if TABLE > 1 {
            let squared = self.square();
            for i in 1..TABLE {
                odd[i] = odd[i - 1].mul(&squared);
            }
        }

        // Initialize directly from the leading window, avoiding work on one.
        let (mut position, value) = exponent_window(exponent, bits, window);
        let mut acc = odd[value >> 1];
        while position != 0 {
            if !exponent_bit(exponent, position - 1) {
                acc = acc.square();
                position -= 1;
                continue;
            }
            let (low, value) = exponent_window(exponent, position, window);
            for _ in low..position {
                acc = acc.square();
            }
            acc = acc.mul(&odd[value >> 1]);
            position = low;
        }
        acc
    }
}

#[inline]
fn exponent_bits(exponent: &[u32]) -> usize {
    for (i, &word) in exponent.iter().enumerate().rev() {
        if word != 0 {
            return i * 32 + 32 - word.leading_zeros() as usize;
        }
    }
    0
}

#[inline(always)]
fn exponent_bit(exponent: &[u32], bit: usize) -> bool {
    (exponent[bit / 32] >> (bit % 32)) & 1 != 0
}

/// end is exclusive and bit end-1 is known to be set. Return an odd window.
#[inline]
fn exponent_window(exponent: &[u32], end: usize, width: usize) -> (usize, usize) {
    let mut low = end.saturating_sub(width);
    while !exponent_bit(exponent, low) {
        low += 1;
    }
    let mut value = 0;
    for bit in (low..end).rev() {
        value = (value << 1) | usize::from(exponent_bit(exponent, bit));
    }
    (low, value)
}

/// Specialized 5^e. The set-bit step is O(96), not a full 96x96 multiply.
/// Multiplying a Montgomery residue by ordinary 5 keeps it in that domain.
fn pow_generator(exponent: &Scalar) -> Mont {
    let bits = exponent_bits(exponent);
    if bits == 0 {
        return MONT_ONE;
    }
    let mut first = G_MONT.0;
    let mut second = Uint::ZERO;
    let (mut acc, mut next) = (&mut first, &mut second);
    for bit in (0..bits - 1).rev() {
        montgomery_square_into(next, acc);
        // Swap references so the next square consumes the preceding output
        // without copying a 384-byte residue between iterations.
        mem::swap(&mut acc, &mut next);
        if exponent_bit(exponent, bit) {
            acc.times_five();
        }
    }
    Mont(*acc)
}

// Fixed constants and self-contained tests follow in this same file.

// RFC 3526 section 4 prime; g=5 as required by this SRP group.
// Little-endian limb constants, independently checked against Python and OpenSSL.
const MODULUS: Uint = Uint([
    0xffffffff, 0xffffffff, 0xa93ad2ca, 0x4b82d120, 0xe0fd108e, 0x43db5bfc, 0x74e5ab31, 0x08e24fa0, 0xbad946e2, 0x770988c0, 0x7a615d6c,
    0xbbe11757, 0x177b200c, 0x521f2b18, 0x3ec86a64, 0xd8760273, 0xd98a0864, 0xf12ffa06, 0x1ad2ee6b, 0xcee3d226, 0x4a25619d, 0x1e8c94e0,
    0xdb0933d7, 0xabf5ae8c, 0xa6e1e4c7, 0xb3970f85, 0x5d060c7d, 0x8aea7157, 0x58dbef0a, 0xecfb8504, 0xdf1cba64, 0xa85521ab, 0x04507a33,
    0xad33170d, 0x8aaac42d, 0x15728e5a, 0x98fa0510, 0x15d22618, 0xea956ae5, 0x3995497c, 0x95581718, 0xde2bcbf6, 0x6f4c52c9, 0xb5c55df0,
    0xec07a28f, 0x9b2783a2, 0x180e8603, 0xe39e772c, 0x2e36ce3b, 0x32905e46, 0xca18217c, 0xf1746c08, 0x4abc9804, 0x670c354e, 0x7096966d,
    0x9ed52907, 0x208552bb, 0x1c62f356, 0xdca3ad96, 0x83655d23, 0xfd24cf5f, 0x69163fa8, 0x1c55d39a, 0x98da4836, 0xa163bf05, 0xc2007cb8,
    0xece45b3d, 0x49286651, 0x7c4b1fe6, 0xae9f2411, 0x5a899fa5, 0xee386bfb, 0xf406b7ed, 0x0bff5cb6, 0xa637ed6b, 0xf44c42e9, 0x625e7ec6,
    0xe485b576, 0x6d51c245, 0x4fe1356d, 0xf25f1437, 0x302b0a6d, 0xcd3a431b, 0xef9519b3, 0x8e3404dd, 0x514a0879, 0x3b139b22, 0x020bbea6,
    0x8a67cc74, 0x29024e08, 0x80dc1cd1, 0xc4c6628b, 0x2168c234, 0xc90fdaa2, 0xffffffff, 0xffffffff,
]);

const R_SQUARED: Uint = Uint([
    0x38d241cd, 0x2697ca91, 0x60e7f138, 0x3587f069, 0xe5c1db66, 0x4f30b920, 0xb15ba577, 0x95823215, 0x64894d96, 0x4335aacb, 0x3c6ed6a3,
    0xae128402, 0xfa8406ab, 0xfc1187a5, 0x15b17ffa, 0x682aab9a, 0x26e335d7, 0xbc2b64cf, 0xabb0b76a, 0x8aa61391, 0xe41a52b2, 0x1ef22571,
    0xa993d147, 0x1d93075a, 0xa77dedda, 0xfea5187f, 0x443561c6, 0xaf80d4b5, 0x83df2859, 0xb186424b, 0x8a59bc7f, 0x1caefc18, 0x1d18f0c8,
    0x1b9d0127, 0xc3c0b3f4, 0x3efef29d, 0x08108c0c, 0x785483c6, 0x56e88b53, 0x4f127682, 0x38d6fcdd, 0xbfd961d5, 0x78024208, 0xb41a05f0,
    0x563706fb, 0x19cc8d59, 0x6ecc4987, 0x5a7795d8, 0x439f12eb, 0x9a678bf4, 0xc043f99c, 0x7cda502e, 0x61e37f74, 0x0672a33d, 0xefc802af,
    0x19c2883e, 0x670d9c6f, 0x7ded489e, 0x2c4b8e90, 0xa73d0103, 0xd5965134, 0x8c6cbd34, 0xd85b0a83, 0x77a5c747, 0x16fd7568, 0x109d099e,
    0xbc8d5e9e, 0xa5daf736, 0x24b7e495, 0x7139d0ab, 0x5da184d5, 0x49cd9d70, 0x571f2c1c, 0x2276cb40, 0xdc396086, 0xaf0ec45c, 0xc27fdd33,
    0xaa05da05, 0x67db7edc, 0x9875d4c1, 0x9fbf543f, 0x5caa6900, 0xf28de772, 0xfa022336, 0x648bee54, 0xfae1cd10, 0x69695c75, 0x2ad479fe,
    0x5542f96c, 0x84895a7c, 0xe0669e0f, 0xa332e8e3, 0x31ad0295, 0x44c4e4e4, 0x51df35da, 0x5ac8b4fb,
]);

const MONT_ONE: Mont = Mont(Uint([
    0x00000001, 0x00000000, 0x56c52d35, 0xb47d2edf, 0x1f02ef71, 0xbc24a403, 0x8b1a54ce, 0xf71db05f, 0x4526b91d, 0x88f6773f, 0x859ea293,
    0x441ee8a8, 0xe884dff3, 0xade0d4e7, 0xc137959b, 0x2789fd8c, 0x2675f79b, 0x0ed005f9, 0xe52d1194, 0x311c2dd9, 0xb5da9e62, 0xe1736b1f,
    0x24f6cc28, 0x540a5173, 0x591e1b38, 0x4c68f07a, 0xa2f9f382, 0x75158ea8, 0xa72410f5, 0x13047afb, 0x20e3459b, 0x57aade54, 0xfbaf85cc,
    0x52cce8f2, 0x75553bd2, 0xea8d71a5, 0x6705faef, 0xea2dd9e7, 0x156a951a, 0xc66ab683, 0x6aa7e8e7, 0x21d43409, 0x90b3ad36, 0x4a3aa20f,
    0x13f85d70, 0x64d87c5d, 0xe7f179fc, 0x1c6188d3, 0xd1c931c4, 0xcd6fa1b9, 0x35e7de83, 0x0e8b93f7, 0xb54367fb, 0x98f3cab1, 0x8f696992,
    0x612ad6f8, 0xdf7aad44, 0xe39d0ca9, 0x235c5269, 0x7c9aa2dc, 0x02db30a0, 0x96e9c057, 0xe3aa2c65, 0x6725b7c9, 0x5e9c40fa, 0x3dff8347,
    0x131ba4c2, 0xb6d799ae, 0x83b4e019, 0x5160dbee, 0xa576605a, 0x11c79404, 0x0bf94812, 0xf400a349, 0x59c81294, 0x0bb3bd16, 0x9da18139,
    0x1b7a4a89, 0x92ae3dba, 0xb01eca92, 0x0da0ebc8, 0xcfd4f592, 0x32c5bce4, 0x106ae64c, 0x71cbfb22, 0xaeb5f786, 0xc4ec64dd, 0xfdf44159,
    0x7598338b, 0xd6fdb1f7, 0x7f23e32e, 0x3b399d74, 0xde973dcb, 0x36f0255d, 0x00000000, 0x00000000,
]));

const G_MONT: Mont = Mont(Uint([
    0x00000005, 0x00000000, 0xb1d9e209, 0x8671ea5c, 0x9b0ead38, 0xacb7340f, 0xb783a809, 0xd39471dd, 0x59c19d95, 0xacd0543c, 0x9c192ce1,
    0x549a8b4a, 0x8a985fc0, 0x65642887, 0xc615ec0a, 0xc5b1f3bf, 0xc04dd607, 0x4a101ddd, 0x79e157e4, 0xf58ce541, 0x8d4517ea, 0x6741179e,
    0xb8d1fccc, 0xa433973f, 0xbd968819, 0x7e0cb263, 0x2ee1c18b, 0x496bc94b, 0x43b454cb, 0x5f1666ea, 0xa4705c07, 0xb65657a4, 0xea6d9cfd,
    0x9e008cbe, 0x4aaa2b1b, 0x94c3383b, 0x031de6af, 0x92e54185, 0x6b14e986, 0xe015908f, 0x15478c86, 0xa925042f, 0xd382620e, 0x73252a4d,
    0x63d9d331, 0xf83a6dd1, 0x87b761ed, 0x8de7ac23, 0x18edf8d4, 0x032e28a1, 0x0d875893, 0x48b9e3d4, 0x8a5107e7, 0xfcc2f578, 0xcd0f0fdc,
    0xe5d632da, 0x5d656255, 0x72113f51, 0xb0cd9c11, 0x6f052e4c, 0x0e47f322, 0xf290c1b3, 0x7252ddfb, 0x03bc96f1, 0xd90d44e4, 0x35fd9064,
    0x5f8a37cb, 0x92360066, 0x92886080, 0x96e44ba8, 0x3b4fe1c3, 0x58e5e417, 0x3bde685a, 0xc403306d, 0xc0e85ce8, 0x3a82b16f, 0x1427861d,
    0x896374b0, 0xdd6734a2, 0x7099f4dc, 0x44249aeb, 0x0f28cbda, 0xfddcb078, 0x52167f7c, 0x38fbe7aa, 0x698dd5a0, 0xd89df854, 0xf5c546c0,
    0x4bf901bb, 0x32f479d5, 0x7bb36fea, 0x28201346, 0x58f434f8, 0x12b0bad5, 0x00000001, 0x00000000,
]));

const K_MONT: Mont = Mont(Uint([
    0x85adca70, 0x16bf5f07, 0xfac3bb24, 0xbc4ca967, 0xfd69ba2a, 0xc27503d6, 0x3d4732bc, 0xe6a09c69, 0xdabfee9f, 0x1f9a8326, 0xb410355a,
    0x0f07ac1e, 0xb403b5ed, 0x3738f593, 0x7803b0e6, 0x59f23a53, 0x2507b544, 0xe2725c71, 0xd9a66b33, 0xf91afa22, 0x6a528661, 0xb7250065,
    0xbf962f8f, 0xdd9ab358, 0x6e0b3198, 0xfa3311ae, 0xa61ac8bc, 0x589fb29a, 0xf4b90489, 0xa8e76b6f, 0xf0947b8a, 0x15ac66ef, 0x562c287a,
    0xfa880ea2, 0x7721ed96, 0x262b1670, 0x6e57dcfc, 0xf8642ab8, 0x7d02f930, 0xf7a5d9d2, 0x20eb699f, 0x9a491a30, 0x99a60216, 0x9b647663,
    0x5e57fe83, 0x022d9b35, 0x1c437f02, 0x280a5f23, 0x83ddec5b, 0x8af54ad6, 0x39ca6d43, 0x7710b525, 0xa1f86261, 0xa13549f0, 0xd075f458,
    0xaf86f6c3, 0xe95ed327, 0x6c8b0919, 0xafbf9b5b, 0x3e3ba403, 0x883decdc, 0x5efd1fbf, 0x7c9384a4, 0xaa5b5ba7, 0x38cafc8d, 0x0de01b53,
    0xe868b562, 0xf0c6ad81, 0xc27b4903, 0x1a24a93e, 0x1bb9864c, 0x736184df, 0x33f96e27, 0x8f04126b, 0x6da2eaad, 0x5edacb82, 0xd71cda2a,
    0x28d40a7b, 0xad655d49, 0x4b7959fd, 0xd4ca9354, 0xbe97e5a0, 0xab2e2734, 0x263dbf16, 0xe5e6af64, 0x3a4c8ab3, 0x3987da8e, 0x406c3d6b,
    0xc0ba802b, 0xbcb92536, 0xa9eada45, 0x3bad0781, 0xdb912328, 0x2b23b034, 0xda398751, 0xac414d96,
]));

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    fn unhex(s: &str) -> Vec<u8> {
        assert_eq!(s.len() % 2, 0);
        s.as_bytes()
            .chunks_exact(2)
            .map(|pair| {
                let digit = |b: u8| match b {
                    b'0'..=b'9' => b - b'0',
                    b'a'..=b'f' => b - b'a' + 10,
                    _ => panic!("invalid test hex"),
                };
                (digit(pair[0]) << 4) | digit(pair[1])
            })
            .collect()
    }

    fn assert_digest(bytes: &[u8], expected: &str) {
        assert_eq!(sha512_parts(&[bytes]).as_slice(), unhex(expected));
    }

    #[test]
    fn small_vec_serialization_preserves_minimal_big_endian() {
        let mut empty = SmallVec::<0>::default();
        Uint::ZERO.to_bytes(&mut empty).unwrap();
        assert!(empty.is_empty());
        let empty_vec: Vec<u8> = empty.into();
        assert!(empty_vec.is_empty());

        let mut number = Uint::ZERO;
        number.0[0] = 0x0000_0304;
        number.0[1] = 0x0000_0102;
        let mut bytes = SmallVec::<6>::default();
        number.to_bytes(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 6);
        assert_eq!(bytes.as_ref(), &[1, 2, 0, 0, 3, 4]);
        let heap: Vec<u8> = bytes.into();
        assert_eq!(heap, [1, 2, 0, 0, 3, 4]);

        let mut full = SmallVec::<MODULUS_BYTES>::default();
        Uint([u32::MAX; LIMBS]).to_bytes(&mut full).unwrap();
        assert_eq!(full.len(), MODULUS_BYTES);
        assert_eq!(full.as_ref(), &[0xff; MODULUS_BYTES]);
    }

    #[test]
    fn small_vec_serialization_reports_overflow_without_modifying_output() {
        let mut out = SmallVec::<1>::default();
        Uint::ONE.to_bytes(&mut out).unwrap();
        let mut too_large = Uint::ZERO;
        too_large.0[0] = 256;
        assert_eq!(
            too_large.to_bytes(&mut out),
            Err(SrpError::BufferTooSmall(BufferTooSmall { required: 2, capacity: 1 }))
        );
        assert_eq!(out.as_ref(), &[1]);
        Uint::ZERO.to_bytes(&mut out).unwrap();
        assert!(out.is_empty());

        let mut empty = SmallVec::<0>::default();
        assert_eq!(
            Uint::ONE.to_bytes(&mut empty),
            Err(SrpError::BufferTooSmall(BufferTooSmall { required: 1, capacity: 0 }))
        );
        assert!(empty.is_empty());
    }

    #[test]
    fn multiply_accumulate_retains_both_halves_at_maximum() {
        assert_eq!(mul_accumulate(u32::MAX, u32::MAX, u32::MAX, u32::MAX), (u32::MAX, u32::MAX));
        assert_eq!(mul_accumulate(0, u32::MAX, 17, 23), (40, 0));
    }

    #[test]
    fn montgomery_parameters_and_modular_boundaries() {
        assert_eq!(Mont::encode(&Uint::ONE), MONT_ONE);
        assert_eq!(MONT_ONE.decode(), Uint::ONE);
        assert_eq!(G_MONT.decode().to_small_vec().unwrap().as_ref(), &[5]);
        let mut padded_g = [0u8; MODULUS_BYTES];
        padded_g[MODULUS_BYTES - 1] = 5;
        let expected_k = sha512_parts(&[&MODULUS.to_small_vec().unwrap(), &padded_g]);
        assert_eq!(K_MONT.decode().to_small_vec().unwrap().as_ref(), expected_k);

        let mut minus_one = MODULUS;
        sub_words(&mut minus_one.0, &Uint::ONE.0);
        let m = Mont::encode(&minus_one);
        assert_eq!(m.square().decode(), Uint::ONE);
        assert_eq!(minus_one.add_mod(&Uint::ONE), Uint::ZERO);
        assert_eq!(Uint::ZERO.sub_mod(&Uint::ONE), minus_one);
        assert_eq!(
            Uint::ONE
                .sub_mod(&minus_one)
                .to_small_vec()
                .unwrap()
                .as_ref(),
            &[2]
        );
        let mut minus_five = minus_one;
        for _ in 0..4 {
            sub_words(&mut minus_five.0, &Uint::ONE.0);
        }
        minus_one.times_five();
        assert_eq!(minus_one, minus_five);
    }

    #[test]
    fn maximum_client_exponent_fits_exactly_in_1024_bits() {
        let max = [u32::MAX; 16];
        let exponent = client_exponent(&max, &max, &max);
        assert_eq!(&exponent[..16], &[0; 16]);
        assert_eq!(&exponent[16..], &[u32::MAX; 16]);
    }

    #[test]
    fn zero_and_zero_exponents_match_openssl() {
        assert!(Uint::ZERO.to_small_vec().unwrap().is_empty());
        let zero = Mont::encode(&Uint::ZERO);
        assert_eq!(zero.pow(&[]).decode(), Uint::ONE);
        assert_eq!(zero.pow(&[0; 16]).decode(), Uint::ONE);
        assert_eq!(zero.pow(&[1]).decode(), Uint::ZERO);
        assert_eq!(pow_generator(&[0; 16]).decode(), Uint::ONE);
    }

    #[test]
    fn generator_pow_matches_general_pow_across_buffer_parities() {
        let mut highest_bit = [0; 16];
        highest_bit[15] = 1 << 31;
        for exponent in [
            [0; 16],
            [1; 16],
            [u32::MAX; 16],
            [0x5555_5555; 16],
            [0xaaaa_aaaa; 16],
            [0x1234_5678; 16],
            highest_bit,
        ] {
            assert_eq!(pow_generator(&exponent), G_MONT.pow(&exponent));
        }
        for low_word in 1..=4 {
            let mut exponent = [0; 16];
            exponent[0] = low_word;
            assert_eq!(pow_generator(&exponent), G_MONT.pow(&exponent));
        }
    }

    #[test]
    fn zero_private_exponent_produces_padded_one() {
        let mut expected = [0; 384];
        expected[383] = 1;
        assert_eq!(Client::new().compute_public_ephemeral(&[0; 64]).unwrap(), expected);
    }

    // Fixed known-answer fingerprints: Python int/hashlib, independently checked
    // against libcrypto's BN routines. These are NOT derived by this backend.
    #[test]
    fn supplied_pair_setup_examples_match_reference() {
        let vectors: &[(u8, u8, u8, &str, &str, &str, &str)] = &[
            (
                0x11,
                0x22,
                0x33,
                "b664707c875057f2eaa2566610e409f1326bda560b8812de9967d85bd3f07e7238082b7e24387c9c7adc3bf79eaf332e6251e20cabe139001d88401b74fb561f",
                "19884ad0486935bdb6667975060f9f3346b1f169cb7bdfcc365d71a9b48b03fb10e5bb4ee53ad982f6e6369424a4caf9ecd9ec92466e470ef708f1cea9cace81",
                "9afcaea67d879425c89c1a3dfd19b6fafc15c6ef2dd19ff37b4276d872ed6c95c284c30fe4b3c80c3f32f35c56fa7d2976e7df05654a89bb545c0d1fb5854653",
                "66196c0603845485b91179449902502f5bcc165bed252c977ca612f48c95e2ec87655e03aebae4aa8b582e5740aed4eec53dc4a7dde97468efe64f487ac7f4f0",
            ),
            (
                0x44,
                0x55,
                0x66,
                "7f06a25ee33e03481e33aee92418caee215b3e4fc17996a969371755de437cdfa12efcb629016bb1f0740f893699abe5ccf867aa73ea0131a455b27745493ab6",
                "818319bf259a3d54d591be49d7a73cb2f31c83d132e9607de686f95cd2e70c5d3463d6fd99b6a3d842fa307b43e306be106508b2c249b3ee49128dc9d1033102",
                "ad3ae37841cecd362fdc26fd4ea3d60d991269320129e3541c4a76cd610ed0c5bcf444a0111020ef32ea91328531b1adacb7eb213530b6e5c1d81465031ac965",
                "224e6e3ac750c3d72cc0bee00154153503f857d8f7141d7615e7000a4fa66f696b7834a75ae6302b99467eb3eceba532a72ba495687bc8bcf1fe149637b3d872",
            ),
        ];
        for &(salt, a, b, v_hash, a_hash, b_hash, s_hash) in vectors {
            let client = Client::new();
            let server = Server::new();
            let a = [a; 64];
            let b = [b; 64];
            let salt = [salt; 16];
            let verifier = client
                .compute_verifier(b"Pair-Setup", b"3939", &salt)
                .unwrap();
            let a_pub = client.compute_public_ephemeral(&a).unwrap();
            let b_pub = server.compute_public_ephemeral(&b, &verifier).unwrap();
            assert_digest(&verifier, v_hash);
            assert_digest(&a_pub, a_hash);
            assert_digest(&b_pub, b_hash);
            let ck = client
                .process_reply(&a, b"Pair-Setup", b"3939", &salt, &b_pub)
                .unwrap();
            let sk = server
                .process_reply_legacy_with_b_pub(&b, &verifier, &a_pub, &b_pub)
                .unwrap();
            let legacy = server.process_reply_legacy(&b, &verifier, &a_pub).unwrap();
            assert_digest(ck.key(), s_hash);
            assert_digest(sk.key(), s_hash);
            assert_digest(legacy.key(), s_hash);
        }
    }

    #[test]
    fn noncanonical_input_reduction_preserves_numeric_value() {
        let mut n_plus_one: Vec<u8> = MODULUS.to_small_vec().unwrap().into();
        for b in n_plus_one.iter_mut().rev() {
            let (next, carry) = b.overflowing_add(1);
            *b = next;
            if !carry {
                break;
            }
        }
        let mut overlong = vec![0; 100];
        overlong.extend_from_slice(&n_plus_one);
        assert_eq!(Uint::from_be_reduced(&overlong), Uint::ONE);
        assert!(validate_pub(&Uint::from_be_reduced(&MODULUS.to_small_vec().unwrap())).is_err());
        assert!(validate_pub(&Uint::from_be_reduced(&[])).is_err());
        assert!(validate_pub(&Uint::from_be_reduced(&overlong)).is_ok());
        let server = Server::new();
        assert_eq!(
            server
                .compute_public_ephemeral(&[0x22; 64], &overlong)
                .unwrap(),
            server.compute_public_ephemeral(&[0x22; 64], &[1]).unwrap(),
        );
    }

    #[test]
    #[ignore = "manual target benchmark; run with --release --ignored --nocapture"]
    fn poc_benchmark() {
        use core::hint::black_box;
        use std::time::Instant;
        let client = Client::new();
        let server = Server::new();
        let a = [0x22; 64];
        let b = [0x33; 64];
        let salt = [0x11; 16];
        let verifier = client
            .compute_verifier(b"Pair-Setup", b"3939", &salt)
            .unwrap();
        let a_pub = client.compute_public_ephemeral(&a).unwrap();
        let b_pub = server.compute_public_ephemeral(&b, &verifier).unwrap();
        const RUNS: u32 = 8;
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(client.compute_public_ephemeral(black_box(&a)).unwrap());
        }
        std::println!("g^a: {:?}/operation", start.elapsed() / RUNS);
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(
                client
                    .process_reply(black_box(&a), b"Pair-Setup", b"3939", &salt, black_box(&b_pub))
                    .unwrap(),
            );
        }
        std::println!("client process_reply: {:?}/operation", start.elapsed() / RUNS);
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(
                server
                    .process_reply_legacy_with_b_pub(black_box(&b), &verifier, black_box(&a_pub), &b_pub)
                    .unwrap(),
            );
        }
        std::println!("server with_b_pub: {:?}/operation", start.elapsed() / RUNS);
    }
}

#[cfg(test)]
mod square_experiment {
    extern crate std;

    use super::*;
    use std::hint::black_box;
    use std::time::Instant;
    use std::vec::Vec;

    fn square_seed() -> Uint {
        Uint::from_be_reduced(&[0xa7; MODULUS_BYTES])
    }

    fn check_square(input: Uint, label: &str) {
        assert_eq!(montgomery_square(&input), montgomery_mul(&input, &input), "{label}");
    }

    #[test]
    fn specialized_square_matches_multiplication_on_edges_and_1024_random_residues() {
        check_square(Uint::ZERO, "zero");
        check_square(Uint::ONE, "one");
        check_square(MONT_ONE.0, "encoded one");
        for low in [1u32, 2, 0xffff_ffff] {
            let mut n_minus = MODULUS;
            let mut small = Uint::ZERO;
            small.0[0] = low;
            assert_eq!(sub_words(&mut n_minus.0, &small.0), 0);
            check_square(n_minus, "N minus small");
        }
        for pattern in [0xffu8, 0xfe, 0x80, 0x7f, 0xaa, 0x55, 0x01] {
            check_square(Uint::from_be_reduced(&[pattern; MODULUS_BYTES]), "repeated byte");
        }
        for limb in 0..LIMBS {
            let mut near_ones = [u32::MAX; LIMBS];
            near_ones[limb] = 0;
            if ge_modulus(&near_ones) {
                sub_words(&mut near_ones, &MODULUS.0);
            }
            check_square(Uint(near_ones), "all ones except one zero limb");
            let mut single = [0; LIMBS];
            single[limb] = u32::MAX;
            check_square(Uint(single), "single full limb");
        }
        let mut rng = 0xb8f4_63c1_92a7_5ed9u64;
        for row in 0..1024 {
            let mut value = [0; LIMBS];
            for word in &mut value {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                *word = (rng ^ (rng >> 32)) as u32;
            }
            if ge_modulus(&value) {
                sub_words(&mut value, &MODULUS.0);
            }
            assert_eq!(
                montgomery_square(&Uint(value)),
                montgomery_mul(&Uint(value), &Uint(value)),
                "random row {row}"
            );
        }
    }

    #[inline(never)]
    fn old_square(input: &Uint) -> Uint {
        montgomery_mul(input, input)
    }

    #[inline(never)]
    fn new_square(input: &Uint) -> Uint {
        montgomery_square(input)
    }

    #[inline(never)]
    fn chained_kernel(kernel: fn(&Uint) -> Uint, seed: Uint, count: usize) -> (u128, Uint) {
        let mut value = black_box(seed);
        let start = Instant::now();
        for _ in 0..count {
            value = kernel(black_box(&value));
        }
        black_box(value);
        (start.elapsed().as_nanos(), value)
    }

    #[test]
    #[ignore]
    fn specialized_square_chained_benchmark() {
        const ITERATIONS: usize = 10_000;
        const ROUNDS: usize = 7;
        let seed = square_seed();
        let (warm_old, old_final) = chained_kernel(old_square, seed, 200);
        let (warm_new, new_final) = chained_kernel(new_square, seed, 200);
        assert_eq!(old_final, new_final);
        black_box((warm_old, warm_new));
        let mut old_samples = Vec::with_capacity(ROUNDS);
        let mut new_samples = Vec::with_capacity(ROUNDS);
        for round in 0..ROUNDS {
            let (old, new) = if round % 2 == 0 {
                let old = chained_kernel(old_square, seed, ITERATIONS);
                let new = chained_kernel(new_square, seed, ITERATIONS);
                (old, new)
            } else {
                let new = chained_kernel(new_square, seed, ITERATIONS);
                let old = chained_kernel(old_square, seed, ITERATIONS);
                (old, new)
            };
            assert_eq!(old.1, new.1, "round {round}: different final chain value");
            old_samples.push(old.0);
            new_samples.push(new.0);
            std::println!("square round {round}: old_ns={} new_ns={} iterations={ITERATIONS}", old.0, new.0);
        }
        old_samples.sort_unstable();
        new_samples.sort_unstable();
        let old = old_samples[ROUNDS / 2] as f64 / ITERATIONS as f64;
        let new = new_samples[ROUNDS / 2] as f64 / ITERATIONS as f64;
        std::println!(
            "square median: old_ns_per_op={old:.3} new_ns_per_op={new:.3} speedup={:.6} time_reduction_pct={:.3}",
            old / new,
            100.0 * (1.0 - new / old)
        );
    }
}
