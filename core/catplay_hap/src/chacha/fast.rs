//! Progressive ChaCha20-Poly1305 with optional prefetch of the next frame.
use super::{
    ChaChaPrefetchStats, ChaChaPrefetchStatus, FastChaCha20, FastPoly1305, HomeKitChaChaNonce, HomeKitCipherError,
    asm::fused::{MAX_PAYLOAD_BYTES, finish_mac, start_mac},
    fast_prefetch::Prefetch,
    nonce_to_bytes, tag_matches,
};
use crate::hkdf_extract_and_expand;

pub struct HomeKitCipherFast {
    prefetch: Option<Prefetch>,
    key: [u8; 32],
    prefer_poly_skip: bool,
    progressive_tag_state: Option<ProgressiveTagState>,
}

struct ProgressiveTagState {
    poly: FastPoly1305,
    nonce_bytes: [u8; 12],
    expected_total_len: usize,
    expected_payload_len: usize,
    processed_ciphertext_len: usize,
}

impl HomeKitCipherFast {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            prefetch: None,
            key,
            prefer_poly_skip: false,
            progressive_tag_state: None,
        }
    }

    /// Finish the previous RX or TX frame and schedule a finite payload prefix for
    /// `next_nonce`. Zero disables generation. Never waits for the worker;
    /// in-flight discarded work is reported separately from completed output.
    /// Also abandons any unfinished progressive MAC. Call between frames.
    /// Without std generation is synchronous. The first reset returns None.
    pub fn reset_prefetch(&mut self, next_nonce: HomeKitChaChaNonce, size: usize) -> Option<ChaChaPrefetchStats> {
        self.progressive_tag_state = None;
        let size = (size as u64).min(MAX_PAYLOAD_BYTES) as usize;
        self.prefetch
            .get_or_insert_with(Default::default)
            .reset(self.key, next_nonce, size)
    }

    /// Snapshot of the current target; does not stop or restart generation.
    pub fn prefetch_status(&self) -> Option<ChaChaPrefetchStatus> {
        self.prefetch.as_ref().and_then(|p| p.status())
    }

    /// Prefer skipping Poly1305 calculation and verification on RX only.
    /// Received payloads are unauthenticated when enabled. Set between frames.
    pub fn set_prefer_poly_skip(&mut self) {
        self.prefer_poly_skip = true;
        self.progressive_tag_state = None;
    }

    pub fn compute_key(shared_secret: &[u8; 32], salt: &[u8], info: &[u8]) -> [u8; 32] {
        hkdf_extract_and_expand(salt, shared_secret, info).unwrap()
    }

    pub fn decrypt<'a>(
        &mut self,
        data_and_tag: &'a mut [u8],
        aad: &[u8],
        nonce: HomeKitChaChaNonce,
    ) -> Result<&'a mut [u8], HomeKitCipherError> {
        let data_and_tag_len = data_and_tag.len();
        self.decrypt_progressive(data_and_tag, aad, nonce, 0, data_and_tag_len, data_and_tag_len)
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
        const TAG_SIZE: usize = 16;
        let data_and_tag_len = data_and_tag.len();
        let final_chunk = end == expected_total_len;

        if expected_total_len < TAG_SIZE {
            return Err(HomeKitCipherError::PayloadTooSmall);
        }
        if (expected_total_len - TAG_SIZE) as u64 > MAX_PAYLOAD_BYTES {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }
        if data_and_tag_len < TAG_SIZE {
            if !final_chunk {
                return Ok(&mut data_and_tag[..0]);
            }
            return Err(HomeKitCipherError::PayloadTooSmall);
        }
        if start > end || end > data_and_tag_len || end > expected_total_len {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }
        if final_chunk && data_and_tag_len != expected_total_len {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }

        let payload_len = data_and_tag_len - TAG_SIZE;
        let start_payload = start.min(payload_len);
        let end_payload = end.min(payload_len);
        let expected_payload_len = expected_total_len - TAG_SIZE;
        let nonce_bytes = nonce_to_bytes(nonce.0);

        if !self.prefer_poly_skip && start_payload < end_payload {
            let ciphertext_chunk = &data_and_tag[start_payload..end_payload];
            if let Err(err) = self.update_progressive_tag_state(
                aad,
                &nonce_bytes,
                expected_total_len,
                expected_payload_len,
                start_payload,
                ciphertext_chunk,
            ) {
                self.progressive_tag_state = None;
                return Err(err);
            }
        }

        if start_payload < end_payload {
            let data = &mut data_and_tag[start_payload..end_payload];
            self.apply_payload_keystream(nonce, start_payload, data);
        }

        if final_chunk && !self.prefer_poly_skip {
            let tag = data_and_tag.last_chunk::<16>().unwrap();
            let expected_tag =
                match self.finalize_progressive_tag_state(aad, &nonce_bytes, expected_total_len, expected_payload_len, start_payload) {
                    Ok(tag) => tag,
                    Err(err) => {
                        self.progressive_tag_state = None;
                        return Err(err);
                    }
                };

            self.progressive_tag_state = None;
            if !tag_matches(tag, &expected_tag) {
                return Err(HomeKitCipherError::InvalidSignature);
            }
        }

        Ok(&mut data_and_tag[start_payload..end_payload])
    }

    pub fn encrypt(&mut self, data: &mut [u8], aad: &[u8], nonce: HomeKitChaChaNonce) -> Result<[u8; 16], HomeKitCipherError> {
        let nonce_bytes = nonce_to_bytes(nonce.0);
        self.apply_payload_keystream(nonce, 0, data);
        Ok(self.compute_tag(data, aad, &nonce_bytes))
    }

    fn apply_payload_keystream(&mut self, nonce: HomeKitChaChaNonce, offset: usize, data: &mut [u8]) {
        if let Some(prefetch) = &mut self.prefetch {
            prefetch.apply(nonce, offset, data);
            return;
        }
        apply_keystream_at_offset(self.key, nonce_to_bytes(nonce.0), offset, data);
    }

    fn compute_tag(&mut self, ciphertext: &[u8], aad: &[u8], nonce_bytes: &[u8; 12]) -> [u8; 16] {
        let mut poly = start_mac(&mut FastChaCha20::new(&self.key, nonce_bytes), aad);
        poly.update(ciphertext);
        finish_mac(poly, aad.len(), ciphertext.len())
    }

    fn update_progressive_tag_state(
        &mut self,
        aad: &[u8],
        nonce_bytes: &[u8; 12],
        expected_total_len: usize,
        expected_payload_len: usize,
        start_payload: usize,
        ciphertext_chunk: &[u8],
    ) -> Result<(), HomeKitCipherError> {
        if start_payload == 0 {
            self.initialize_progressive_tag_state(aad, nonce_bytes, expected_total_len, expected_payload_len);
        } else if self.progressive_tag_state.is_none() {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }

        let state = self.progressive_tag_state.as_mut().unwrap();
        if state.nonce_bytes != *nonce_bytes
            || state.expected_total_len != expected_total_len
            || state.expected_payload_len != expected_payload_len
            // || state.aad.as_slice() != aad
            || state.processed_ciphertext_len != start_payload
        {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }

        state.poly.update(ciphertext_chunk);
        state.processed_ciphertext_len += ciphertext_chunk.len();
        Ok(())
    }

    fn finalize_progressive_tag_state(
        &mut self,
        aad: &[u8],
        nonce_bytes: &[u8; 12],
        expected_total_len: usize,
        expected_payload_len: usize,
        start_payload: usize,
    ) -> Result<[u8; 16], HomeKitCipherError> {
        if self.progressive_tag_state.is_none() {
            if start_payload != 0 {
                return Err(HomeKitCipherError::UnexpectedDecryptedLength);
            }

            self.initialize_progressive_tag_state(aad, nonce_bytes, expected_total_len, expected_payload_len);
        }

        let state = self.progressive_tag_state.take().unwrap();
        if state.nonce_bytes != *nonce_bytes
            || state.expected_total_len != expected_total_len
            || state.expected_payload_len != expected_payload_len
            // || state.aad.as_slice() != aad
            || state.processed_ciphertext_len != expected_payload_len
        {
            return Err(HomeKitCipherError::UnexpectedDecryptedLength);
        }

        Ok(finish_mac(state.poly, aad.len(), expected_payload_len))
    }

    fn initialize_progressive_tag_state(
        &mut self,
        aad: &[u8],
        nonce_bytes: &[u8; 12],
        expected_total_len: usize,
        expected_payload_len: usize,
    ) {
        let poly = start_mac(&mut FastChaCha20::new(&self.key, nonce_bytes), aad);

        self.progressive_tag_state = Some(ProgressiveTagState {
            poly,
            nonce_bytes: *nonce_bytes,
            // aad: aad.to_vec(),
            expected_total_len,
            expected_payload_len,
            processed_ciphertext_len: 0,
        });
    }
}

pub(super) fn apply_keystream_at_offset(key: [u8; 32], nonce: [u8; 12], stream_offset: usize, data: &mut [u8]) {
    if data.is_empty() {
        return;
    }

    let mut chacha = FastChaCha20::new_with_counter(key, nonce, 1 + (stream_offset / 64) as u32);
    let in_block_offset = stream_offset % 64;
    let mut processed = 0usize;

    if in_block_offset != 0 {
        let mut block = [0u8; 64];
        chacha.keystream_only(&mut block);
        let take = (64 - in_block_offset).min(data.len());
        for i in 0..take {
            data[i] ^= block[in_block_offset + i];
        }
        processed = take;
    }

    if processed < data.len() {
        chacha.apply_keystream(&mut data[processed..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chacha::HomeKitCipherFused;

    #[cfg(feature = "std")]
    fn wait_prefetch(cipher: &HomeKitCipherFast, bytes: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cipher.prefetch_status().unwrap().available_bytes != bytes {
            assert!(std::time::Instant::now() < deadline, "prefetch did not fill");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn prefetch_tx_matches_fused_and_accounts_for_hits() {
        let key = [0x42; 32];
        let mut tx = HomeKitCipherFast::new(key);
        let mut reference = HomeKitCipherFused::new(key);
        for len in [0usize, 1, 63, 64, 65, 8193, 32769] {
            for target in [0, len / 2, len + 37] {
                let nonce = HomeKitChaChaNonce(len as u64);
                tx.reset_prefetch(nonce, target);
                wait_prefetch(&tx, target);
                let mut actual: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
                let mut expected = actual.clone();
                let tag = tx.encrypt(&mut actual, b"header", nonce).unwrap();
                assert_eq!(tag, reference.encrypt(&mut expected, b"header", nonce).unwrap());
                assert_eq!(actual, expected);
                let stats = tx
                    .reset_prefetch(HomeKitChaChaNonce(nonce.0 + 1), 0)
                    .unwrap();
                assert_eq!(stats.used_bytes, len.min(target));
                assert_eq!(stats.synchronous_bytes, len.saturating_sub(target));
                assert_eq!(stats.dropped_bytes, target.saturating_sub(len));
            }
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn prefetch_full_and_progressive_match_fused_with_tag_boundaries() {
        let key = [0x42; 32];
        let mut rx = HomeKitCipherFast::new(key);
        let mut tx = HomeKitCipherFused::new(key);
        let mut nonce = 0;
        for len in [0usize, 1, 63, 64, 65, 8193, 32769] {
            for target in [0, len / 2, len + 37] {
                for progressive in [false, true] {
                    for skip_poly in [false, true] {
                        nonce += 1;
                        rx.prefer_poly_skip = skip_poly;
                        let nonce = HomeKitChaChaNonce(nonce);
                        let aad = nonce.0.to_le_bytes();
                        let plain: Vec<u8> = (0..len).map(|i| (i * 37) as u8).collect();
                        let mut wire = plain.clone();
                        let tag = tx.encrypt(&mut wire, &aad, nonce).unwrap();
                        let mut fast_tx = plain.clone();
                        assert_eq!(rx.encrypt(&mut fast_tx, &aad, nonce).unwrap(), tag);
                        assert_eq!(fast_tx, wire);
                        wire.extend_from_slice(&tag);
                        rx.reset_prefetch(nonce, target);
                        wait_prefetch(&rx, target);
                        if progressive {
                            let total = wire.len();
                            let mut consumed = 0;
                            let mut ends = vec![1, 15, 17, 63, 64, 65, total - 1, total];
                            ends.retain(|&e| e <= total);
                            ends.sort_unstable();
                            ends.dedup();
                            for end in ends {
                                consumed += rx
                                    .decrypt_progressive(&mut wire[..end], &aad, nonce, consumed, end, total)
                                    .unwrap()
                                    .len();
                            }
                            assert_eq!(consumed, len);
                        } else {
                            assert_eq!(rx.decrypt(&mut wire, &aad, nonce).unwrap(), plain);
                        }
                        assert_eq!(&wire[..len], &plain);
                        let stats = rx
                            .reset_prefetch(HomeKitChaChaNonce(nonce.0 + 1), 0)
                            .unwrap();
                        assert_eq!(stats.generated_bytes, target);
                        assert_eq!(stats.used_bytes, target.min(len));
                        assert_eq!(stats.synchronous_bytes, len.saturating_sub(target));
                        assert_eq!(stats.dropped_bytes, target.saturating_sub(len));
                    }
                }
            }
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn prefetch_bad_tag_abort_and_unpredicted_nonce() {
        let key = [0x27; 32];
        let mut tx = HomeKitCipherFused::new(key);
        let mut rx = HomeKitCipherFast::new(key);
        let plain = [0x7b; 137];
        for (predicted, actual, bad_tag) in [(9, 9, true), (10, 10, false), (11, 12, false)] {
            let mut wire = plain.to_vec();
            let tag = tx
                .encrypt(&mut wire, b"header", HomeKitChaChaNonce(actual))
                .unwrap();
            wire.extend_from_slice(&tag);
            if bad_tag {
                *wire.last_mut().unwrap() ^= 1;
            }
            rx.reset_prefetch(HomeKitChaChaNonce(predicted), 201);
            wait_prefetch(&rx, 201);
            let total = wire.len();
            rx.decrypt_progressive(&mut wire, b"header", HomeKitChaChaNonce(actual), 0, 65, total)
                .unwrap();
            let result = rx.decrypt_progressive(&mut wire, b"header", HomeKitChaChaNonce(actual), 65, total, total);
            if bad_tag {
                assert!(matches!(result, Err(HomeKitCipherError::InvalidSignature)));
            } else {
                result.unwrap();
                assert_eq!(&wire[..plain.len()], &plain);
            }
            let stats = rx
                .reset_prefetch(HomeKitChaChaNonce(actual + 1), 0)
                .unwrap();
            assert!(rx.progressive_tag_state.is_none());
            assert_eq!(stats.used_bytes, if predicted == actual { plain.len() } else { 0 });
        }
        rx.reset_prefetch(HomeKitChaChaNonce(50), 0);
        let mut data = [0; 32];
        assert!(matches!(
            rx.decrypt_progressive(&mut data, b"", HomeKitChaChaNonce(50), 0, 1, 1),
            Err(HomeKitCipherError::PayloadTooSmall)
        ));
    }

    #[test]
    fn poly_skip_accepts_invalid_tag_for_full_and_progressive_rx_but_preserves_tx() {
        let key = [0x42; 32];
        let aad = b"screen-header";
        let nonce = HomeKitChaChaNonce(12);
        let plaintext: Vec<u8> = (0..160).collect();
        let mut cipher = HomeKitCipherFast::new(key);
        cipher.set_prefer_poly_skip();
        let mut ciphertext = plaintext.clone();
        let tag = cipher.encrypt(&mut ciphertext, aad, nonce).unwrap();
        ciphertext.extend_from_slice(&tag);

        let mut fused = HomeKitCipherFused::new(key);
        assert_eq!(fused.decrypt(&mut ciphertext.clone(), aad, nonce).unwrap(), plaintext);
        *ciphertext.last_mut().unwrap() ^= 1;
        assert!(
            HomeKitCipherFast::new(key)
                .decrypt(&mut ciphertext.clone(), aad, nonce)
                .is_err()
        );
        assert_eq!(cipher.decrypt(&mut ciphertext.clone(), aad, nonce).unwrap(), plaintext);

        let total = ciphertext.len();
        let mut start = 0;
        for end in [5, 37, 73, 143, total] {
            cipher
                .decrypt_progressive(&mut ciphertext, aad, nonce, start, end, total)
                .unwrap();
            assert!(cipher.progressive_tag_state.is_none());
            start = end;
        }
        assert_eq!(&ciphertext[..plaintext.len()], plaintext);
    }

    #[test]
    fn decrypt_progressive_short_non_final_chunk_is_noop() {
        let key = [0x10u8; 32];
        let aad = b"aad-short";
        let nonce = HomeKitChaChaNonce(6);
        let mut short = *b"tiny-chunk";
        let short_len = short.len();

        let mut dec = HomeKitCipherFast::new(key);
        let ret = dec
            .decrypt_progressive(&mut short, aad, nonce, 0, short_len, 16)
            .unwrap();

        assert!(ret.is_empty());
        assert_eq!(&short, b"tiny-chunk");
    }

    #[test]
    fn decrypt_progressive_rejects_end_past_expected_total_len() {
        let key = [0x12u8; 32];
        let aad = b"aad-bounds";
        let nonce = HomeKitChaChaNonce(8);
        let mut buf = [0u8; 32];

        let mut dec = HomeKitCipherFast::new(key);
        let err = dec
            .decrypt_progressive(&mut buf, aad, nonce, 0, 17, 16)
            .unwrap_err();

        assert!(matches!(err, HomeKitCipherError::UnexpectedDecryptedLength));
    }

    #[test]
    fn decrypt_progressive_decrypts_in_chunks_and_verifies_tag_on_final_chunk() {
        let key = [0x11u8; 32];
        let aad = b"aad-chunked";
        let nonce = HomeKitChaChaNonce(7);
        let plaintext = b"this is a longer message for chunked decryption verification".to_vec();

        let mut enc = HomeKitCipherFast::new(key);
        let mut ciphertext = plaintext.clone();
        let tag = enc.encrypt(&mut ciphertext, aad, nonce).unwrap();

        let mut frame = ciphertext;
        frame.extend_from_slice(&tag);

        let mut dec = HomeKitCipherFast::new(key);
        let cut1 = 9usize;
        let cut2 = 31usize;
        let full_len = frame.len();

        dec.decrypt_progressive(&mut frame, aad, nonce, 0, cut1, full_len)
            .unwrap();
        dec.decrypt_progressive(&mut frame, aad, nonce, cut1, cut2, full_len)
            .unwrap();
        let decrypted_last = dec
            .decrypt_progressive(&mut frame, aad, nonce, cut2, full_len, full_len)
            .unwrap();

        assert_eq!(decrypted_last, &plaintext[cut2..]);
        assert_eq!(&frame[..plaintext.len()], plaintext.as_slice());
    }

    #[test]
    fn decrypt_progressive_handles_non_aligned_chunks_across_64_byte_boundary() {
        let key = [0x22u8; 32];
        let aad = b"aad-boundary";
        let nonce = HomeKitChaChaNonce(11);

        let plaintext: Vec<u8> = (0..160)
            .map(|i| (i as u8).wrapping_mul(7).wrapping_add(3))
            .collect();

        let mut enc = HomeKitCipherFast::new(key);
        let mut ciphertext = plaintext.clone();
        let tag = enc.encrypt(&mut ciphertext, aad, nonce).unwrap();

        let mut frame = ciphertext;
        frame.extend_from_slice(&tag);
        let full_len = frame.len();

        let mut dec = HomeKitCipherFast::new(key);
        let cuts = [5usize, 37usize, 73usize, 109usize, 143usize];
        let mut prev = 0usize;
        for &cut in &cuts {
            dec.decrypt_progressive(&mut frame, aad, nonce, prev, cut, full_len)
                .unwrap();
            prev = cut;
        }
        let last = dec
            .decrypt_progressive(&mut frame, aad, nonce, prev, full_len, full_len)
            .unwrap();

        assert_eq!(last, &plaintext[prev..]);
        assert_eq!(&frame[..plaintext.len()], plaintext.as_slice());
    }
}
