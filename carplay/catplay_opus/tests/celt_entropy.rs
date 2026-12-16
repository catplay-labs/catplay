use catplay_opus::celt::bands::{BandConfig, BandsError, BandsScratch, quant_all_bands};
use catplay_opus::celt::entropy::*;
use catplay_opus::celt::rate::{BANDS, bits_to_pulses};
use catplay_opus::range::RangeDecoder;
use catplay_opus::range_encoder::RangeEncoder;

#[test]
fn pulse_payload_roundtrip_and_rejected_dimensions() {
    let vector = [-4, 0, 2, 0, 1, 0, -3, 0];
    let mut bytes = [0; 16];
    let mut encoder = RangeEncoder::new(&mut bytes).unwrap();
    encode_pulses(&mut encoder, &vector).unwrap();
    encoder.done().unwrap();
    let mut decoder = RangeDecoder::new(&bytes).unwrap();
    let mut output = [0; 8];
    assert_eq!(decode_pulses(&mut decoder, 10, &mut output).unwrap(), 30);
    assert_eq!(output, vector);
    for dimensions in [0, 1, 177, usize::MAX] {
        assert!(pulse_count(dimensions, 1).is_none());
    }
    assert!(pulse_count(2, usize::MAX).is_none());
    assert!(pulse_index(&[]).is_err());
    assert!(pulse_index(&[i32::MIN, 0]).is_err());
}

#[test]
fn nonpositive_budgets_select_zero_pulses_for_valid_bands() {
    for bits in [i32::MIN, i32::MIN + 1, -1, 0] {
        assert_eq!(bits_to_pulses(0, 0, bits), Ok(0));
        assert_eq!(bits_to_pulses(BANDS, 0, bits), Err(EntropyError::InvalidConfiguration));
    }
}

#[test]
fn excessive_time_splitting_is_rejected_before_decoding() {
    let mut decoder = RangeDecoder::new(&[]).unwrap();
    let initial = decoder.snapshot();
    let mut samples = [1; 960];
    let mut masks = [0; BANDS];
    let mut seed = 0;
    let mut scratch = BandsScratch::new();
    // At LM=3, a transient has eight blocks. A single further split is legal.
    let mut config = BandConfig {
        start: 17,
        end: 18,
        lm: 3,
        short_blocks: true,
        spread: 0,
        tf_res: [0; BANDS],
        total_bits: 0,
        balance: 0,
        coded_bands: 18,
        avoid_split_noise: false,
    };
    for resolution in [-3, -2, -1] {
        config.tf_res[17] = resolution;
        let result = quant_all_bands(
            &mut Coder::Decode(&mut decoder),
            &config,
            &mut samples,
            &[0; BANDS],
            &mut masks,
            &mut seed,
            &mut scratch,
        );
        if resolution == -1 {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(result, Err(BandsError::InvalidConfiguration));
            assert_eq!(decoder.snapshot(), initial);
            assert_eq!(samples, [1; 960]);
        }
    }
}
