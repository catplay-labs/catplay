use lycarplay_carlife_audio::{PcmError, PcmFormat, Resampler};

fn format(sample_rate: u32, channels: u8) -> PcmFormat {
    PcmFormat {
        sample_rate,
        channels,
        sample_bits: 16,
    }
}

#[test]
fn sixteen_to_twenty_four_khz_matches_known_integer_phase_values() {
    let mut resampler = Resampler::new(format(16000, 1), format(24000, 1)).unwrap();
    let mut output = Vec::new();
    resampler
        .process_into(&[0, 3000, 6000, 9000], &mut output)
        .unwrap();
    assert_eq!(output, [0, 1000, 3000, 5000, 7000, 9000]);
}

#[test]
fn rational_phase_and_filter_history_are_independent_of_chunk_boundaries() {
    for (input_rate, output_rate) in [
        (16000, 24000),
        (24000, 16000),
        (48000, 16000),
        (44100, 48000),
        (48000, 44100),
        (8000, 48000),
    ] {
        for channels in [1, 2] {
            let input: Vec<_> = (0..input_rate * 2 * u32::from(channels))
                .map(|n| (n * 571 % 30000) as i16)
                .collect();
            let mut whole =
                Resampler::new(format(input_rate, channels), format(output_rate, channels))
                    .unwrap();
            let mut expected = Vec::new();
            whole.process_into(&input, &mut expected).unwrap();
            let mut chunked =
                Resampler::new(format(input_rate, channels), format(output_rate, channels))
                    .unwrap();
            let mut scratch = Vec::new();
            let mut actual = Vec::new();
            for chunk in input.chunks(137 * usize::from(channels)) {
                chunked.process_into(chunk, &mut scratch).unwrap();
                actual.extend_from_slice(&scratch);
            }
            assert_eq!(
                actual, expected,
                "{input_rate}->{output_rate}, {channels} channels"
            );
            assert_eq!(
                actual.len(),
                output_rate as usize * 2 * usize::from(channels)
            );
        }
    }
}

#[test]
fn microphone_ten_ms_chunks_reuse_output_and_produce_exact_encoder_quanta() {
    let mut resampler = Resampler::new(format(16000, 1), format(24000, 1)).unwrap();
    let mut output = Vec::new();
    resampler.process_into(&[1000; 160], &mut output).unwrap();
    let pointer = output.as_ptr();
    let capacity = output.capacity();
    for _ in 0..6000 {
        resampler.process_into(&[1000; 160], &mut output).unwrap();
        assert_eq!(output.len(), 240);
        assert_eq!(output.as_ptr(), pointer);
        assert_eq!(output.capacity(), capacity);
    }
}

#[test]
fn channel_mapping_preserves_extremes_and_averages_without_integer_overflow() {
    let mut output = Vec::new();
    let mut mono = Resampler::new(format(48000, 2), format(48000, 1)).unwrap();
    mono.process_into(
        &[1000, -1000, 2000, 1000, 32767, 32767, -32768, -32768],
        &mut output,
    )
    .unwrap();
    assert_eq!(output, [0, 1500, 32767, -32768]);
    let mut stereo = Resampler::new(format(16000, 1), format(16000, 2)).unwrap();
    stereo.process_into(&[32767, -32768], &mut output).unwrap();
    assert_eq!(output, [32767, 32767, -32768, -32768]);
}

#[test]
fn downsampling_retains_the_existing_out_of_band_rejection() {
    fn energy(frequency: f64) -> f64 {
        let input: Vec<_> = (0..48000)
            .map(|n| {
                (12000.0 * (n as f64 * frequency * std::f64::consts::TAU / 48000.0).sin()) as i16
            })
            .collect();
        let mut resampler = Resampler::new(format(48000, 1), format(16000, 1)).unwrap();
        let mut output = Vec::new();
        resampler.process_into(&input, &mut output).unwrap();
        (output[500..]
            .iter()
            .map(|s| (*s as f64).powi(2))
            .sum::<f64>()
            / (output.len() - 500) as f64)
            .sqrt()
    }
    assert!(energy(10000.0) < energy(1000.0) * 0.05);
}

#[test]
fn invalid_frame_does_not_clear_reusable_output_or_advance_phase() {
    let mut resampler = Resampler::new(format(16000, 2), format(24000, 1)).unwrap();
    let mut output = vec![42];
    assert!(matches!(
        resampler.process_into(&[123], &mut output),
        Err(PcmError::IncompleteInputFrame {
            samples: 1,
            channels: 2
        })
    ));
    assert_eq!(output, [42]);
    let mut fresh = Resampler::new(format(16000, 2), format(24000, 1)).unwrap();
    let mut expected = Vec::new();
    fresh.process_into(&[3000, 6000], &mut expected).unwrap();
    resampler.process_into(&[3000, 6000], &mut output).unwrap();
    assert_eq!(output, expected);
}
