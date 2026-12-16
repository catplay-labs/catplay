#![cfg(all(feature = "rust_aac_enc", feature = "rust_aac_dec"))]
use catplay_audio::{
    AudioStreamBasicDescription as Asbd,
    codec::{
        AudioDecoder, AudioEncoder,
        runtime::{AudioDecoderDispatch, AudioEncoderDispatch, CodecBackend, CodecDispatchError, CodecOptions, NativeCodecError},
    },
};

#[test]
fn native_aac_partial_input_and_small_buffer_retry() {
    for encoded in [Asbd::fill_aac_lc(24000, 1), Asbd::fill_aac_eld(24000, 2)] {
        let pcm = Asbd::fill_pcm(24000, 16, 16, encoded.channels_per_frame as u8, false);
        let opts = CodecOptions::default();
        let mut enc = AudioEncoderDispatch::new_with_backend(pcm, encoded, CodecBackend::NativeRust, opts).unwrap();
        let mut dec = AudioDecoderDispatch::new_with_backend(encoded, CodecBackend::NativeRust, opts).unwrap();
        let n = encoded.frames_per_packet as usize * encoded.channels_per_frame as usize;
        let input: Vec<i16> = (0..n)
            .map(|i| ((i % 79) as i32 * 157 - 6000) as i16)
            .collect();
        let mut packet = vec![0; 4096];
        assert_eq!(enc.encode(&input[..n / 2], &mut packet).unwrap(), (0, n / 2));
        assert!(enc.encode(&input[n / 2..], &mut []).is_err());
        let (bytes, consumed) = enc.encode(&input[n / 2..], &mut packet).unwrap();
        assert!(bytes > 0);
        assert_eq!(consumed, n - n / 2);
        assert!(matches!(
            dec.decode(&packet[..bytes], &mut [0; 1]),
            Err(CodecDispatchError::Native(NativeCodecError::OutputTooSmall))
        ));
        let mut out = vec![0; n];
        assert_eq!(dec.decode(&packet[..bytes], &mut out).unwrap(), (n, bytes));
    }
}

#[test]
fn native_aac_rejects_unsupported_asbd() {
    let good = Asbd::fill_aac_lc(24000, 1);
    let opts = CodecOptions::default();
    for bad in [
        Asbd::fill_aac_lc(12345, 1),
        Asbd::fill_aac_lc(24000, 3),
        Asbd {
            frames_per_packet: 960,
            ..good
        },
    ] {
        assert!(AudioDecoderDispatch::new_with_backend(bad, CodecBackend::NativeRust, opts).is_err());
    }
    let float = Asbd::fill_pcm(24000, 32, 32, 1, true);
    assert!(AudioEncoderDispatch::new_with_backend(float, good, CodecBackend::NativeRust, opts).is_err());
}

#[test]
fn native_aac_lc_consumes_one_access_unit_at_a_time() {
    let aac = Asbd::fill_aac_lc(48_000, 2);
    let pcm = Asbd::fill_pcm(48_000, 16, 16, 2, false);
    let options = CodecOptions::default();
    let mut enc = AudioEncoderDispatch::new_with_backend(pcm, aac, CodecBackend::NativeRust, options).unwrap();
    let mut dec = AudioDecoderDispatch::new_with_backend(aac, CodecBackend::NativeRust, options).unwrap();
    let mut buffer = [0; 2048];
    let (first, _) = enc.encode(&[0; 2048], &mut buffer).unwrap();
    let (second, _) = enc.encode(&[1000; 2048], &mut buffer[first..]).unwrap();
    let mut out = [0; 2048];
    let packets = &buffer[..first + second];
    let (samples, consumed) = dec.decode(packets, &mut out).unwrap();
    assert_eq!((samples, consumed), (out.len(), first));
    assert_eq!(dec.decode(&packets[consumed..], &mut out).unwrap(), (out.len(), second));
}
