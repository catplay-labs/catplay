use catplay_opus::voice;

#[test]
fn invalid_input_and_capacity_do_not_advance_encoder_state() {
    let mut encoder = voice::Encoder::new(voice::Config::default()).unwrap();
    let mut control = encoder.clone();
    let mut scratch = voice::EncodeScratch::new();
    let mut output = [0; 400];
    assert_eq!(
        encoder.encode(&[], &mut output, &mut scratch),
        Err(voice::VoiceError::InvalidDuration)
    );
    assert_eq!(
        encoder.encode(&[0; 479], &mut output, &mut scratch),
        Err(voice::VoiceError::InvalidDuration)
    );
    assert_eq!(
        encoder.encode(&[0; 480], &mut output[..1], &mut scratch),
        Err(voice::VoiceError::OutputTooSmall)
    );
    assert!(encoder.maximum_packet_bytes(0).is_err());
    assert!(encoder.maximum_packet_bytes(10).is_err());
    assert!(encoder.maximum_packet_bytes(140).is_err());
    let input = [1234; 1920];
    let first = encoder.encode(&input, &mut output, &mut scratch).unwrap();
    let mut expected = [0; 400];
    let second = control.encode(&input, &mut expected, &mut scratch).unwrap();
    assert_eq!(first, second);
    assert_eq!(output[..first], expected[..second]);
}

#[test]
fn facade_preserves_full_fixed_voip_packet_and_cbr_rounding() {
    use catplay_opus::voice_encoder;
    for rate in [16_000, 24_000, 48_000] {
        for complexity in [0, 1] {
            let config = voice::Config {
                sample_rate: rate,
                bitrate: 12_345,
                complexity,
            };
            let mut facade = voice::Encoder::new(config).unwrap();
            let mut direct = voice_encoder::Encoder::new(config).unwrap();
            let mut facade_work = voice::EncodeScratch::new();
            let mut direct_work = voice_encoder::Scratch::new();
            assert_eq!(facade.maximum_packet_bytes(20).unwrap(), direct.maximum_packet_bytes());
            for frame in 0..8 {
                let pcm: Vec<i16> = (0..rate as usize / 50)
                    .map(|i| if frame < 2 { 0 } else { ((i % 173) as i16 - 86) * 96 })
                    .collect();
                let mut actual = [0; 160];
                let mut expected = [0; 160];
                let n = facade.encode(&pcm, &mut actual, &mut facade_work).unwrap();
                let m = direct
                    .encode20(&pcm, &mut expected, &mut direct_work)
                    .unwrap();
                assert_eq!(&actual[..n], &expected[..m], "rate={rate}, complexity={complexity}, frame={frame}");
            }
        }
    }
}

#[test]
fn facade_preserves_configuration_error_variants() {
    use catplay_opus::silk::EncoderError;
    for (config, expected) in [
        (
            voice::Config {
                sample_rate: 12345,
                ..Default::default()
            },
            EncoderError::InvalidSampleRate,
        ),
        (
            voice::Config {
                bitrate: 11999,
                ..Default::default()
            },
            EncoderError::InvalidBitrate,
        ),
        (
            voice::Config {
                complexity: 2,
                ..Default::default()
            },
            EncoderError::InvalidComplexity,
        ),
    ] {
        assert_eq!(voice::Encoder::new(config).err(), Some(voice::VoiceError::Encoder(expected)));
    }
}
