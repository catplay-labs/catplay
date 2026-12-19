use catplay_hap::chacha::FastPoly1305;

#[test]
fn rfc7539_poly1305() {
    let key = [
        0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5, 0x06, 0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d,
        0xb2, 0xfd, 0x4a, 0xbf, 0xf6, 0xaf, 0x41, 0x49, 0xf5, 0x1b,
    ];
    let msg = b"Cryptographic Forum Research Group";
    let expected = [
        0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c, 0x01, 0x27, 0xa9,
    ];

    let mut poly = FastPoly1305::new(&key);
    poly.update(msg);
    assert_eq!(poly.finalize(), expected);
    assert_eq!(FastPoly1305::compute(&key, msg), expected);
}

#[test]
fn streamed_and_reset_poly1305_match_rustcrypto() {
    use poly1305::universal_hash::KeyInit;
    for seed in [0u8, 0x37, 0xff] {
        let key = [seed; 32];
        let storage: Vec<u8> = (0..1100)
            .map(|i| (i as u8).wrapping_mul(37).wrapping_add(seed))
            .collect();
        for len in [0, 1, 15, 16, 17, 63, 64, 65, 129, 1024] {
            for offset in 0..4 {
                let data = &storage[offset..offset + len];
                let expected = poly1305::Poly1305::new((&key).into()).compute_unpadded(data);
                assert_eq!(FastPoly1305::compute(&key, data).as_slice(), expected.as_slice());
                for chunk in [1, 15, 16, 17, 65] {
                    let mut poly = FastPoly1305::new(&[0x11; 32]);
                    poly.update(&[0x66; 15]);
                    poly.reset(&key);
                    for part in data.chunks(chunk) {
                        poly.update(part);
                    }
                    assert_eq!(poly.finalize().as_slice(), expected.as_slice());
                }
            }
        }
    }
}

#[test]
fn mixed_batches_empty_updates_and_cloned_states_match_rustcrypto() {
    use poly1305::universal_hash::KeyInit;
    let key = core::array::from_fn(|i| (i as u8).wrapping_mul(73).wrapping_add(29));
    let storage: Vec<u8> = (0..4144)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
        .collect();
    for offset in 0..16 {
        let input = &storage[offset..offset + 4097];
        let expected = poly1305::Poly1305::new((&key).into()).compute_unpadded(input);
        let mut poly = FastPoly1305::new(&key);
        poly.update(&input[..128]);
        poly.update(&[]);
        let mut fork = poly.clone();
        let mut position = 128;
        // Force long vector batches, short scalar batches and buffered tails
        // to hand the same accumulator back and forth without changing the MAC.
        for len in [16, 256, 1, 512, 127, 1024] {
            poly.update(&input[position..position + len]);
            poly.update(&[]);
            position += len;
        }
        poly.update(&input[position..]);
        assert_eq!(poly.finalize().as_slice(), expected.as_slice());

        let mut changed = input.to_vec();
        changed[128] ^= 0x80;
        fork.update(&changed[128..]);
        let expected_fork = poly1305::Poly1305::new((&key).into()).compute_unpadded(&changed);
        assert_eq!(fork.finalize().as_slice(), expected_fork.as_slice());
    }
}
