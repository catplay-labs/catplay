//! RFC 8439 in-place encryption and decryption. Both directions authenticate
//! ciphertext. The caller must verify the returned tag before exposing plaintext.

use super::{chacha::FastChaCha20, poly::FastPoly1305};

#[cfg(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_feature = "avx2",
    target_feature = "bmi2"
))]
#[path = "x86_64.rs"]
mod backend;
#[cfg(not(all(
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_feature = "avx2",
    target_feature = "bmi2"
)))]
#[path = "fallback.rs"]
mod backend;

// Counter zero provides the one-time Poly1305 key.
pub(crate) const MAX_PAYLOAD_BYTES: u64 = u32::MAX as u64 * 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Encrypt,
    Decrypt,
}

#[inline]
pub(crate) fn xcrypt(direction: Direction, key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> Option<[u8; 16]> {
    if data.len() as u64 > MAX_PAYLOAD_BYTES {
        return None;
    }
    Some(backend::xcrypt(direction, key, nonce, aad, data))
}

// Shared with the progressive and prefetched cipher.
pub(crate) fn start_mac(cipher: &mut FastChaCha20, aad: &[u8]) -> FastPoly1305 {
    let mut block = [0; 64];
    cipher.keystream_only(&mut block);
    let mut poly = FastPoly1305::new(block.first_chunk().unwrap());
    poly.update(aad);
    pad(&mut poly, aad.len());
    poly
}

pub(crate) fn finish_mac(mut poly: FastPoly1305, aad_len: usize, payload_len: usize) -> [u8; 16] {
    pad(&mut poly, payload_len);
    let mut lengths = [0; 16];
    lengths[..8].copy_from_slice(&(aad_len as u64).to_le_bytes());
    lengths[8..].copy_from_slice(&(payload_len as u64).to_le_bytes());
    poly.update(&lengths);
    poly.finalize()
}

fn pad(poly: &mut FastPoly1305, len: usize) {
    let rem = len % 16;
    if rem != 0 {
        poly.update(&[0; 16][..16 - rem]);
    }
}
