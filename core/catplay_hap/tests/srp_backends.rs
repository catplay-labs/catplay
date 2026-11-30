use catplay_hap::srp::{self, Client, Error, Server, srp_crate, srp_rust};

fn backends() -> Vec<(Box<dyn Client>, Box<dyn Server>)> {
    #[allow(unused_mut)]
    let mut backends: Vec<(Box<dyn Client>, Box<dyn Server>)> = vec![
        (Box::new(srp_crate::Client::new()), Box::new(srp_crate::Server::new())),
        (Box::new(srp_rust::Client::new()), Box::new(srp_rust::Server::new())),
        (srp::new_client(), srp::new_server()),
    ];
    #[cfg(feature = "openssl")]
    backends.push((Box::new(srp::srp_openssl::Client::new()), Box::new(srp::srp_openssl::Server::new())));
    backends
}

#[test]
fn all_backends_interoperate_with_and_without_cached_public_value() {
    let mut one = [0; 64];
    one[63] = 1;
    for a in [[0x42; 64], one] {
        let b = [0x24; 64];
        let salt = [0x19; 16];
        let backends = backends();
        let expected_verifier: srp::SmallVec<384> = backends[0]
            .0
            .compute_verifier(b"Pair-Setup", b"3939", &salt)
            .unwrap();
        let expected_a_pub = backends[0].0.compute_public_ephemeral(&a).unwrap();
        let expected_b_pub = backends[0]
            .1
            .compute_public_ephemeral(&b, &expected_verifier)
            .unwrap();
        for (client, _) in &backends {
            let verifier = client
                .compute_verifier(b"Pair-Setup", b"3939", &salt)
                .unwrap();
            assert_eq!(verifier, expected_verifier);
            let a_pub = client.compute_public_ephemeral(&a).unwrap();
            assert_eq!(a_pub, expected_a_pub);
            for (_, server) in &backends {
                let b_pub = server.compute_public_ephemeral(&b, &verifier).unwrap();
                assert_eq!(b_pub, expected_b_pub);
                let key: srp::SmallVec<384> = client
                    .process_reply(&a, b"Pair-Setup", b"3939", &salt, &b_pub)
                    .unwrap();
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
    }
}

#[test]
fn invalid_public_values_preserve_backend_errors() {
    for (client, server) in backends() {
        assert!(
            client
                .process_reply(&[1; 64], b"u", b"p", b"s", &[0])
                .is_err()
        );
        assert!(
            server
                .process_reply_legacy(&[1; 64], &[1], &[0], None)
                .is_err()
        );
    }
    let client: &dyn Client = &srp_rust::Client::new();
    assert!(matches!(
        client.process_reply(&[1; 64], b"u", b"p", b"s", &[0]),
        Err(Error::Rust(_))
    ));
    let client: &dyn Client = &srp_crate::Client::new();
    assert!(matches!(client.process_reply(&[1; 64], b"u", b"p", b"s", &[0]), Err(Error::Srp(_))));
    #[cfg(feature = "openssl")]
    {
        let client: &dyn Client = &srp::srp_openssl::Client::new();
        assert!(matches!(
            client.process_reply(&[1; 64], b"u", b"p", b"s", &[0]),
            Err(Error::OpenSsl(_))
        ));
    }
}

#[test]
fn factories_preserve_backend_selection() {
    let client_error = srp::new_client()
        .process_reply(&[1; 64], b"u", b"p", b"s", &[0])
        .unwrap_err();
    let server_error = srp::new_server()
        .process_reply_legacy(&[1; 64], &[1], &[0], None)
        .unwrap_err();
    #[cfg(feature = "openssl")]
    {
        assert!(matches!(client_error, Error::OpenSsl(_)));
        assert!(matches!(server_error, Error::OpenSsl(_)));
    }
    #[cfg(not(feature = "openssl"))]
    {
        assert!(matches!(client_error, Error::Srp(_)));
        assert!(matches!(server_error, Error::Srp(_)));
    }
}

#[test]
fn public_ephemerals_have_fixed_width_and_left_padding() {
    let mut one = [0; 64];
    one[63] = 1;
    let mut expected = [0; 384];
    expected[383] = 5;
    for (client, server) in backends() {
        let a_pub: [u8; 384] = client.compute_public_ephemeral(&one).unwrap();
        assert_eq!(a_pub, expected);
        // With v=0 the public server value is also g^b, so this exercises
        // leading zeros in the server output without relying on randomness.
        let b_pub: [u8; 384] = server.compute_public_ephemeral(&one, &[0]).unwrap();
        assert_eq!(b_pub, expected);
    }
}
