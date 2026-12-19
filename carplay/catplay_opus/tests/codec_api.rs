use catplay_opus::{
    celt::codec::{CodecScratch, MonoDecoder, MonoEncoder},
    opus_decoder::{Decoder24k, DecoderScratch},
    packet::{Mode, Packet, Toc},
    packet_builder::{PacketBuildError, PacketBuilder},
    voice,
};

#[test]
fn voice_aggregation_preserves_duration_and_decodes_nonzero_audio() {
    let mut enc_work = voice::EncodeScratch::new();
    let mut dec_work = DecoderScratch::new();
    for rate in [16_000, 24_000, 48_000] {
        for complexity in [0, 1] {
            let mut encoder = voice::Encoder::new(voice::Config {
                sample_rate: rate,
                bitrate: 24_000,
                complexity,
            })
            .unwrap();
            let mut decoder = Decoder24k::new();
            let mut energy = 0u64;
            for duration in [20, 40, 60, 80, 100, 120] {
                let input: Vec<i16> = (0..rate as usize * duration as usize / 1000)
                    .map(|i| ((i % 173) as i16 - 86) * 96)
                    .collect();
                let mut packet = vec![0; encoder.maximum_packet_bytes(duration).unwrap()];
                let bytes = encoder.encode(&input, &mut packet, &mut enc_work).unwrap();
                let parsed = Packet::parse(&packet[..bytes]).unwrap();
                assert_eq!(parsed.mode(), Mode::Silk);
                assert_eq!(parsed.channels(), 1);
                assert_eq!(parsed.frame_count(), duration as usize / 20);
                assert_eq!(parsed.samples(24_000).unwrap(), duration as usize * 24);
                let mut output = vec![0; duration as usize * 24];
                assert_eq!(
                    decoder
                        .decode(&packet[..bytes], &mut output, &mut dec_work)
                        .unwrap(),
                    output.len()
                );
                energy += output
                    .iter()
                    .map(|&x| (i64::from(x) * i64::from(x)) as u64)
                    .sum::<u64>();
            }
            assert!(energy > 1_000_000, "rate={rate}, complexity={complexity}");
        }
    }
}

#[test]
fn celt_encodes_all_frame_durations_and_rates_with_matching_final_range() {
    let mut work = CodecScratch::new();
    for rate in [8_000, 12_000, 16_000, 24_000, 48_000] {
        let mut encoder = MonoEncoder::new(rate).unwrap();
        let mut decoder = MonoDecoder::new(rate).unwrap();
        let mut energy = 0u64;
        for duration_quarters in [1, 2, 4, 8] {
            let samples = rate as usize * duration_quarters / 400;
            for frame in 0..4 {
                let input: Vec<i16> = (0..samples)
                    .map(|i| (((frame * samples + i) % 97) as i16 - 48) * 160)
                    .collect();
                let mut packet = [0; 96];
                let bytes = encoder.encode(&input, &mut packet, &mut work).unwrap();
                assert_eq!(bytes, packet.len());
                let parsed = Packet::parse(&packet).unwrap();
                assert_eq!(parsed.mode(), Mode::Celt);
                assert_eq!(parsed.samples(rate).unwrap(), samples);
                let mut output = vec![0; samples];
                assert_eq!(decoder.decode(&packet, &mut output, &mut work).unwrap(), samples);
                assert_eq!(decoder.final_range(), encoder.final_range());
                energy += output
                    .iter()
                    .map(|&x| (i64::from(x) * i64::from(x)) as u64)
                    .sum::<u64>();
            }
        }
        assert!(energy > 1_000_000, "rate={rate}");
    }
}

#[test]
fn packet_builder_roundtrips_all_tocs_cbr_vbr_and_padding() {
    for configuration in 0..32 {
        for stereo in [0, 4] {
            let toc = Toc::new(configuration << 3 | stereo);
            let limit = 120_000 / toc.frame_duration_us() as usize;
            for count in [1, 2, limit] {
                for variable in [false, true] {
                    let frames: Vec<Vec<u8>> = (0..count)
                        .map(|i| {
                            let length = if variable { [0, 1, 251, 252, 1275][i % 5] } else { 252 };
                            (0..length).map(|j| (j + i) as u8).collect()
                        })
                        .collect();
                    let mut builder = PacketBuilder::new();
                    for frame in &frames {
                        builder.push_frame(toc, frame).unwrap();
                    }
                    let compact = builder.packet_len().unwrap();
                    for padding in [0, 1, 255, 510] {
                        let mut output = vec![0xA5; compact + padding + 8];
                        let written = if padding == 0 {
                            builder.write(&mut output).unwrap()
                        } else {
                            builder
                                .write_padded(&mut output, compact + padding)
                                .unwrap()
                        };
                        assert_eq!(written, compact + padding);
                        assert!(output[written..].iter().all(|&b| b == 0xA5));
                        let packet = Packet::parse(&output[..written]).unwrap();
                        assert_eq!(packet.frame_count(), count);
                        for (actual, expected) in packet.frames().zip(&frames) {
                            assert_eq!(actual, expected);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn packet_builder_rejects_bad_inputs_before_changing_frames_or_output() {
    let mut builder = PacketBuilder::new();
    let packet = [0x80, 1, 2, 3];
    builder.push_packet(&packet).unwrap();
    let before = builder.frames().to_vec();
    for invalid in [&[][..], &[0x83, 0][..], &[0x83, 63][..], &[0x81, 1][..]] {
        assert_eq!(builder.push_packet(invalid), Err(PacketBuildError::InvalidPacket));
        assert_eq!(builder.frames(), before);
    }
    let extension_padding = [0x83, 0x41, 2, 0x99, 0x80, 0x55];
    assert_eq!(
        builder.push_packet(&extension_padding),
        Err(PacketBuildError::ExtensionsUnsupported)
    );
    assert_eq!(builder.frames(), before);
    builder
        .push_packet_discard_padding(&extension_padding)
        .unwrap();
    let mut output = [0xCC; 32];
    let length = builder.write(&mut output).unwrap();
    assert_eq!(&output[..length], &[0x82, 3, 1, 2, 3, 0x99]);
    for capacity in 0..length {
        let mut output = vec![0xA5; capacity];
        assert_eq!(builder.write(&mut output), Err(PacketBuildError::OutputTooSmall));
        assert!(output.iter().all(|&b| b == 0xA5));
    }
}
