use catplay_hap::srp::{self, Error};
use ring::digest::{Context, SHA256};

#[test]
fn reference_transcripts_with_and_without_cached_public_value() {
    let client = srp::Client::new();
    let server = srp::Server::new();
    let mut one = [0; 64];
    one[63] = 1;
    // SHA-256(v || PAD(A) || PAD(B) || S) from the former RustCrypto backend,
    // including the case where the public client value has 383 leading zeros.
    for (a, expected_hash) in [
        (
            [0x42; 64],
            [
                80, 189, 63, 36, 191, 173, 118, 161, 36, 13, 54, 120, 239, 34, 90, 161, 42, 252, 136, 17, 18, 233, 184, 1, 242, 204, 138,
                174, 98, 27, 224, 235,
            ],
        ),
        (
            one,
            [
                167, 253, 212, 39, 250, 93, 211, 217, 115, 101, 152, 44, 134, 105, 213, 238, 218, 177, 201, 5, 155, 213, 145, 150, 131,
                129, 21, 25, 236, 193, 147, 159,
            ],
        ),
    ] {
        let b = [0x24; 64];
        let salt = [0x19; 16];
        let verifier = client
            .compute_verifier(b"Pair-Setup", b"3939", &salt)
            .unwrap();
        let a_pub = client.compute_public_ephemeral(&a).unwrap();
        let b_pub = server.compute_public_ephemeral(&b, &verifier).unwrap();
        let key: srp::SmallVec<384> = client
            .process_reply(&a, b"Pair-Setup", b"3939", &salt, &b_pub)
            .unwrap();
        let (combined_a, combined_key) = client
            .exchange(&a, b"Pair-Setup", b"3939", &salt, &b_pub)
            .unwrap();
        assert_eq!(combined_a, a_pub);
        assert_eq!(combined_key, key);
        let mut transcript = Context::new(&SHA256);
        for bytes in [verifier.as_ref(), &a_pub, &b_pub, &key] {
            transcript.update(bytes);
        }
        assert_eq!(transcript.finish().as_ref(), expected_hash);
        assert_eq!(
            key,
            server
                .process_reply_legacy(&b, &verifier, &a_pub, None)
                .unwrap()
        );
        assert_eq!(
            key,
            server
                .process_reply_legacy(&b, &verifier, &a_pub, Some(&b_pub))
                .unwrap()
        );
        // A server that always recalculates B would also pass both checks above.
        let mut other_b = b_pub;
        other_b[0] ^= 1;
        assert_ne!(
            key,
            server
                .process_reply_legacy(&b, &verifier, &a_pub, Some(&other_b))
                .unwrap()
        );
        let first = a_pub.iter().position(|&byte| byte != 0).unwrap();
        let wire_a = &a_pub[first..];
        assert_eq!(
            key,
            server
                .process_reply_legacy(&b, &verifier, wire_a, Some(&b_pub))
                .unwrap()
        );
    }
}

#[test]
fn reject_invalid_public_values() {
    let client = srp::Client::new();
    let invalid = |e| assert_eq!(e, Error::InvalidPublicValue);
    invalid(
        client
            .process_reply(&[1; 64], b"u", b"p", b"s", &[0])
            .unwrap_err(),
    );
    invalid(
        client
            .exchange(&[1; 64], b"u", b"p", b"s", &[0])
            .unwrap_err(),
    );
    for cached in [None, Some(&[1][..])] {
        invalid(
            srp::Server::new()
                .process_reply_legacy(&[1; 64], &[1], &[0], cached)
                .unwrap_err(),
        );
    }
}

#[test]
fn public_ephemerals_have_fixed_width_and_left_padding() {
    let client = srp::Client::new();
    let server = srp::Server::new();
    let mut one = [0; 64];
    one[63] = 1;
    let mut expected = [0; 384];
    expected[383] = 5;
    let a_pub: [u8; 384] = client.compute_public_ephemeral(&one).unwrap();
    assert_eq!(a_pub, expected);
    // With v=0 the public server value is also g^b, so this exercises
    // leading zeros in the server output without relying on randomness.
    let b_pub: [u8; 384] = server.compute_public_ephemeral(&one, &[0]).unwrap();
    assert_eq!(b_pub, expected);
}
