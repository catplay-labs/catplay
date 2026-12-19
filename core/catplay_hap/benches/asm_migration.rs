//! Identical harness for the old .S backend and compile-time asm! backends.
use catplay_hap::chacha::{FastChaCha20, FastPoly1305, HomeKitChaChaNonce, HomeKitCipherFast};
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

fn migration(c: &mut Criterion) {
    let mut group = c.benchmark_group("asm_migration");
    for len in [64, 1024, 128 * 1024] {
        group.throughput(Throughput::Bytes(len as u64));
        let mut data = vec![0x55; len];
        let mut chacha = FastChaCha20::new(&[0x37; 32], &[0x65; 12]);
        group.bench_with_input(BenchmarkId::new("xor", len), &len, |b, _| {
            b.iter(|| {
                chacha.set_counter(1);
                chacha.apply_keystream(black_box(&mut data));
                black_box(&data);
            });
        });
        group.bench_with_input(BenchmarkId::new("keystream", len), &len, |b, _| {
            b.iter(|| {
                chacha.set_counter(1);
                chacha.keystream_only(black_box(&mut data));
                black_box(&data);
            });
        });
        group.bench_with_input(BenchmarkId::new("poly1305", len), &len, |b, _| {
            b.iter(|| black_box(FastPoly1305::compute(black_box(&[0x37; 32]), black_box(&data))));
        });
        let mut cipher = HomeKitCipherFast::new([0x37; 32]);
        group.bench_with_input(BenchmarkId::new("homekit", len), &len, |b, _| {
            b.iter(|| {
                black_box(
                    cipher
                        .encrypt(black_box(&mut data), &[], HomeKitChaChaNonce(1))
                        .unwrap(),
                )
            });
        });
    }
    group.finish();
}
criterion_group! {
    name = benches;
    config = Criterion::default().without_plots();
    targets = migration
}
criterion_main!(benches);
