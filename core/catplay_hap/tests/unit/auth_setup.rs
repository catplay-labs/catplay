
    use super::*;
    use catplay_mfi::MfiResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestMfiDevice {
        major: u8,
        cert_len: usize,
        challenge_len: Arc<AtomicUsize>,
    }

    impl MfiDevice for TestMfiDevice {
        fn protocol_major(&self) -> MfiResult<u8> { Ok(self.major) }
        fn read_certificate(&self) -> MfiResult<Vec<u8>> {
            Ok(vec![0x42; self.cert_len])
        }

        fn generate_challenge_response(&self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
            self.challenge_len.store(challenge.len(), Ordering::Relaxed);
            Ok(challenge.iter().copied().cycle().take(64).collect())
        }
    }

    #[test]
    fn uses_mfi_version_specific_auth_challenge_length() {
        for (major, cert_len, challenge_len) in [(2, 908, 20), (3, 608, 32), (2, 608, 20), (3, 908, 32)] {
            let recorded_len = Arc::new(AtomicUsize::new(0));
            let mfi = Arc::new(TestMfiDevice {
                major,
                cert_len,
                challenge_len: recorded_len.clone(),
            });
            let (_client, request) = MfiSapSession::client().unwrap();

            MfiSapSession::server().handle(mfi, &request).unwrap();

            assert_eq!(recorded_len.load(Ordering::Relaxed), challenge_len, "cert_len={cert_len}");
        }
    }

    #[test]
    fn iphone_reverse_auth_setup_round_trip() {
        let mfi = Arc::new(TestMfiDevice {
            major: 3,
            cert_len: 641,
            challenge_len: Arc::new(AtomicUsize::new(0)),
        });
        let (client, client_request) = MfiSapSession::client().unwrap();
        let server = MfiSapSession::server();

        let (mut server, server_response) = server.handle(mfi.clone(), &client_request).unwrap();
        let (client, client_response) = client.handle(mfi, &server_response).unwrap();

        assert!(client_response.is_empty());

        let MfiSapSession::Finish { success: server_success } = &server else {
            panic!("server did not finish");
        };

        let MfiSapSession::Finish { success: client_success } = &client else {
            panic!("client did not finish");
        };
        let Some(client_response_parts) = &client_success.response else {
            panic!("client did not receive response parts");
        };

        assert_eq!(server_success.shared_secret, client_success.shared_secret);
        assert_eq!(&server_response[..32], &client_response_parts.public_key);
        assert_eq!(client_response_parts.certificate, vec![0x42; 641]);
        assert_eq!(client_response_parts.signature.len(), 64);

        let key = [0xA5; 16];
        let encrypted = server.xcrypt_audio_key(&key).unwrap();
        assert_ne!(encrypted, key);

        let MfiSapSession::Finish {
            success: mut client_success,
        } = client
        else {
            panic!("client did not finish");
        };
        assert_eq!(client_success.xcrypt_audio_key(&encrypted).unwrap(), key);
    }
