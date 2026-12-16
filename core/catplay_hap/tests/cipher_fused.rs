use catplay_hap::chacha::{HomeKitChaChaNonce as Nonce, HomeKitCipherError as Error, HomeKitCipherFused};
use catplay_hap::sha::sha256_parts;

#[test]
fn matches_reference_across_block_boundaries() {
    let key = core::array::from_fn(|i| (i * 7 + 11) as u8);
    let mut cipher = HomeKitCipherFused::new(key);
    let mut counter = 0xff01_2345_6789_0000u64;
    let header = core::array::from_fn::<_, 80, _>(|i| (i * 17) as u8);
    // Python cryptography ChaCha20Poly1305 and hashlib, with a fresh zero
    // digest per range. Hash every ciphertext and tag in order so the full
    // matrix fits in a few vectors without buffering multi-megabyte outputs.
    for (lengths, expected) in [
        (
            0..=15,
            [
                153, 197, 216, 179, 175, 228, 88, 223, 254, 177, 238, 9, 125, 85, 124, 151, 182, 6, 196, 211, 85, 212, 200, 138, 225, 188,
                89, 40, 215, 163, 129, 223,
            ],
        ),
        (
            16..=63,
            [
                122, 154, 4, 204, 72, 154, 50, 94, 130, 165, 100, 122, 17, 246, 246, 253, 242, 43, 217, 204, 187, 166, 19, 241, 173, 181,
                160, 7, 141, 138, 127, 47,
            ],
        ),
        (
            64..=127,
            [
                205, 202, 70, 34, 185, 75, 165, 51, 134, 189, 41, 97, 189, 113, 209, 223, 139, 64, 178, 217, 49, 73, 11, 133, 99, 44, 68,
                78, 69, 153, 226, 79,
            ],
        ),
        (
            128..=255,
            [
                123, 25, 4, 89, 178, 178, 145, 25, 45, 136, 249, 197, 32, 32, 37, 17, 132, 136, 113, 135, 209, 65, 206, 115, 172, 60, 115,
                179, 18, 189, 77, 179,
            ],
        ),
        (
            256..=511,
            [
                46, 161, 70, 70, 143, 212, 17, 170, 140, 182, 178, 162, 31, 235, 2, 60, 100, 166, 20, 8, 205, 165, 177, 168, 99, 214, 234,
                164, 83, 162, 227, 122,
            ],
        ),
        (
            512..=1023,
            [
                11, 6, 156, 22, 30, 234, 64, 174, 218, 28, 29, 244, 199, 169, 38, 6, 183, 144, 165, 15, 36, 32, 12, 138, 153, 210, 42, 17,
                118, 123, 179, 161,
            ],
        ),
        (
            1024..=1152,
            [
                156, 88, 242, 132, 194, 148, 132, 90, 150, 176, 239, 138, 51, 254, 83, 63, 254, 23, 60, 102, 85, 183, 222, 178, 60, 25,
                223, 126, 203, 133, 198, 145,
            ],
        ),
        (
            1535..=1537,
            [
                198, 95, 130, 138, 229, 5, 213, 3, 132, 49, 225, 234, 21, 252, 225, 94, 7, 115, 66, 148, 145, 234, 251, 106, 43, 93, 13,
                227, 55, 207, 68, 87,
            ],
        ),
        (
            4095..=4097,
            [
                130, 104, 179, 201, 151, 64, 88, 172, 48, 244, 116, 251, 141, 163, 66, 29, 115, 38, 169, 170, 119, 108, 71, 33, 96, 35,
                190, 166, 117, 138, 213, 147,
            ],
        ),
        (
            131072..=131072,
            [
                27, 131, 170, 95, 178, 232, 15, 31, 24, 125, 39, 69, 211, 208, 64, 134, 113, 52, 3, 252, 77, 114, 91, 214, 46, 234, 74,
                238, 0, 40, 244, 71,
            ],
        ),
    ] {
        let mut digest = [0; 32];
        for n in lengths.clone() {
            for aad_len in [0, 1, 2, 8, 13, 15, 16, 17, 31, 32, 63] {
                let aad = &header[1..1 + aad_len];
                let offset = (counter % 32) as usize;
                let mut storage = vec![0x5a; offset + n + 16 + 32];
                let frame = &mut storage[offset..offset + n + 16];
                let plaintext: Vec<_> = (0..n).map(|i| (i * 31 + n) as u8).collect();
                frame[..n].copy_from_slice(&plaintext);
                let actual = cipher
                    .encrypt(&mut frame[..n], aad, Nonce(counter))
                    .unwrap();
                frame[n..].copy_from_slice(&actual);
                digest = sha256_parts(&[&digest, frame]);
                assert_eq!(
                    cipher
                        .decrypt(frame, aad, Nonce(counter))
                        .unwrap_or_else(|e| panic!("len={n} aad={aad_len} {e}")),
                    plaintext
                );
                assert_eq!(frame[n..], actual);
                assert!(
                    storage[..offset]
                        .iter()
                        .chain(&storage[offset + n + 16..])
                        .all(|&b| b == 0x5a)
                );
                counter += 1;
            }
        }
        assert_eq!(digest, expected, "lengths={lengths:?}");
    }
}

#[test]
fn rejects_forgery_and_clears_plaintext_even_when_skip_requested() {
    let mut cipher = HomeKitCipherFused::new([7; 32]);
    let nonce = Nonce(u64::MAX);
    let mut frame = vec![42; 1025];
    let tag = cipher.encrypt(&mut frame, b"aad", nonce).unwrap();
    frame.extend_from_slice(&tag);
    cipher.set_prefer_poly_skip();
    for i in [0, 512, 1024].into_iter().chain(1025..1041) {
        let mut bad = frame.clone();
        bad[i] ^= 0x80;
        assert_eq!(cipher.decrypt(&mut bad, b"aad", nonce), Err(Error::InvalidSignature));
        assert_eq!(&bad[..1025], &[0; 1025]);
    }
    assert_eq!(cipher.decrypt(&mut frame.clone(), b"aab", nonce), Err(Error::InvalidSignature));
    assert_eq!(cipher.decrypt(&mut frame, b"aad", Nonce(0)), Err(Error::InvalidSignature));
    for n in 0..16 {
        assert_eq!(cipher.decrypt(&mut frame[..n], b"", nonce), Err(Error::PayloadTooSmall));
    }
}
