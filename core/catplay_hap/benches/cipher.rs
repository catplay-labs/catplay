use catplay_hap::chacha::{HomeKitChaChaNonce, HomeKitCipherFast, HomeKitCipherFused};
use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

const ALIGNMENT: usize = 64;
const PAYLOAD_LEN: usize = 128 * 1024;
const FRAME_LEN: usize = PAYLOAD_LEN + 16;

fn storage(offset: usize) -> (Vec<u8>, usize) {
    let buf = vec![44; FRAME_LEN + ALIGNMENT];
    let start = buf.as_ptr().align_offset(ALIGNMENT) + offset;
    (buf, start)
}

fn cipher_encrypt_decrypt(c: &mut Criterion) {
    let mut group = c.benchmark_group("cipher");
    group.throughput(Throughput::Bytes(PAYLOAD_LEN as u64));

    macro_rules! compare {
        ($name:literal, $cipher:ty) => {
            for (alignment, offset) in [("aligned64", 0), ("unaligned", 1)] {
                let mut cipher = <$cipher>::new([42; 32]);
                let (mut wire, start) = storage(offset);
                let frame = &mut wire[start..start + FRAME_LEN];
                let tag = cipher
                    .encrypt(&mut frame[..PAYLOAD_LEN], &[], HomeKitChaChaNonce(0))
                    .unwrap();
                frame[PAYLOAD_LEN..].copy_from_slice(&tag);
                group.bench_function(format!("decrypt_{}_{alignment}", $name), |b| {
                    b.iter_batched_ref(
                        || {
                            let (mut buf, pos) = storage(offset);
                            buf[pos..pos + FRAME_LEN].copy_from_slice(frame);
                            (buf, pos)
                        },
                        |(buf, pos)| {
                            black_box(
                                cipher
                                    .decrypt(&mut buf[*pos..*pos + FRAME_LEN], &[], HomeKitChaChaNonce(0))
                                    .unwrap(),
                            );
                        },
                        BatchSize::PerIteration,
                    );
                });
                group.bench_function(format!("encrypt_{}_{alignment}", $name), |b| {
                    let mut nonce = HomeKitChaChaNonce(1);
                    b.iter(|| {
                        cipher
                            .encrypt(black_box(&mut frame[..PAYLOAD_LEN]), &[], nonce.advance().unwrap())
                            .unwrap()
                    });
                });
            }
        };
    }

    compare!("fast", HomeKitCipherFast);
    compare!("fused", HomeKitCipherFused);
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().without_plots();
    targets = cipher_encrypt_decrypt
}
criterion_main!(benches);
