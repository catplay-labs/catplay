//! Whole-frame ChaCha20-Poly1305. Partial reads wait for the full frame and tag.

use super::asm::fused::{Direction, xcrypt};
use super::{ChaChaPrefetchStats, ChaChaPrefetchStatus, HomeKitChaChaNonce, HomeKitCipherError, nonce_to_bytes, tag_matches};
use crate::hkdf_extract_and_expand;

pub struct HomeKitCipherFused {
    key: [u8; 32],
}

impl HomeKitCipherFused {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key }
    }

    pub fn compute_key(shared_secret: &[u8; 32], salt: &[u8], info: &[u8]) -> [u8; 32] {
        hkdf_extract_and_expand(salt, shared_secret, info).unwrap()
    }

    // Compatibility with screen stream preferences. Always authenticate on RX.
    pub fn set_prefer_poly_skip(&mut self) {}

    pub fn reset_prefetch(&mut self, _next_nonce: HomeKitChaChaNonce, _size: usize) -> Option<ChaChaPrefetchStats> {
        None
    }

    pub fn prefetch_status(&self) -> Option<ChaChaPrefetchStatus> {
        None
    }

    pub fn encrypt(&mut self, data: &mut [u8], aad: &[u8], nonce: HomeKitChaChaNonce) -> Result<[u8; 16], HomeKitCipherError> {
        xcrypt(Direction::Encrypt, &self.key, &nonce_to_bytes(nonce.0), aad, data).ok_or(HomeKitCipherError::Unspecified)
    }

    pub fn decrypt<'a>(
        &mut self,
        data_and_tag: &'a mut [u8],
        aad: &[u8],
        nonce: HomeKitChaChaNonce,
    ) -> Result<&'a mut [u8], HomeKitCipherError> {
        let (data, tag) = data_and_tag
            .split_last_chunk_mut::<16>()
            .ok_or(HomeKitCipherError::PayloadTooSmall)?;
        let expected = xcrypt(Direction::Decrypt, &self.key, &nonce_to_bytes(nonce.0), aad, data)
            .ok_or(HomeKitCipherError::UnexpectedDecryptedLength)?;
        if !tag_matches(tag, &expected) {
            data.fill(0);
            return Err(HomeKitCipherError::InvalidSignature);
        }
        Ok(data)
    }

    pub fn decrypt_progressive<'a>(
        &mut self,
        data_and_tag: &'a mut [u8],
        aad: &[u8],
        nonce: HomeKitChaChaNonce,
        start: usize,
        end: usize,
        expected_total_len: usize,
    ) -> Result<&'a mut [u8], HomeKitCipherError> {
        if start > end || end > data_and_tag.len() || end > expected_total_len {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }
        if expected_total_len < 16 {
            return Err(HomeKitCipherError::PayloadTooSmall);
        }
        if end != expected_total_len {
            let available = data_and_tag.len().saturating_sub(16);
            return Ok(&mut data_and_tag[start.min(available)..end.min(available)]);
        }
        if data_and_tag.len() != expected_total_len {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }
        let payload = self.decrypt(data_and_tag, aad, nonce)?;
        let offset = start.min(payload.len());
        Ok(&mut payload[offset..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poly_skip_preference_still_verifies_rx() {
        let mut cipher = HomeKitCipherFused::new([0x42; 32]);
        cipher.set_prefer_poly_skip();
        let nonce = HomeKitChaChaNonce(12);
        let mut frame = b"screen payload".to_vec();
        let tag = cipher.encrypt(&mut frame, b"header", nonce).unwrap();
        frame.extend_from_slice(&tag);
        *frame.last_mut().unwrap() ^= 1;
        assert!(matches!(
            cipher.decrypt(&mut frame, b"header", nonce),
            Err(HomeKitCipherError::InvalidSignature)
        ));
    }

    #[test]
    fn decrypt_progressive_short_non_final_chunk_is_noop() {
        let key = [0x34u8; 32];
        let aad = b"frame-short";
        let nonce = HomeKitChaChaNonce(22);
        let mut short = *b"tiny-chunk";
        let short_len = short.len();

        let mut dec = HomeKitCipherFused::new(key);
        let ret = dec
            .decrypt_progressive(&mut short, aad, nonce, 0, short_len, 16)
            .unwrap();

        assert!(ret.is_empty());
        assert_eq!(&short, b"tiny-chunk");
    }

    #[test]
    fn decrypt_progressive_rejects_end_past_expected_total_len() {
        let key = [0x35u8; 32];
        let aad = b"frame-bounds";
        let nonce = HomeKitChaChaNonce(23);
        let mut buf = [0u8; 32];

        let mut dec = HomeKitCipherFused::new(key);
        let err = dec
            .decrypt_progressive(&mut buf, aad, nonce, 0, 17, 16)
            .unwrap_err();

        assert!(matches!(err, HomeKitCipherError::UnexpectedDecryptedLength));
    }

    #[test]
    fn decrypt_progressive_only_decrypts_on_final_chunk() {
        let key = [0x33u8; 32];
        let aad = b"frame-aad";
        let nonce = HomeKitChaChaNonce(21);
        let plaintext = b"frame progressive decrypt should happen only on final chunk".to_vec();

        let mut enc = HomeKitCipherFused::new(key);
        let mut ciphertext = plaintext.clone();
        let tag = enc
            .encrypt(&mut ciphertext, aad, HomeKitChaChaNonce(nonce.0))
            .unwrap();

        let mut frame = ciphertext.clone();
        frame.extend_from_slice(&tag);
        let full_len = frame.len();

        let mut dec = HomeKitCipherFused::new(key);
        let cut1 = 10usize;
        let cut2 = 29usize;

        let c1 = dec
            .decrypt_progressive(&mut frame, aad, HomeKitChaChaNonce(nonce.0), 0, cut1, full_len)
            .unwrap()
            .to_vec();
        assert_eq!(c1, ciphertext[..cut1].to_vec());
        assert_eq!(&frame[..plaintext.len()], ciphertext.as_slice());

        let c2 = dec
            .decrypt_progressive(&mut frame, aad, HomeKitChaChaNonce(nonce.0), cut1, cut2, full_len)
            .unwrap()
            .to_vec();
        assert_eq!(c2, ciphertext[cut1..cut2].to_vec());
        assert_eq!(&frame[..plaintext.len()], ciphertext.as_slice());

        let last = dec
            .decrypt_progressive(&mut frame, aad, HomeKitChaChaNonce(nonce.0), cut2, full_len, full_len)
            .unwrap();
        assert_eq!(last, &plaintext[cut2..]);
        assert_eq!(&frame[..plaintext.len()], plaintext.as_slice());
    }
}
