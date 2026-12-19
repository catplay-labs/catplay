use catplay_audio::{
    AudioStreamBasicDescription as Asbd,
    codec::{
        AudioDecoderFactory, AudioEncoderFactory,
        runtime::{AudioDecoderDispatch as Dec, AudioEncoderDispatch as Enc, CodecBackend as Backend, CodecOptions, OpusMode},
    },
};

#[test]
fn opus_stereo_requires_c_even_when_mono_rust_is_preferred() {
    let encoded = Asbd::fill_opus(48000, 2);
    let pcm = Asbd::fill_pcm(48000, 16, 16, 2, false);
    assert_eq!(Enc::new(pcm, encoded).is_ok(), cfg!(feature = "opus_enc"));
    assert_eq!(Dec::new(encoded).is_ok(), cfg!(feature = "opus_dec"));
    assert!(Enc::new_with_backend(pcm, encoded, Backend::NativeRust, CodecOptions::default()).is_err());
    assert!(Dec::new_with_backend(encoded, Backend::NativeRust, CodecOptions::default()).is_err());
}

#[test]
fn pcm_is_shared_and_compressed_encoder_input_is_rejected() {
    let pcm = Asbd::fill_pcm(24000, 16, 16, 1, false);
    let aac = Asbd::fill_aac_lc(24000, 1);
    assert!(Enc::new(pcm, pcm).is_ok());
    assert!(Dec::new(pcm).is_ok());
    assert!(Enc::new(aac, aac).is_err());
    for backend in [Backend::C, Backend::NativeRust] {
        assert!(Enc::supports_configuration(pcm, pcm, backend, CodecOptions::default()));
        assert!(Dec::supports_configuration(pcm, backend, CodecOptions::default()));
        assert!(!Enc::supports_configuration(aac, aac, backend, CodecOptions::default()));
    }
}

#[cfg(feature = "opus_enc")]
#[test]
fn c_encoder_rejects_decode_only_full_mode() {
    let a = Asbd::fill_opus(24000, 1);
    assert!(
        Enc::new_with_backend(
            Asbd::fill_pcm(24000, 16, 16, 1, false),
            a,
            Backend::C,
            CodecOptions {
                opus_mode: OpusMode::Full,
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn configuration_probe_distinguishes_native_opus_capabilities() {
    let opts = CodecOptions {
        opus_mode: OpusMode::Full,
        ..Default::default()
    };
    for rate in [8000, 12000, 16000, 24000, 48000] {
        assert_eq!(
            Dec::supports_configuration(Asbd::fill_opus(rate, 1), Backend::NativeRust, opts),
            cfg!(feature = "rust_opus_dec"),
            "mono at {rate} Hz"
        );
    }
    for (rate, channels) in [(32000, 1), (24000, 2)] {
        assert!(!Dec::supports_configuration(
            Asbd::fill_opus(rate, channels),
            Backend::NativeRust,
            opts
        ));
    }
}
