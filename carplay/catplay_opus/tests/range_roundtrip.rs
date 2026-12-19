use catplay_opus::range::{Icdf8, RangeDecoder};
use catplay_opus::range_encoder::{EncodeError, RangeEncoder};
fn next(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

#[test]
fn implicit_silence_bits_only_change_the_counter_and_reject_overflow() {
    let mut bytes = [0; 32];
    let mut enc = RangeEncoder::new(&mut bytes).unwrap();
    let mut expected = enc.snapshot();
    let old_bytes = enc.buffer().to_vec();
    enc.account_bits(255).unwrap();
    expected.nbits_total += 255;
    assert_eq!(enc.snapshot(), expected);
    assert_eq!(enc.buffer(), old_bytes);
    assert_eq!(enc.tell(), 256);
    assert_eq!(enc.account_bits(u32::MAX), Err(EncodeError::BitCountOverflow));
    assert_eq!(enc.snapshot(), expected);
    enc.account_bits(i32::MAX as u32 - expected.nbits_total)
        .unwrap();
    // Finalization does not increment the bit counter and remains permitted.
    enc.done().unwrap();
    let mut dec = RangeDecoder::new(enc.buffer()).unwrap();
    let mut expected = dec.snapshot();
    dec.account_bits(255).unwrap();
    expected.nbits_total += 255;
    assert_eq!(dec.snapshot(), expected);
    assert_eq!(dec.tell(), 256);
    assert_eq!(dec.account_bits(u32::MAX), Err(catplay_opus::range::RangeError::BitCountOverflow));
    assert_eq!(dec.snapshot(), expected);
}

#[test]
fn rust_encoded_stream_roundtrips_with_patched_header_and_shrunk_storage() {
    let cdf = [230, 160, 32, 0];
    let model = Icdf8::new(&cdf, 8).unwrap();
    let mut seed = 0xf390_eb41;
    for _ in 0..256 {
        let mut bytes = [0; 2048];
        let mut enc = RangeEncoder::new(&mut bytes).unwrap();
        let mut values = Vec::new();
        enc.encode_bin(0, 1, 8).unwrap();
        for step in 0..256 {
            let value = match step % 4 {
                0 => {
                    let v = next(&mut seed) % 100_003;
                    enc.uint(v, 100_003).unwrap();
                    v
                }
                1 => {
                    let v = next(&mut seed) & 0x1ffffff;
                    enc.bits(v, 25).unwrap();
                    v
                }
                2 => {
                    let v = next(&mut seed) % 4;
                    enc.icdf(v as usize, &model).unwrap();
                    v
                }
                _ => {
                    let v = next(&mut seed) & 1;
                    enc.bit_logp(v != 0, 7).unwrap();
                    v
                }
            };
            values.push(value);
        }
        let header = next(&mut seed) & 255;
        enc.patch_initial_bits(header, 8).unwrap();
        enc.shrink(enc.tell().div_ceil(8) as usize).unwrap();
        let bytes = enc.finish().unwrap();
        let mut dec = RangeDecoder::new(bytes).unwrap();
        let got_header = dec.decode_bin(8).unwrap();
        assert_eq!(got_header, header);
        dec.update(got_header, got_header + 1, 256).unwrap();
        for (step, expected) in values.iter().copied().enumerate() {
            let value = match step % 4 {
                0 => dec.uint(100_003).unwrap(),
                1 => dec.bits(25).unwrap(),
                2 => dec.icdf(&model).unwrap() as u32,
                _ => u32::from(dec.bit_logp(7).unwrap()),
            };
            assert_eq!(value, expected, "step {step}");
        }
        assert!(!dec.has_error());
    }
}
