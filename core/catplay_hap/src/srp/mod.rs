//! SRP-3072 / SHA-512 backends used by Pair Setup.

use core::{ops::Deref, result::Result as CoreResult};
use ring::digest::{Context, SHA512};

mod allocated;
pub use allocated::{new_client, new_server};

pub mod srp_crate;
#[cfg(feature = "openssl")]
pub mod srp_openssl;
pub mod srp_rust;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(feature = "openssl")]
    #[error(transparent)]
    OpenSsl(#[from] openssl::error::ErrorStack),
    #[error(transparent)]
    Srp(#[from] ::srp::AuthError),
    #[error(transparent)]
    Rust(#[from] srp_rust::SrpError),
    #[error(transparent)]
    BufferTooSmall(#[from] BufferTooSmall),
}

pub type Result<T> = CoreResult<T, Error>;

/// Client operations return the raw shared secret; HAP proofs are computed separately.
pub trait Client: Send + Sync {
    fn compute_verifier(&self, username: &[u8], password: &[u8], salt: &[u8]) -> Result<SmallVec<384>>;
    /// Returns a 384-byte big-endian value, padded with leading zeros.
    fn compute_public_ephemeral(&self, a: &[u8; 64]) -> Result<[u8; 384]>;
    fn process_reply(&self, a: &[u8; 64], username: &[u8], password: &[u8], salt: &[u8], b_pub: &[u8]) -> Result<SmallVec<384>>;
}

pub trait Server: Send + Sync {
    /// Returns a 384-byte big-endian value, padded with leading zeros.
    fn compute_public_ephemeral(&self, b: &[u8; 64], verifier: &[u8]) -> Result<[u8; 384]>;
    /// Uses a cached server public value when supported by the backend.
    fn process_reply_legacy(&self, b: &[u8; 64], verifier: &[u8], a_pub: &[u8], b_pub: Option<&[u8]>) -> Result<SmallVec<384>>;
}

/// Read-only bytes backed by a fixed-capacity array. Only the used prefix is exposed.
#[derive(Debug, Clone)]
pub struct SmallVec<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for SmallVec<N> {
    fn default() -> Self {
        Self { bytes: [0; N], len: 0 }
    }
}

impl<const N: usize> AsRef<[u8]> for SmallVec<N> {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<const N: usize> Deref for SmallVec<N> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl<const N: usize> SmallVec<N> {
    pub fn try_from_slice(bytes: &[u8]) -> CoreResult<Self, BufferTooSmall> {
        if bytes.len() > N {
            return Err(BufferTooSmall {
                required: bytes.len(),
                capacity: N,
            });
        }
        let mut out = Self::default();
        out.bytes[..bytes.len()].copy_from_slice(bytes);
        out.len = bytes.len();
        Ok(out)
    }
}

impl<const N: usize> PartialEq for SmallVec<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl<const N: usize> Eq for SmallVec<N> {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("SRP byte buffer requires {required} bytes, capacity is {capacity}")]
pub struct BufferTooSmall {
    pub required: usize,
    pub capacity: usize,
}

// Only used for public values computed modulo the 3072-bit group modulus.
fn pad_public_ephemeral(bytes: &[u8]) -> [u8; 384] {
    let mut out = [0; 384];
    out[384 - bytes.len()..].copy_from_slice(bytes);
    out
}

// Padding belongs to u's hash transcript, independently of the wire encoding
// used by the peer in the HAP proofs. Keep S's minimal encoding unchanged.
fn hash_public_ephemerals(a_pub: &[u8], b_pub: &[u8]) -> [u8; 64] {
    let zeros = [0; 384];
    let mut hash = Context::new(&SHA512);
    for public in [a_pub, b_pub] {
        if public.len() < zeros.len() {
            hash.update(&zeros[..zeros.len() - public.len()]);
        }
        hash.update(public);
    }
    hash.finish().as_ref().try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::{BufferTooSmall, SmallVec};
    use std::vec::Vec;

    #[test]
    fn small_vec_preserves_exact_bytes_and_checks_capacity() {
        let bytes = SmallVec::<3>::try_from_slice(&[0, 1, 0]).unwrap();
        assert_eq!(bytes.len(), 3);
        assert_eq!(bytes.as_ref(), &[0, 1, 0]);
        let heap: Vec<u8> = bytes.into();
        assert_eq!(heap, [0, 1, 0]);
        assert_eq!(
            SmallVec::<2>::try_from_slice(&[0, 1, 0]),
            Err(BufferTooSmall { required: 3, capacity: 2 })
        );
        assert!(SmallVec::<0>::try_from_slice(&[]).unwrap().is_empty());
        assert_eq!(
            SmallVec::<0>::try_from_slice(&[1]),
            Err(BufferTooSmall { required: 1, capacity: 0 })
        );
    }
}
