#![allow(dead_code)]
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};

pub const KEY: [u8; 32] = [0x42; 32];

pub fn package(kind: u32, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 32];
    out[..4].copy_from_slice(&((32 + body.len()) as u32).to_be_bytes());
    out[16..20].copy_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(body);
    out
}

pub fn record_with_key(plain: &[u8], counter: u64, key: [u8; 32]) -> Vec<u8> {
    let aad = u16::try_from(plain.len()).unwrap().to_le_bytes();
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    let cipher = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &key).unwrap());
    let mut body = plain.to_vec();
    cipher
        .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(aad), &mut body)
        .unwrap();
    [aad.as_slice(), &body].concat()
}

pub fn record(plain: &[u8], counter: u64) -> Vec<u8> {
    record_with_key(plain, counter, KEY)
}

pub fn decode_packages(decoder: &mut catplay_rcs::protocol::PackageDecoder, mut bytes: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut output = Vec::new();
    while !bytes.is_empty() {
        if let Some(package) = decoder.next(&mut bytes).unwrap() {
            output.push(package);
        }
    }
    output
}
