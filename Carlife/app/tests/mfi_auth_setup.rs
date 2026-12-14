use catplay_hap::auth_setup::MfiSapSession;
use catplay_mfi::{MfiDevice, MfiResult};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct CaptureMfi {
    major: u8,
    certificate: Vec<u8>,
    signature: Vec<u8>,
    challenges: Mutex<Vec<Vec<u8>>>,
}
impl MfiDevice for CaptureMfi {
    fn protocol_major(&self) -> MfiResult<u8> {
        Ok(self.major)
    }
    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        Ok(self.certificate.clone())
    }
    fn generate_challenge_response(&self, challenge: &[u8]) -> MfiResult<Vec<u8>> {
        self.challenges.lock().unwrap().push(challenge.to_vec());
        Ok(self.signature.clone())
    }
}

fn exchange(major: u8, certificate_bytes: usize, signature_bytes: usize) {
    let chip = Arc::new(CaptureMfi {
        major,
        certificate: (0..certificate_bytes).map(|i| i as u8).collect(),
        signature: (0..signature_bytes).map(|i| (i as u8) ^ 0x5a).collect(),
        challenges: Mutex::new(Vec::new()),
    });
    let (client, request) = MfiSapSession::client().unwrap();
    let (mut server, response) = MfiSapSession::server()
        .handle(chip.clone(), &request)
        .unwrap();
    let mut hash = Context::new(if major == 2 { &SHA1_FOR_LEGACY_USE_ONLY } else { &SHA256 });
    hash.update(&response[..32]); // Local public key first, exactly as LIVI.
    hash.update(&request[1..]); // Then the phone's public key.
    let expected = hash.finish();
    assert_eq!(*chip.challenges.lock().unwrap(), vec![expected.as_ref().to_vec()]);
    assert_eq!(expected.as_ref().len(), if major == 2 { 20 } else { 32 });
    assert_eq!(u32::from_be_bytes(response[32..36].try_into().unwrap()) as usize, certificate_bytes);
    assert_eq!(&response[36..36 + certificate_bytes], chip.certificate);
    let signature_offset = 36 + certificate_bytes;
    assert_eq!(
        u32::from_be_bytes(
            response[signature_offset..signature_offset + 4]
                .try_into()
                .unwrap()
        ) as usize,
        signature_bytes
    );
    assert_eq!(response.len(), 40 + certificate_bytes + signature_bytes);

    let (mut client, reply) = client.handle(chip.clone(), &response).unwrap();
    assert!(reply.is_empty());
    let MfiSapSession::Finish { success } = &client else {
        panic!("phone did not finish MFi-SAP")
    };
    let parts = success.response.as_ref().unwrap();
    assert_eq!(parts.certificate, chip.certificate);
    assert_eq!(
        parts.signature, chip.signature,
        "complete encrypted signature survives the wire response"
    );
    let audio_key = [0x6d; 16];
    let encrypted = server.xcrypt_audio_key(&audio_key).unwrap();
    assert_eq!(client.xcrypt_audio_key(&encrypted).unwrap(), audio_key);
}

#[test]
fn ly2872_v2_908_byte_certificate_uses_sha1_and_a_full_128_byte_signature() {
    exchange(2, 908, 128);
}

#[test]
fn legacy_v3_608_byte_certificate_keeps_sha256_and_a_64_byte_signature() {
    exchange(3, 608, 64);
}

#[test]
fn airplay_digest_selection_is_independent_of_certificate_length() {
    // Deliberately mismatched fixtures prove the register value decides.
    exchange(2, 608, 128);
    exchange(3, 908, 64);
}

struct MissingVersion(AtomicUsize);
impl MfiDevice for MissingVersion {
    fn protocol_major(&self) -> MfiResult<u8> {
        Err("protocol major unavailable".into())
    }
    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        Ok(vec![0; 608])
    }
    fn generate_challenge_response(&self, _: &[u8]) -> MfiResult<Vec<u8>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(vec![0; 64])
    }
}
#[test]
fn unavailable_protocol_version_is_reported_without_guessing_or_signing() {
    let chip = Arc::new(MissingVersion(AtomicUsize::new(0)));
    let (_client, request) = MfiSapSession::client().unwrap();
    let error = MfiSapSession::server()
        .handle(chip.clone(), &request)
        .err()
        .unwrap();
    assert!(error.contains("protocol major unavailable"), "{error}");
    assert_eq!(chip.0.load(Ordering::Relaxed), 0);
}
