//! Use the selected ChaCha20 and Poly1305 primitives on a complete frame.

use super::{Direction, FastChaCha20, finish_mac, start_mac};

#[inline]
pub(super) fn xcrypt(direction: Direction, key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> [u8; 16] {
    let mut cipher = FastChaCha20::new(key, nonce);
    let mut poly = start_mac(&mut cipher, aad);
    if direction == Direction::Decrypt {
        poly.update(data);
    }
    cipher.apply_keystream(data);
    if direction == Direction::Encrypt {
        poly.update(data);
    }
    finish_mac(poly, aad.len(), data.len())
}
