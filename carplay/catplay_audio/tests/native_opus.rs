#![cfg(all(feature = "rust_opus_enc", feature = "rust_opus_dec"))]
use catplay_audio::{
    AudioStreamBasicDescription as Asbd,
    codec::{
        AudioDecoder, AudioEncoder,
        runtime::{
            AudioDecoderDispatch as Dec, AudioEncoderDispatch as Enc, CodecBackend as Backend, CodecDispatchError, CodecOptions,
            NativeCodecError, OpusMode,
        },
    },
};
#[test]
fn celt_all_rates_partial_retry_and_plc() {
    for rate in [8000, 12000, 16000, 24000, 48000] {
        let encoded = Asbd::fill_opus(rate, 1);
        let input = Asbd::fill_pcm(rate, 16, 16, 1, false);
        let options = CodecOptions {
            bitrate: Some(32000),
            opus_mode: OpusMode::Celt,
            ..Default::default()
        };
        let mut enc = Enc::new_with_backend(input, encoded, Backend::NativeRust, options).unwrap();
        let mut dec = Dec::new_with_backend(encoded, Backend::NativeRust, options).unwrap();
        let n = rate as usize / 50;
        let pcm = vec![600; n];
        let mut packet = [0; 2000];
        assert_eq!(enc.encode(&pcm[..n / 2], &mut packet).unwrap(), (0, n / 2));
        assert!(enc.encode(&pcm[n / 2..], &mut []).is_err());
        let (bytes, used) = enc.encode(&pcm[n / 2..], &mut packet).unwrap();
        assert_eq!((bytes, used), (80, n / 2));
        assert!(dec.decode(&packet[..bytes], &mut [0; 1]).is_err());
        let mut output = vec![0; n];
        assert_eq!(dec.decode(&packet[..bytes], &mut output).unwrap(), (n, bytes));
        assert!(dec.conceal_lost_packet(&mut [0; 1]).is_err());
        assert_eq!(dec.conceal_lost_packet(&mut output).unwrap(), n);
    }
}
#[test]
fn voice_all_rates_and_full24k_decode() {
    for rate in [16000, 24000, 48000] {
        let a = Asbd::fill_opus(rate, 1);
        let opts = CodecOptions {
            bitrate: Some(32000),
            complexity: Some(1),
            opus_mode: OpusMode::Voice,
        };
        let mut enc = Enc::new_with_backend(Asbd::fill_pcm(rate, 16, 16, 1, false), a, Backend::NativeRust, opts).unwrap();
        let pcm = vec![0; rate as usize / 50];
        let mut packet = [0; 2000];
        let (bytes, used) = enc.encode(&pcm, &mut packet).unwrap();
        assert!(bytes > 0);
        assert_eq!(used, pcm.len());
        let mut dec = Dec::new_with_backend(
            Asbd::fill_opus(24000, 1),
            Backend::NativeRust,
            CodecOptions {
                opus_mode: OpusMode::Full,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dec.decode(&packet[..bytes], &mut [0; 480]).unwrap(), (480, bytes));
        assert_eq!(dec.conceal_lost_packet(&mut [0; 480]).unwrap(), 480);
    }
}
#[test]
fn unsupported_opus_is_explicit() {
    for (rate, ch, mode) in [(32000, 1, OpusMode::Full), (24000, 2, OpusMode::Celt), (12345, 1, OpusMode::Celt)] {
        assert!(
            Dec::new_with_backend(
                Asbd::fill_opus(rate, ch),
                Backend::NativeRust,
                CodecOptions {
                    opus_mode: mode,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    for rate in [8000, 12000] {
        assert!(
            Enc::new_with_backend(
                Asbd::fill_pcm(rate, 16, 16, 1, false),
                Asbd::fill_opus(rate, 1),
                Backend::NativeRust,
                CodecOptions {
                    opus_mode: OpusMode::Voice,
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
}

#[test]
fn plc_preserves_complete_packet_duration() {
    for mode in [OpusMode::Celt, OpusMode::Full] {
        let mut dec = Dec::new_with_backend(
            Asbd::fill_opus(24000, 1),
            Backend::NativeRust,
            CodecOptions {
                opus_mode: mode,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(dec.decode(&[], &mut [0; 960]).is_err());
        assert!(matches!(
            dec.decode(&[0x99], &mut [0; 480]),
            Err(CodecDispatchError::Native(NativeCodecError::OutputTooSmall))
        ));
        // Two equal-size CELT frames, 20ms each; empty payload is standardized loss concealment.
        assert_eq!(dec.decode(&[0x99], &mut [0; 960]).unwrap(), (960, 1));
        assert!(dec.conceal_lost_packet(&mut [0; 480]).is_err());
        assert_eq!(dec.conceal_lost_packet(&mut [0; 960]).unwrap(), 960);
    }
}

#[test]
fn full_decoder_exposes_all_pcm_rates_for_voice_and_celt_packets() {
    for input_rate in [16000, 24000, 48000] {
        for mode in [OpusMode::Voice, OpusMode::Celt] {
            let options = CodecOptions {
                bitrate: Some(32000),
                complexity: Some(1),
                opus_mode: mode,
            };
            let mut encoder = Enc::new_with_backend(
                Asbd::fill_pcm(input_rate, 16, 16, 1, false),
                Asbd::fill_opus(input_rate, 1),
                Backend::NativeRust,
                options,
            )
            .unwrap();
            let input: Vec<i16> = (0..input_rate as usize / 50)
                .map(|i| ((i % 73) as i32 * 617 - 22000) as i16)
                .collect();
            let mut packet = [0_u8; 2000];
            let (bytes, used) = encoder.encode(&input, &mut packet).unwrap();
            assert_eq!(used, input.len());
            for output_rate in [8000, 12000, 16000, 24000, 48000] {
                let a = Asbd::fill_opus(output_rate, 1);
                let options = CodecOptions {
                    opus_mode: OpusMode::Full,
                    ..Default::default()
                };
                let mut decoder = Dec::new_with_backend(a, Backend::NativeRust, options).unwrap();
                let mut fresh = Dec::new_with_backend(a, Backend::NativeRust, options).unwrap();
                assert_eq!(decoder.output_type().sample_rate, output_rate);
                let n = output_rate as usize / 50;
                assert!(
                    decoder
                        .decode(&packet[..bytes], &mut vec![0; n - 1])
                        .is_err()
                );
                let mut actual = vec![0_i16; n];
                let mut expected = vec![0_i16; n];
                assert_eq!(decoder.decode(&packet[..bytes], &mut actual).unwrap(), (n, bytes));
                assert_eq!(fresh.decode(&packet[..bytes], &mut expected).unwrap(), (n, bytes));
                assert_eq!(actual, expected, "short output retry preserves decoder, rate={output_rate}");
                assert_eq!(decoder.conceal_lost_packet(&mut actual).unwrap(), n);
            }
        }
    }
}
