use catplay_hap::chacha::FastChaCha20;
use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

const DATA_LEN: usize = 128 * 1024;

fn bench_fast_chacha20_compare(c: &mut Criterion) {
    let key = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x10, 0x21, 0x32, 0x43, 0x54, 0x65,
        0x76, 0x87, 0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe, 0x0f,
    ];
    let nonce = [0x10, 0x32, 0x54, 0x76, 0x98, 0xba, 0xdc, 0xfe, 0x0f, 0xed, 0xcb, 0xa9];
    let plain = make_plaintext();

    let reference = encrypt_rustcrypto(&key, &nonce, &plain);
    let fast = encrypt_fast(&key, &nonce, &plain);
    assert_eq!(fast, reference, "ChaCha20 output differs from RustCrypto");

    let mut decrypt_check = fast.clone();
    let mut fast_cipher_dec = FastChaCha20::new(&key, &nonce);
    fast_cipher_dec.seek(64);
    fast_cipher_dec.apply_keystream(&mut decrypt_check);
    assert_eq!(decrypt_check, plain, "FastChaCha20 failed to decrypt its own ciphertext");

    let mut group = c.benchmark_group("fast_chacha20_compare");
    group.throughput(Throughput::Bytes(DATA_LEN as u64));

    group.bench_function(BenchmarkId::new("rustcrypto", "chacha20"), |b| {
        b.iter(|| {
            black_box(encrypt_rustcrypto(black_box(&key), black_box(&nonce), black_box(&plain)));
        });
    });

    group.bench_function(BenchmarkId::new("fast_chacha", "selected"), |b| {
        b.iter(|| black_box(encrypt_fast(black_box(&key), black_box(&nonce), black_box(&plain))));
    });

    group.finish();
}

fn make_plaintext() -> Vec<u8> {
    (0..DATA_LEN)
        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
        .collect()
}

fn encrypt_rustcrypto(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8]) -> Vec<u8> {
    let mut data = plain.to_vec();
    let mut cipher = chacha20::ChaCha20::new(key.into(), nonce.into());
    cipher.seek(64);
    cipher.apply_keystream(&mut data);
    data
}

fn encrypt_fast(key: &[u8; 32], nonce: &[u8; 12], plain: &[u8]) -> Vec<u8> {
    let mut data = plain.to_vec();
    let mut cipher = FastChaCha20::new(key, nonce);
    cipher.seek(64);
    cipher.apply_keystream(&mut data);
    data
}

criterion_group! {
    name = benches;
    config = Criterion::default().without_plots();
    targets = bench_fast_chacha20_compare
}
criterion_main!(benches);
