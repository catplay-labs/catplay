use super::*;
use crate::HomekitStorageFile;

// Regression vector derived independently with Python big integers and SHA-512,
// following Apple's libsrp (srp6_client.c / srp6_server.c):
//   a = SHA512(b"srp-padding-case" || 190_u32_be)
//   salt = [0x19; 16], b = [0x24; 64], I = "Pair-Setup", P = "3939"
//   u = SHA512(PAD384(A) || PAD384(B))
//   K = SHA512(minimal_be(S))
//   M1 = SHA512((H(N) xor H(g)) || H(I) || salt || A || B || K)
// A is sent as 383 bytes; only its input to the hash for u is padded.
// Keep K and M1 literal so the test stays independent of our SRP implementation.
const CLIENT_PRIVATE: [u8; 64] = [
    0xa1, 0xaa, 0x86, 0x60, 0x4c, 0xdb, 0xf4, 0xe4, 0x14, 0x08, 0xd4, 0x53, 0xd0, 0xbe, 0x91, 0x3d, 0x9d, 0x9b, 0xf8, 0x55, 0xf9, 0xda,
    0x2c, 0x63, 0x50, 0xfe, 0x8b, 0xf1, 0x45, 0x87, 0xc0, 0x69, 0x1d, 0x86, 0xd1, 0x5d, 0xe0, 0x6a, 0x51, 0x43, 0xa2, 0x99, 0x21, 0xa5,
    0xa2, 0xc7, 0xfb, 0x0c, 0xc6, 0xe8, 0xbc, 0x15, 0x58, 0xb3, 0xd3, 0x2d, 0x90, 0x3a, 0x64, 0x45, 0x73, 0x41, 0x61, 0xbd,
];

const REFERENCE_SESSION_KEY: [u8; 64] = [
    0x8a, 0xd0, 0x05, 0xe9, 0x18, 0x44, 0x0b, 0x18, 0x4b, 0x41, 0xdb, 0x3e, 0x70, 0xae, 0x9c, 0xec, 0x0a, 0x45, 0xc4, 0x87, 0x14, 0xa8,
    0x0e, 0xa3, 0x7a, 0x4c, 0x89, 0xd6, 0x68, 0x9f, 0x10, 0x59, 0xcf, 0xd9, 0xbb, 0x7a, 0xb5, 0x7c, 0x8a, 0x81, 0x3d, 0x6b, 0xc9, 0xa8,
    0xd7, 0x42, 0x50, 0x0a, 0x65, 0xe5, 0x59, 0xd3, 0xac, 0x4c, 0x3d, 0x42, 0x3f, 0xc8, 0x5e, 0xc3, 0x3c, 0x8b, 0x8e, 0xa0,
];

const REFERENCE_CLIENT_PROOF: [u8; 64] = [
    0x3d, 0x0d, 0x98, 0xd8, 0xdf, 0x20, 0x36, 0x47, 0x24, 0x5e, 0xe1, 0xef, 0x8e, 0xdf, 0xd9, 0x58, 0x42, 0x0f, 0x55, 0x41, 0x2d, 0x22,
    0x28, 0x69, 0x18, 0xf5, 0xdd, 0x3a, 0xfb, 0xc6, 0xf1, 0x51, 0x1a, 0x81, 0xaa, 0xdf, 0xee, 0x9f, 0x30, 0x42, 0x9d, 0x69, 0xfe, 0x90,
    0x29, 0x30, 0x09, 0x3e, 0x8b, 0x35, 0x79, 0x44, 0xa8, 0x0c, 0x16, 0xbd, 0x78, 0xa5, 0x87, 0x4d, 0xbf, 0xa9, 0x84, 0x34,
];

#[test]
fn pair_setup_accepts_383_byte_public_key_from_reference_controller() {
    let storage_controller = &*HomekitStorageFile::memory();
    let storage_accessory = &*HomekitStorageFile::memory();
    let salt = [0x19; 16];
    let b = [0x24; 64];
    let a_pub = srp::Client::new()
        .compute_public_ephemeral(&CLIENT_PRIVATE)
        .unwrap();
    // The SRP API now returns PAD384(A). Preserve the reference controller's
    // original minimal wire encoding so the regression still exercises short A.
    assert_eq!(a_pub[0], 0);
    assert_ne!(a_pub[1], 0);
    let a_pub = a_pub[1..].to_vec();
    assert_eq!(a_pub.len(), 383, "fixture must exercise a missing leading zero");
    let verifier = srp::Client::new()
        .compute_verifier(b"Pair-Setup", CARPLAY_MAGIC_PIN.as_bytes(), &salt)
        .unwrap();
    let b_pub = srp::Server::new()
        .compute_public_ephemeral(&b, &verifier)
        .unwrap();
    assert_eq!(b_pub.len(), 384);

    // Install deterministic state after M2 instead of injecting randomness into
    // production code. The reference controller has already processed M2.
    let accessory = PairSetup::M2 {
        salt,
        verifier: verifier.into(),
        b,
        b_pub,
    };
    let controller = PairSetup::M3 {
        a_pub: a_pub.clone(),
        a_proof: REFERENCE_CLIENT_PROOF,
        shared_secret: REFERENCE_SESSION_KEY,
    };
    let payload_m3 = vec![
        Value::State(StepNumber::SrpVerifyRequest as u8),
        Value::PublicKey(a_pub),
        Value::Proof(REFERENCE_CLIENT_PROOF.to_vec()),
    ]
    .encode();

    let (accessory, payload_m4) = accessory
        .handle(storage_accessory, &payload_m3)
        .expect("accessory must accept the reference M3 proof for a 383-byte A");
    let (controller, payload_m5) = controller
        .handle(storage_controller, &payload_m4)
        .expect("controller must accept the accessory M4 proof");
    let (accessory, payload_m6) = accessory
        .handle(storage_accessory, &payload_m5)
        .expect("accessory M5 failed");
    let (controller, _) = controller
        .handle(storage_controller, &payload_m6)
        .expect("controller M6 failed");

    assert_eq!(
        accessory,
        PairSetup::Finished {
            device_pairing_id: storage_controller.device_id(),
        }
    );
    assert_eq!(
        controller,
        PairSetup::Finished {
            device_pairing_id: storage_accessory.device_id(),
        }
    );
}

#[test]
fn test_pair_setup_end_to_end() {
    use catplay_tracing::logger::setup_test_logger;

    use crate::HomekitStorageFile;

    setup_test_logger(false);

    let storage_controller = &*HomekitStorageFile::memory();
    let storage_accessory = &*HomekitStorageFile::memory();

    let uuid_controller = storage_controller.device_id();
    let uuid_accessory = storage_accessory.device_id();

    let (controller, payload_m1) = PairSetup::client(CARPLAY_MAGIC_PIN);
    let accessory = PairSetup::server(CARPLAY_MAGIC_PIN);

    // --- M1: Controller -> Accessory ---
    let (accessory, payload_m2) = accessory
        .handle(storage_accessory, &payload_m1)
        .expect("accessory M1 failed");
    // --- M2: Accessory -> Controller ---
    let (controller, payload_m3) = controller
        .handle(storage_controller, &payload_m2)
        .expect("controller M2 failed");
    // --- M3: Controller -> Accessory ---
    let (accessory, payload_m4) = accessory
        .handle(storage_accessory, &payload_m3)
        .expect("accessory M3 failed");
    // --- M4: Accessory -> Controller ---
    let (controller, payload_m5) = controller
        .handle(storage_controller, &payload_m4)
        .expect("controller M4 failed");

    // --- M5: Controller -> Accessory ---
    let (accessory, payload_m6) = accessory
        .handle(storage_accessory, &payload_m5)
        .expect("accessory M5 failed");
    // --- M6: Accessory -> Controller ---
    let (controller, _) = controller
        .handle(storage_controller, &payload_m6)
        .expect("controller M6 failed");

    assert_eq!(
        accessory,
        PairSetup::Finished {
            device_pairing_id: uuid_controller
        }
    );
    assert_eq!(
        controller,
        PairSetup::Finished {
            device_pairing_id: uuid_accessory
        }
    )
}

#[test]
fn invalid_private_ephemeral_lengths_return_authentication_error() {
    for len in [0, 1, 63, 65, 128] {
        assert!(matches!(private_ephemeral(&vec![0; len]), Err(tlv::Error::Authentication)));
    }
    assert_eq!(private_ephemeral(&[7; 64]).unwrap(), &[7; 64]);
}
