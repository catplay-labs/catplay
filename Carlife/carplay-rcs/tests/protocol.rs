mod common;
use catplay_rcs::protocol::*;
use common::*;
use tokio::io::AsyncWriteExt;

#[test]
fn hkdf_matches_independent_sha512_vectors_including_signed_plist_seed() {
    // Expected values computed with Python stdlib hmac/hashlib, not the production HKDF.
    let secret: [u8; 32] = std::array::from_fn(|i| i as u8);
    for (seed, expected) in [
        (0, "5999343e2afc094c19dc632a6eccc14842cf808b5738813e059e716537c72139"),
        (u64::MAX, "738dbafeb6b578a77b07323adcf09867ec5921aac04031c4d6415974b6c5a80c"),
        (
            (-0x0123_4567_89ab_cdef_i64) as u64,
            "816bf67094fb73a3167902fed2c6df68b5f16725c24d9e14c53a42f0cfd4e3bc",
        ),
    ] {
        let key = derive_read_key(&secret, seed).unwrap();
        let hex = key.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex, expected);
    }
}

#[tokio::test]
async fn reads_headers_ciphertexts_and_tags_split_at_every_byte() {
    let wire = record(b"a split encrypted record", 0);
    let (mut sender, mut source) = tokio::io::duplex(1);
    let writer = tokio::spawn(async move {
        for byte in wire {
            sender.write_all(&[byte]).await.unwrap();
        }
    });
    let mut reader = RecordReader::new(KEY);
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), b"a split encrypted record");
    assert!(reader.read(&mut source).await.unwrap().is_none());
    writer.await.unwrap();
}

#[tokio::test]
async fn concatenated_records_increment_nonce_and_preserve_boundaries() {
    let wire = [record(b"first", 0), record(b"", 1), record(b"third", 2)].concat();
    let mut source = wire.as_slice();
    let mut reader = RecordReader::new(KEY);
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), b"first");
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), b"");
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), b"third");
    assert!(reader.read(&mut source).await.unwrap().is_none());
}

#[tokio::test]
async fn accepts_full_u16_record_without_unbounded_input_accumulation() {
    let plain = vec![0x72; MAX_RECORD_PLAINTEXT];
    let wire = record(&plain, 0);
    let mut source = wire.as_slice();
    let mut reader = RecordReader::new(KEY);
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), plain);
    assert!(reader.read(&mut source).await.unwrap().is_none());
}

#[tokio::test]
async fn rejects_ciphertext_and_tag_mutations_without_returning_plaintext() {
    for offset in [2, 3, 17, 30] {
        let mut wire = record(b"authenticated", 0);
        wire[offset] ^= 1;
        let mut source = wire.as_slice();
        let mut reader = RecordReader::new(KEY);
        assert!(matches!(
            reader.read(&mut source).await,
            Err(RcsError::Authentication { counter: 0 })
        ));
    }
}

#[tokio::test]
async fn rejects_wrong_key_and_replayed_counter() {
    let wire = record_with_key(b"other key", 0, [0x43; 32]);
    let mut source = wire.as_slice();
    assert!(matches!(
        RecordReader::new(KEY).read(&mut source).await,
        Err(RcsError::Authentication { counter: 0 })
    ));

    let wire = [record(b"one", 0), record(b"replay", 0)].concat();
    let mut source = wire.as_slice();
    let mut reader = RecordReader::new(KEY);
    assert_eq!(reader.read(&mut source).await.unwrap().unwrap(), b"one");
    assert!(matches!(
        reader.read(&mut source).await,
        Err(RcsError::Authentication { counter: 1 })
    ));
}

#[tokio::test]
async fn length_header_is_authenticated_aad() {
    let mut wire = record(b"payload", 0);
    wire[0] -= 1;
    let mut source = wire.as_slice();
    assert!(matches!(
        RecordReader::new(KEY).read(&mut source).await,
        Err(RcsError::Authentication { counter: 0 })
    ));
}

#[tokio::test]
async fn truncated_record_header_ciphertext_and_tag_are_errors() {
    let full = record(b"payload", 0);
    for cut in [1, 2, 3, full.len() - 1] {
        let mut source = &full[..cut];
        let error = RecordReader::new(KEY).read(&mut source).await.unwrap_err();
        match error {
            RcsError::Io { source, .. } => {
                assert_eq!(source.kind(), std::io::ErrorKind::UnexpectedEof)
            }
            error => panic!("unexpected error: {error:?}"),
        }
    }
}

#[test]
fn package_header_and_body_may_cross_every_record_boundary() {
    let wire = package(MSG_TYPE_COMM, b"raw iAP2 bytes");
    for cut in 1..wire.len() {
        let mut decoder = PackageDecoder::default();
        assert!(decode_packages(&mut decoder, &wire[..cut]).is_empty());
        assert_eq!(
            decode_packages(&mut decoder, &wire[cut..]),
            [(MSG_TYPE_COMM, b"raw iAP2 bytes".to_vec())]
        );
        decoder.finish().unwrap();
    }
}

#[test]
fn consecutive_packages_in_one_record_include_non_comm_and_empty_body() {
    let wire = [
        package(MSG_TYPE_COMM, b"first"),
        package(0x7069_6e67, b"ping"),
        package(MSG_TYPE_COMM, b""),
    ]
    .concat();
    let mut decoder = PackageDecoder::default();
    assert_eq!(
        decode_packages(&mut decoder, &wire),
        [
            (MSG_TYPE_COMM, b"first".to_vec()),
            (0x7069_6e67, b"ping".to_vec()),
            (MSG_TYPE_COMM, Vec::new()),
        ]
    );
    decoder.finish().unwrap();
}

#[test]
fn rejects_invalid_package_lengths_as_soon_as_header_arrives() {
    for size in [0, 1, 31, MAX_PACKAGE + 1, 1024 * 1024, u32::MAX as usize] {
        let mut header = [0; 32];
        header[..4].copy_from_slice(&(size as u32).to_be_bytes());
        let mut bytes = header.as_slice();
        assert!(matches!(PackageDecoder::default().next(&mut bytes), Err(RcsError::PackageLength { size: actual }) if actual == size));
        assert!(bytes.is_empty());
    }
}

#[test]
fn accepts_package_at_64_kib_limit_in_small_fragments() {
    let body = vec![0x55; MAX_PACKAGE - PACKAGE_HEADER_LEN];
    let wire = package(MSG_TYPE_COMM, &body);
    let mut decoder = PackageDecoder::default();
    let output: Vec<_> = wire
        .chunks(83)
        .flat_map(|chunk| decode_packages(&mut decoder, chunk))
        .collect();
    assert_eq!(output, [(MSG_TYPE_COMM, body)]);
    decoder.finish().unwrap();
}

#[test]
fn incomplete_package_header_and_body_fail_at_eof() {
    let wire = package(MSG_TYPE_COMM, b"body");
    for cut in [1, 31, 32, wire.len() - 1] {
        let mut decoder = PackageDecoder::default();
        assert!(decode_packages(&mut decoder, &wire[..cut]).is_empty());
        assert!(matches!(decoder.finish(), Err(RcsError::TruncatedPackage { buffered }) if buffered == cut));
    }
}

#[tokio::test]
async fn packages_split_across_authenticated_records_are_reassembled() {
    let packages = [package(MSG_TYPE_COMM, b"one"), package(MSG_TYPE_COMM, b"two")].concat();
    let wire: Vec<_> = packages
        .chunks(7)
        .enumerate()
        .flat_map(|(counter, chunk)| record(chunk, counter as u64))
        .collect();
    let mut source = wire.as_slice();
    let mut reader = RecordReader::new(KEY);
    let mut decoder = PackageDecoder::default();
    let mut output = Vec::new();
    while let Some(plain) = reader.read(&mut source).await.unwrap() {
        output.extend(decode_packages(&mut decoder, plain));
    }
    decoder.finish().unwrap();
    assert_eq!(output, [(MSG_TYPE_COMM, b"one".to_vec()), (MSG_TYPE_COMM, b"two".to_vec())]);
}
