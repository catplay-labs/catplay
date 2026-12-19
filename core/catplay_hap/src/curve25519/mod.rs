//! X25519 key agreement and Ed25519 signatures for HomeKit pairing.
mod edwards;
mod field;
mod montgomery;
mod scalar;

use crate::sha512_parts;
use edwards::Point;
use montgomery::x25519;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Curve25519 operation failed")]
pub struct Curve25519Error;

fn clamp(k: &mut [u8; 32]) {
    k[0] &= 248;
    k[31] = (k[31] & 63) | 64;
}

#[derive(Clone, Copy, Debug)]
pub struct PublicKey([u8; 32]);
impl AsRef<[u8]> for PublicKey {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub struct EphemeralPrivateKey(Zeroizing<[u8; 32]>);
impl core::fmt::Debug for EphemeralPrivateKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("EphemeralPrivateKey")
    }
}
impl EphemeralPrivateKey {
    pub fn generate() -> Result<Self, Curve25519Error> {
        let mut secret = Zeroizing::new([0; 32]);
        getrandom::fill(&mut secret[..]).map_err(|_| Curve25519Error)?;
        Ok(Self(secret))
    }

    pub fn compute_public_key(&self) -> PublicKey {
        let mut k = Zeroizing::new(*self.0);
        clamp(&mut k);
        PublicKey(Point::mul_base(&k).montgomery())
    }

    pub fn agree(self, peer: &[u8; 32]) -> Result<[u8; 32], Curve25519Error> {
        let shared = x25519(&self.0, peer);
        if bool::from(shared.ct_eq(&[0; 32])) {
            Err(Curve25519Error)
        } else {
            Ok(shared)
        }
    }
}

pub struct Ed25519KeyPair {
    scalar: Zeroizing<[u8; 32]>,
    prefix: Zeroizing<[u8; 32]>,
    public: PublicKey,
}
impl Ed25519KeyPair {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let digest = Zeroizing::new(sha512_parts(&[seed]));
        let mut scalar = Zeroizing::new(digest[..32].try_into().unwrap());
        clamp(&mut scalar);
        let public = PublicKey(Point::mul_base(&scalar).encode());
        Self {
            scalar,
            prefix: Zeroizing::new(digest[32..].try_into().unwrap()),
            public,
        }
    }
    pub fn public_key(&self) -> &PublicKey {
        &self.public
    }
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let nonce_hash = Zeroizing::new(sha512_parts(&[&self.prefix[..], message]));
        let nonce = Zeroizing::new(scalar::reduce(&nonce_hash));
        let r = Point::mul_base(&nonce).encode();
        let k = scalar::reduce(&sha512_parts(&[&r, &self.public.0, message]));
        let mut sig = [0; 64];
        sig[..32].copy_from_slice(&r);
        sig[32..].copy_from_slice(&scalar::mul_add(&k, &self.scalar, &nonce));
        sig
    }
}
#[cfg(feature = "std")]
impl Ed25519KeyPair {
    // PKCS#8 v2 with Ed25519 algorithm identifier and a wrapped 32-byte seed.
    const HEADER: [u8; 16] = [0x30, 0x51, 2, 1, 1, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 4, 0x22, 4, 0x20];
    pub fn generate_pkcs8() -> Result<Zeroizing<[u8; 83]>, Curve25519Error> {
        let mut doc = Zeroizing::new([0; 83]);
        doc[..16].copy_from_slice(&Self::HEADER);
        getrandom::fill(&mut doc[16..48]).map_err(|_| Curve25519Error)?;
        let key = Self::from_seed(doc[16..48].try_into().unwrap());
        doc[48..51].copy_from_slice(&[0x81, 0x21, 0]);
        doc[51..].copy_from_slice(&key.public.0);
        Ok(doc)
    }
    pub fn from_pkcs8(doc: &[u8]) -> Result<Self, Curve25519Error> {
        // A failed import can regenerate the entire HomeKit identity. Accept
        // both public key tags and the optional attributes of existing records.
        fn element(bytes: &[u8], tag: u8) -> Result<(&[u8], &[u8]), Curve25519Error> {
            let bytes = bytes.strip_prefix(&[tag]).ok_or(Curve25519Error)?;
            let (len, rest) = match bytes {
                [n @ 0..=127, rest @ ..] => (*n as usize, rest),
                [0x81, n @ 128..=255, rest @ ..] => (*n as usize, rest),
                [0x82, hi @ 1..=255, lo, rest @ ..] => (u16::from_be_bytes([*hi, *lo]) as usize, rest),
                _ => return Err(Curve25519Error),
            };
            rest.split_at_checked(len).ok_or(Curve25519Error)
        }

        let (body, trailing) = element(doc, 0x30)?;
        if !trailing.is_empty() {
            return Err(Curve25519Error);
        }
        let body = body
            .strip_prefix(&Self::HEADER[2..])
            .ok_or(Curve25519Error)?;
        let (seed, mut rest) = body.split_first_chunk::<32>().ok_or(Curve25519Error)?;
        if rest.first() == Some(&0xa0) {
            rest = element(rest, 0xa0)?.1;
        }
        let public = match rest {
            [0x81, 0x21, 0, bytes @ ..] | [0xa1, 0x23, 3, 0x21, 0, bytes @ ..] if bytes.len() == 32 => bytes,
            _ => return Err(Curve25519Error),
        };
        let key = Self::from_seed(seed);
        if key.public.0 != public {
            return Err(Curve25519Error);
        }
        Ok(key)
    }
}

pub struct VerificationKey([u8; 32]);
pub fn create_ed25519_pubkey(bytes: &[u8; 32]) -> VerificationKey {
    VerificationKey(*bytes)
}
impl VerificationKey {
    pub fn verify(&self, message: &[u8], sig: &[u8]) -> Result<(), Curve25519Error> {
        let sig: &[u8; 64] = sig.try_into().map_err(|_| Curve25519Error)?;
        let r = sig[..32].try_into().unwrap();
        let s = sig[32..].try_into().unwrap();
        if !scalar::canonical(&s) {
            return Err(Curve25519Error);
        }
        let a = Point::decode(self.0).ok_or(Curve25519Error)?;
        let point_r = Point::decode(r).ok_or(Curve25519Error)?;
        let k = scalar::reduce(&sha512_parts(&[&r, &self.0, message]));
        if !Point::verify_equation(a, point_r, &s, &k) {
            return Err(Curve25519Error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
