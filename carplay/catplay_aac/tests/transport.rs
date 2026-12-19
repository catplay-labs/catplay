//! Configuration and transport boundary regressions, requiring only Rust.
use catplay_aac::{
    bitreader::BitReader,
    bitwriter::BitWriter,
    config::{Config, Profile},
    transport::*,
};

const RATES: [u32; 12] = [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000];

#[test]
fn lc_and_eld_configurations_roundtrip_at_unaligned_offsets() {
    for sample_rate in RATES {
        for channels in 1..=2 {
            for (profile, frame_length) in [(Profile::Lc, 960), (Profile::Lc, 1024), (Profile::Eld, 480), (Profile::Eld, 512)] {
                let config = Config {
                    profile,
                    sample_rate,
                    channels,
                    frame_length,
                };
                for prefix in 0..32 {
                    let mut bytes = [0xa5; 64];
                    let mut writer = BitWriter::new(&mut bytes);
                    writer.write(0x71a4_b6e9, prefix).unwrap();
                    assert_eq!(write_asc(&mut writer, config).unwrap(), asc_bits(config).unwrap());
                    let mut reader = BitReader::with_bits(writer.as_bytes(), writer.position()).unwrap();
                    reader.skip(prefix as usize).unwrap();
                    assert_eq!(read_asc(&mut reader).unwrap(), config);
                    assert_eq!(reader.remaining_bits(), 0);
                }
            }
        }
    }
}

#[test]
fn adts_preserves_payload_and_reports_exact_consumption() {
    for sample_rate in RATES {
        for channels in 1..=2 {
            for length in [0, 1, 7, 127, 255, 256, 511, 1024, 1536, 4096, 8000] {
                let config = Config::lc(sample_rate, channels);
                let payload: Vec<u8> = (0..length).map(|i| (i * 17 + 13) as u8).collect();
                let mut bytes = [0xa5; 8192];
                let count = encode_adts(config, &payload, &mut bytes).unwrap();
                let frame = parse_adts(&bytes[..count]).unwrap();
                assert_eq!(frame.config, config);
                assert_eq!(frame.payload, payload);
                assert_eq!(frame.frame_bytes, count);
                if count > 7 {
                    assert!(parse_adts(&bytes[..count - 1]).is_err());
                }
            }
        }
    }
}

#[test]
fn latm_and_loas_roundtrip_new_and_reused_configuration() {
    for sample_rate in [16000, 24000, 44100, 48000] {
        for channels in 1..=2 {
            for (profile, frame_length) in [(Profile::Lc, 960), (Profile::Lc, 1024), (Profile::Eld, 480), (Profile::Eld, 512)] {
                let config = Config {
                    profile,
                    sample_rate,
                    channels,
                    frame_length,
                };
                for include in [false, true] {
                    for loas in [false, true] {
                        for length in [0, 1, 127, 254, 255, 256, 509, 510, 511, 1024, 1536, 4096, 8000] {
                            let payload: Vec<u8> = (0..length).map(|i| (i * 37 + 19) as u8).collect();
                            let mut bytes = [0xa5; 8192];
                            let count = encode_latm(config, &payload, include, loas, &mut bytes).unwrap();
                            assert_eq!(latm_packet_len(config, length, include, loas).unwrap(), count);
                            let frame = parse_latm(&bytes[..count], if include { None } else { Some(config) }, loas).unwrap();
                            assert_eq!(frame.config, config);
                            assert_eq!(frame.payload_bytes, length);
                            let mut decoded = vec![0; length];
                            assert_eq!(frame.copy_payload(&mut decoded).unwrap(), length);
                            assert_eq!(decoded, payload);
                            if !include {
                                assert!(parse_latm(&bytes[..count], None, loas).is_err());
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn unsupported_configurations_and_transports_are_rejected() {
    assert!(Config::lc(12345, 1).validate().is_err());
    assert!(Config::lc(24000, 0).validate().is_err());
    assert!(Config::lc(24000, 3).validate().is_err());
    let mut config = Config::lc(24000, 1);
    config.frame_length = 480;
    assert!(config.validate().is_err());
    assert!(encode_adts(Config::eld(24000, 1), &[0], &mut [0; 32]).is_err());
    assert!(parse_adts(&[0; 7]).is_err());
    assert!(parse_latm(&[], None, true).is_err());
}
