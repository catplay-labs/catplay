//! Payload limits and optional quantizer modes require no external oracle.
use catplay_aac::{
    config::{Config, Profile},
    decoder::{Decoder, DecoderScratch},
    encoder::{EncodeScratch, Encoder, EncoderSettings},
};

#[test]
fn minimum_payload_budgets_and_quantizer_options_produce_decodable_frames() {
    let mut random = 0x5ca7_8e21u32;
    let mut work = EncodeScratch::new();
    let mut decode_work = DecoderScratch::new();
    let mut input = [0i16; 2048];
    let mut actual = [0i16; 2048];
    let mut packet = [0u8; 1536];
    for (profile, frame_length) in [(Profile::Lc, 1024), (Profile::Lc, 960), (Profile::Eld, 512), (Profile::Eld, 480)] {
        for (rate_index, sample_rate) in [8000u32, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000]
            .into_iter()
            .enumerate()
        {
            let channels = (1 + rate_index % 2) as u8;
            let config = Config {
                profile,
                sample_rate,
                channels,
                frame_length,
            };
            let bitrate = (16 * 8 * sample_rate)
                .div_ceil(frame_length as u32)
                .max(8000)
                * u32::from(channels);
            for refine in [false, true] {
                for dead_zone in [false, true] {
                    let mut settings = EncoderSettings::new(config, bitrate);
                    settings.refine_quantizer = refine;
                    settings.dead_zone = dead_zone;
                    let mut encoder = Encoder::with_settings(settings).unwrap();
                    let mut decoder = Decoder::new(config).unwrap();
                    let samples = config.samples_per_frame();
                    for frame in 0..8 {
                        for (i, sample) in input[..samples].iter_mut().enumerate() {
                            random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                            *sample = match frame {
                                0 | 7 => 0,
                                1 => 1,
                                2 => -1,
                                3 => {
                                    if i % 2 == 0 {
                                        1
                                    } else {
                                        -1
                                    }
                                }
                                4 => ((random >> 24) as i16 - 128) / 16,
                                5 => {
                                    if i % 2 == 0 {
                                        i16::MIN
                                    } else {
                                        i16::MAX
                                    }
                                }
                                _ => ((i % 31) as i16 - 15) * 8,
                            };
                        }
                        let bytes = encoder
                            .encode(&input[..samples], &mut packet, &mut work)
                            .unwrap_or_else(|error| {
                                panic!(
                                    "{config:?} bitrate={bitrate} refine={refine} \
                                     dead_zone={dead_zone} frame={frame}: {error:?}"
                                )
                            });
                        assert!(bytes > 0 && bytes <= encoder.last_frame_info().budget_bytes);
                        assert_eq!(
                            decoder
                                .decode(&packet[..bytes], &mut actual, &mut decode_work)
                                .unwrap(),
                            samples
                        );
                    }
                }
            }
        }
    }
}
