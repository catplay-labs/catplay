use super::*;

fn hex<const N: usize>(s: &str) -> [u8; N] {
    assert_eq!(s.len(), 2 * N);
    core::array::from_fn(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
}

#[test]
fn rfc7748_key_agreement() {
    let secret = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let mut bob = hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
    let alice_secret = EphemeralPrivateKey(Zeroizing::new(secret));
    let bob_secret = EphemeralPrivateKey(Zeroizing::new(hex(
        "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb",
    )));
    let alice = alice_secret.compute_public_key();
    assert_eq!(alice.0, hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
    assert_eq!(bob_secret.compute_public_key().0, bob);
    assert_eq!(alice_secret.agree(&bob).unwrap(), shared);
    assert_eq!(bob_secret.agree(&alice.0).unwrap(), shared);
    bob[31] |= 128;
    assert_eq!(x25519(&secret, &bob), shared);
}

#[test]
fn x25519_ephemeral_exchange_and_low_order() {
    for _ in 0..8 {
        let a = EphemeralPrivateKey::generate().unwrap();
        let b = EphemeralPrivateKey::generate().unwrap();
        let ap = a.compute_public_key();
        let bp = b.compute_public_key();
        assert_ne!(ap.0, bp.0);
        let shared = a.agree(&bp.0).unwrap();
        assert_eq!(b.agree(&ap.0).unwrap(), shared);
    }
    for u in [field::F::ZERO, field::F::ONE, field::F::ZERO - field::F::ONE] {
        assert!(
            EphemeralPrivateKey::generate()
                .unwrap()
                .agree(&u.encode())
                .is_err()
        );
    }
}

#[test]
fn rfc8032_empty_message() {
    let seed = hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let key = Ed25519KeyPair::from_seed(&seed);
    let pk = hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let sig = hex(concat!(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    ));
    assert_eq!(key.public.0, pk);
    assert_eq!(key.sign(b""), sig);
    VerificationKey(pk).verify(b"", &sig).unwrap();
}

#[test]
fn ed25519_signatures_across_block_boundaries() {
    // SHA-512 of the concatenated public keys and signatures from OpenSSL,
    // with seed i repeated 32 times and messages filled with 0x5a.
    let mut transcript = Vec::new();
    for (i, n) in [0, 1, 63, 64, 100, 111, 112, 127, 128, 1024]
        .into_iter()
        .enumerate()
    {
        let key = Ed25519KeyPair::from_seed(&[i as u8; 32]);
        let msg = &[0x5a; 1024][..n];
        let sig = key.sign(msg);
        transcript.extend_from_slice(key.public_key().as_ref());
        transcript.extend_from_slice(&sig);
        VerificationKey(key.public.0).verify(msg, &sig).unwrap();
    }
    assert_eq!(
        sha512_parts(&[&transcript]),
        hex(concat!(
            "5d515579bd4ec6e4577e965e42ef2a4517e899f944ee134b93ecbe2c04e03ea4",
            "7b746c88cfa7d6e5b059b99b869e60118c1e24d0fa7f77e7ed7f39bea8a6533e"
        ))
    );
}

#[test]
fn malformed_signatures_and_keys() {
    let key = Ed25519KeyPair::from_seed(&[7; 32]);
    let verifier = VerificationKey(key.public.0);
    let mut sig = key.sign(b"test");
    assert!(verifier.verify(b"other", &sig).is_err());
    assert!(verifier.verify(b"test", &sig[..63]).is_err());
    sig[0] ^= 1;
    assert!(verifier.verify(b"test", &sig).is_err());
    sig[0] ^= 1;
    sig[32..].copy_from_slice(&hex::<32>("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010"));
    assert!(verifier.verify(b"test", &sig).is_err());
    for bytes in [[0; 32], field::F::ONE.encode(), [255; 32]] {
        assert!(Point::decode(bytes).is_none());
    }
}

#[cfg(feature = "std")]
#[test]
fn pkcs8_identity_and_legacy_public_key_tag() {
    let current = hex::<83>(concat!(
        "3051020101300506032b657004220420",
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        "812100",
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    ));
    let mut legacy = current[..48].to_vec();
    legacy[1] = 0x53;
    legacy.extend_from_slice(&[0xa1, 0x23, 3, 0x21, 0]);
    legacy.extend_from_slice(&current[51..]);
    for doc in [&current[..], &legacy[..]] {
        let key = Ed25519KeyPair::from_pkcs8(doc).unwrap();
        assert_eq!(key.public_key().as_ref(), &current[51..]);
        assert_eq!(
            key.sign(b"test"),
            hex(concat!(
                "8f98b0264227f61f096b78dde3b0f00d1901ecfe10505e41473906907a52356b",
                "e9531ad76d4d01db07434d48935ef551de50542c3366d3fb750d8f06068c5f08"
            ))
        );
        let mut bad = doc.to_vec();
        bad[16] ^= 1;
        assert!(Ed25519KeyPair::from_pkcs8(&bad).is_err());
        assert!(Ed25519KeyPair::from_pkcs8(&doc[1..]).is_err());
    }
}

#[cfg(feature = "std")]
#[test]
fn pkcs8_attributes_preserve_identity() {
    let doc = Ed25519KeyPair::generate_pkcs8().unwrap();
    let identity = Ed25519KeyPair::from_pkcs8(&doc[..]).unwrap();
    // Existing readers skip the contents of the optional [0] attributes.
    for (length, attrs, payload) in [
        (&[83][..], &[0xa0, 0][..], 0),
        (&[0x81, 212], &[0xa0, 0x81, 128], 128),
        (&[0x82, 1, 85], &[0xa0, 0x82, 1, 0], 256),
    ] {
        let mut record = [&[0x30], length, &doc[2..48], attrs].concat();
        record.resize(record.len() + payload, 0);
        record.extend_from_slice(&doc[48..]);
        let key = Ed25519KeyPair::from_pkcs8(&record).unwrap();
        assert_eq!(key.sign(b"id"), identity.sign(b"id"));
        for len in 0..record.len() {
            assert!(Ed25519KeyPair::from_pkcs8(&record[..len]).is_err());
        }
        record.push(0);
        assert!(Ed25519KeyPair::from_pkcs8(&record).is_err());
    }
}

#[test]
fn field_wrap_and_maximal_limbs() {
    use super::field::F;
    let mut p = [255; 32];
    p[0] = 237;
    p[31] = 127;
    assert_eq!(F::from_bytes(&p).encode(), [0; 32]);
    let max = F::from_bytes(&[255; 32]);
    assert_eq!(max.encode(), F::small(18).encode());
    assert_eq!(max.square().encode(), F::small(324).encode());
    assert_eq!((max * max.invert()).encode(), F::ONE.encode());
    assert_eq!(((F::ZERO - F::ONE) + F::ONE).encode(), [0; 32]);
}

#[test]
fn field_products_and_inversion_chains() {
    // Stretch the loose limb with wraparound and successive additions.
    let mut x = field::F::from_bytes(&[255; 32]);
    let mut y = field::F::small(121665);
    for _ in 0..64 {
        x = (x + y) * (x - y);
        y = y.square() + x;
        assert_eq!(x.square().encode(), (x * x).encode());
        assert_eq!(x.sum(field::F::ZERO).mul_121665().encode(), (x * field::F::small(121665)).encode());
        assert_eq!((x * x.invert()).encode(), field::F::ONE.encode());
        assert_eq!(field::F::from_bytes(&x.encode()).encode(), x.encode());
    }
}

#[test]
fn verify_equation_at_scalar_boundaries() {
    // A = R = B gives [s]B - [k]A = R whenever s = k + 1 mod L.
    let mut order_minus_one = hex::<32>("ecd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010");
    let base = Point::BASE;
    let check = |s: [u8; 32], k: [u8; 32]| {
        assert!(Point::verify_equation(base, base, &s, &k));
        assert!(!Point::verify_equation(base, base, &k, &s));
    };
    check([0; 32], order_minus_one);
    let s = order_minus_one;
    order_minus_one[0] -= 1;
    check(s, order_minus_one);

    for i in [3, 5, 6, 7, 8, 63, 64, 127, 128, 191, 192, 251, 252] {
        let mut s = [0; 32];
        s[i / 8] = 1 << (i % 8);
        let mut k = s;
        k[i / 8] -= 1;
        k[..i / 8].fill(255);
        check(s, k);
    }
}

#[test]
fn signed_base_digits_match_binary_multiplication_and_montgomery() {
    let mut base = [0; 32];
    base[0] = 9;
    for byte in [0, 1, 7, 8, 0x78, 0x87, 0xf8, 0xff] {
        let mut k = [byte; 32];
        k[31] &= 127;
        assert_eq!(Point::mul_base(&k).encode(), Point::BASE.mul(&k).encode());
        clamp(&mut k);
        assert_eq!(Point::mul_base(&k).montgomery(), x25519(&k, &base));
    }
}
