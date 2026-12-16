//! ChaCha20 vectors, counter contracts and guarded raw/XOR generation.
use catplay_hap::chacha::FastChaCha20;
use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};

#[test]
fn rfc7539_keystream_block1() {
    // RFC 7539 test vector key (32 bytes)
    const KEY: [u8; 32] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15,
        0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    ];
    // RFC 7539 test vector nonce (12 bytes)
    const NONCE: [u8; 12] = [0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00, 0x00];
    // Expected output for the first 64 bytes of the keystream (RFC 7539)
    const EXP: [u8; 64] = [
        0x10, 0xf1, 0xe7, 0xe4, 0xd1, 0x3b, 0x59, 0x15, 0x50, 0x0f, 0xdd, 0x1f, 0xa3, 0x20, 0x71, 0xc4, 0xc7, 0xd1, 0xf4, 0xc7, 0x33, 0xc0,
        0x68, 0x03, 0x04, 0x22, 0xaa, 0x9a, 0xc3, 0xd4, 0x6c, 0x4e, 0xd2, 0x82, 0x64, 0x46, 0x07, 0x9f, 0xaa, 0x09, 0x14, 0xc2, 0xd7, 0x05,
        0xd9, 0x8b, 0x02, 0xa2, 0xb5, 0x12, 0x9c, 0xd1, 0xde, 0x16, 0x4e, 0xb9, 0xcb, 0xd0, 0x83, 0xe8, 0xa2, 0x50, 0x3c, 0x4e,
    ];

    let mut cipher = FastChaCha20::new_with_counter(KEY, NONCE, 1);
    let mut data = [0; 64];
    cipher.apply_keystream(&mut data);
    assert_eq!(data, EXP);
    let mut cipher = FastChaCha20::new_with_counter(KEY, NONCE, 1);
    data.fill(0x55);
    cipher.keystream_only(&mut data);
    assert_eq!(data, EXP);
}

const KEY: [u8; 32] = [0x37; 32];
const NONCE: [u8; 12] = [0x65; 12];

fn reference(counter: u32, data: &mut [u8]) {
    let mut cipher = chacha20::ChaCha20::new((&KEY).into(), (&NONCE).into());
    cipher.seek(u64::from(counter) * 64);
    cipher.apply_keystream(data);
}

#[test]
fn consecutive_calls_advance_to_the_next_block() {
    let mut cipher = FastChaCha20::new_with_counter(KEY, NONCE, 71);
    let mut actual = [0x55; 512];
    for chunk in actual.chunks_mut(128) {
        cipher.apply_keystream(chunk);
    }
    let mut expected = [0x55; 512];
    reference(71, &mut expected);
    assert_eq!(actual, expected);
    assert_eq!(cipher.current_pos(), 79 * 64);
}

#[test]
fn xor_and_keystream_match_rustcrypto_with_unaligned_tails() {
    for counter in [0, 1, 71, u32::MAX - 100] {
        for len in [
            0, 1, 3, 63, 64, 65, 127, 128, 191, 192, 193, 255, 256, 257, 383, 384, 385, 767, 768, 769, 1024, 4097,
        ] {
            for offset in [0, 1, 3, 15, 31] {
                let mut actual = vec![0x55; len + offset + 32];
                let mut expected = vec![0x55; len];
                reference(counter, &mut expected);
                let mut cipher = FastChaCha20::new_with_counter(KEY, NONCE, counter);
                cipher.apply_keystream(&mut actual[offset..offset + len]);
                assert_eq!(
                    &actual[offset..offset + len],
                    expected,
                    "counter={counter} len={len} offset={offset}"
                );
                assert!(
                    actual[..offset]
                        .iter()
                        .chain(&actual[offset + len..])
                        .all(|&b| b == 0x55)
                );
                // A partial call consumes its entire final block, as in the portable API.
                assert_eq!(cipher.current_pos(), u64::from(counter.wrapping_add(len.div_ceil(64) as u32)) * 64);
                let mut direct = FastChaCha20::new_with_counter(KEY, NONCE, counter);
                direct.keystream_only(&mut actual[offset..offset + len]);
                let mut raw = vec![0; len];
                reference(counter, &mut raw);
                assert_eq!(&actual[offset..offset + len], raw);
                assert_eq!(direct.current_pos(), cipher.current_pos());
            }
        }
    }
}

#[test]
fn counter_wrap_does_not_carry_into_the_nonce() {
    for raw in [false, true] {
        let mut cipher = FastChaCha20::new_with_counter(KEY, NONCE, u32::MAX);
        let mut actual = [0x55; 129];
        // RFC arithmetic fixture for the terminal block, which RustCrypto
        // deliberately reserves. Blocks after the wrap use RustCrypto directly.
        const TERMINAL: [u8; 64] = [
            0xdd, 0x2b, 0xce, 0xa4, 0x0c, 0xed, 0x75, 0x64, 0x00, 0x3d, 0x09, 0x33, 0x7d, 0xd3, 0x05, 0x20, 0x6a, 0xb9, 0x48, 0x56, 0x3e,
            0x73, 0x3f, 0xed, 0xd0, 0x8f, 0x77, 0x9f, 0x2b, 0xc9, 0xe9, 0xb2, 0xc8, 0x3c, 0x58, 0x2b, 0x24, 0x4b, 0x13, 0x38, 0xc8, 0xb1,
            0x3a, 0xb1, 0xfc, 0xe1, 0x87, 0xc8, 0xeb, 0x13, 0x61, 0xeb, 0xe1, 0x17, 0xcf, 0x7a, 0xc7, 0x34, 0xcd, 0xa4, 0x30, 0x15, 0x72,
            0x74,
        ];
        let mut expected = [0; 129];
        expected[..64].copy_from_slice(&TERMINAL);
        reference(0, &mut expected[64..]);
        if raw {
            cipher.keystream_only(&mut actual);
        } else {
            for byte in &mut expected {
                *byte ^= 0x55;
            }
            cipher.apply_keystream(&mut actual);
        }
        assert_eq!(actual, expected);
        assert_eq!(cipher.current_pos(), 128);
        let mut next = [0; 64];
        cipher.apply_keystream(&mut next);
        let mut expected_next = [0; 64];
        reference(2, &mut expected_next);
        assert_eq!(next, expected_next);
    }
}

#[test]
fn direct_keystream_overwrites_aligned_unaligned_and_partial_buffers() {
    // RustCrypto reserves its terminal block; stay below that boundary.
    for counter in [0, 1, 71, u32::MAX - 2] {
        for len in [0usize, 1, 3, 4, 63, 64, 65, 127] {
            for align in 0..4 {
                let key = [0x37; 32];
                let nonce = [0x65; 12];
                let mut direct = FastChaCha20::new_with_counter(key, nonce, counter);
                let mut guarded = vec![0xaa; len + 8];
                direct.keystream_only(&mut guarded[align..align + len]);
                let mut expected = vec![0; len];
                let mut reference = chacha20::ChaCha20::new((&key).into(), (&nonce).into());
                reference.seek(u64::from(counter) * 64);
                reference.apply_keystream(&mut expected);
                assert_eq!(&guarded[align..align + len], expected);
                assert!(
                    guarded[..align]
                        .iter()
                        .chain(&guarded[align + len..])
                        .all(|&b| b == 0xaa)
                );
                assert_eq!(direct.current_pos(), u64::from(counter.wrapping_add(len.div_ceil(64) as u32)) * 64);
            }
        }
    }
}
