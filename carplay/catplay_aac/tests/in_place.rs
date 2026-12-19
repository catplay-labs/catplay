use catplay_aac::{
    config::{Config, ConfigError},
    decoder::{Decoder, DecoderScratch},
    encoder::{EncodeError, EncodeScratch, Encoder, EncoderSettings},
};

#[test]
fn encoder_constructors_validate_and_resolve_settings_identically() {
    let mut slot = Box::<Encoder>::new_uninit();
    let config = Config::lc(48_000, 2);
    let defaults = EncoderSettings::new(config, 128_000);
    for (settings, error) in [
        (
            EncoderSettings::new(Config::lc(48_000, 0), 128_000),
            EncodeError::Configuration(ConfigError::UnsupportedChannels),
        ),
        (EncoderSettings::new(config, 8_000), EncodeError::InvalidBitrate),
        (
            EncoderSettings {
                bandwidth_hz: 24_001,
                ..defaults
            },
            EncodeError::InvalidBandwidth,
        ),
    ] {
        assert_eq!(Encoder::with_settings(settings).err(), Some(error));
        assert_eq!(Encoder::init_in_place_with_settings(&mut slot, settings).err(), Some(error));
    }

    let direct = Encoder::with_settings(defaults).unwrap();
    let in_place = Encoder::init_in_place_with_settings(&mut slot, defaults).unwrap();
    assert_eq!(direct.settings().bandwidth_hz, 16_000);
    assert_eq!(in_place.settings().bandwidth_hz, direct.settings().bandwidth_hz);
}

#[test]
fn caller_owned_heap_initialization_preserves_codec_output() {
    let cfg = Config::lc(24000, 1);
    let mut enc = Box::<Encoder>::new_uninit();
    let enc = Encoder::init_in_place(&mut enc, cfg, 96000).unwrap();
    let mut es = Box::<EncodeScratch>::new_uninit();
    let es = EncodeScratch::init_in_place(&mut es);
    let mut dec = Box::<Decoder>::new_uninit();
    let dec = Decoder::init_in_place(&mut dec, cfg).unwrap();
    let mut ds = Box::<DecoderScratch>::new_uninit();
    let ds = DecoderScratch::init_in_place(&mut ds);
    let mut packet = [0; 1536];
    let bytes = enc.encode(&[0; 1024], &mut packet, es).unwrap();
    assert_eq!(dec.decode(&packet[..bytes], &mut [0; 1024], ds).unwrap(), 1024);
}

#[test]
fn encoder_initialization_respects_profile_stack_budget() {
    // The deployment/O3 budget is 32 KiB. Unoptimized debug retains nested
    // constructor temporaries and uses a separate explicit diagnostic budget.
    std::thread::Builder::new()
        .stack_size(if cfg!(debug_assertions) { 256 * 1024 } else { 32768 })
        .spawn(|| {
            let mut slot = Box::<Encoder>::new_uninit();
            Encoder::init_in_place(&mut slot, Config::lc(48000, 2), 128000).unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}
