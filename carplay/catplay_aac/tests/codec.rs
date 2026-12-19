//! Public API regressions promoted from the native differential suite.
use catplay_aac::{
    config::{Config, Profile},
    decoder::{Decoder, DecoderScratch},
    encoder::{EncodeError, EncodeScratch, Encoder},
};

fn input(config: Config, frame: usize, seed: &mut u32) -> Vec<i16> {
    let channels = config.channels as usize;
    let n = config.frame_length;
    (0..n * channels)
        .map(|i| {
            let t = (frame * n + i / channels) as f64 / config.sample_rate as f64;
            let ch = i % channels;
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            match frame % 24 {
                0..=2 => 0,
                3 | 11 | 19 => {
                    if i / channels == 17 {
                        if ch == 0 { 28000 } else { -26000 }
                    } else {
                        0
                    }
                }
                12..=14 => (*seed as i32 >> 17) as i16,
                _ => {
                    let amp = if frame.is_multiple_of(7) { 15000.0 } else { 7500.0 };
                    (amp * (core::f64::consts::TAU * (317.0 + 113.0 * ch as f64) * t).sin()
                        + amp * 0.25 * (core::f64::consts::TAU * 1711.0 * t).sin()) as i16
                }
            }
        })
        .collect()
}

#[test]
fn pns_output_is_independent_of_previous_scratch_users() {
    // Stereo ELD with one band, a shared MS mask and PNS on the right
    // channel only. No left-channel noise is generated to seed that band.
    let packet = [0x06, 0x64, 0x00, 0x99, 0x34, 0x32, 0x00];
    let config = Config::eld(48_000, 2);
    let mut reused = DecoderScratch::new();
    let mut clean = DecoderScratch::new();
    let mut actual = [0; 960];
    let mut expected = [0; 960];
    let mut previous = Decoder::new(config).unwrap();
    previous.decode(&packet, &mut actual, &mut reused).unwrap();
    assert_eq!(previous.last_frame_info().noise_bands, 1);

    let mut decoder = Decoder::new(config).unwrap();
    let mut reference = Decoder::new(config).unwrap();
    for _ in 0..3 {
        decoder.decode(&packet, &mut actual, &mut reused).unwrap();
        reference
            .decode(&packet, &mut expected, &mut clean)
            .unwrap();
        assert!(actual == expected, "scratch history affected the decoded PCM");
    }
    assert!(expected.iter().any(|&v| v != 0));
}

#[test]
fn input_errors_do_not_advance_the_stream() {
    let config = Config::eld(24000, 1);
    let mut a = Encoder::new(config, 48000).unwrap();
    let mut b = Encoder::new(config, 48000).unwrap();
    let mut scratch = EncodeScratch::new();
    let mut seed = 4;
    let pcm = input(config, 8, &mut seed);
    let mut packet = vec![0; a.maximum_packet_bytes()];
    assert_eq!(a.encode(&pcm[..479], &mut packet, &mut scratch), Err(EncodeError::InvalidInput));
    assert_eq!(a.encode(&pcm, &mut packet[..1], &mut scratch), Err(EncodeError::OutputTooSmall));
    let an = a.encode(&pcm, &mut packet, &mut scratch).unwrap();
    let mut other = vec![0; b.maximum_packet_bytes()];
    let bn = b.encode(&pcm, &mut other, &mut scratch).unwrap();
    assert_eq!((&packet[..an], an), (&other[..bn], bn));
}

#[test]
fn streaming_gain_delay_and_tonal_error_are_measured() {
    for (profile, n) in [(Profile::Lc, 1024), (Profile::Lc, 960), (Profile::Eld, 512), (Profile::Eld, 480)] {
        let config = Config {
            profile,
            sample_rate: 24000,
            channels: 1,
            frame_length: n,
        };
        let mut encoder = Encoder::new(config, 48000).unwrap();
        let mut decoder = Decoder::new(config).unwrap();
        let mut enc_work = EncodeScratch::new();
        let mut dec_work = DecoderScratch::new();
        let source: Vec<i16> = (0..n * 28)
            .map(|i| {
                let t = i as f64 / 24000.0;
                (8000.0 * (core::f64::consts::TAU * (317.0 * t + 130.0 * t * t)).sin()
                    + 2400.0 * (core::f64::consts::TAU * (1139.0 * t + 73.0 * t * t)).sin()) as i16
            })
            .collect();
        let mut decoded = vec![0i16; source.len()];
        let mut packet = vec![0; encoder.maximum_packet_bytes()];
        let mut bytes = 0;
        let mut max_iterations = 0;
        for (input, output) in source.chunks_exact(n).zip(decoded.chunks_exact_mut(n)) {
            let size = encoder.encode(input, &mut packet, &mut enc_work).unwrap();
            bytes += size;
            max_iterations = max_iterations.max(encoder.last_frame_info().quantizer_iterations);
            decoder
                .decode(&packet[..size], output, &mut dec_work)
                .unwrap();
        }
        let (mut best_delay, mut best_error) = (0, f64::INFINITY);
        for delay in 0..4 * n {
            let mut error = 0.0;
            for i in (5 * n..9 * n).step_by(8) {
                let d = decoded[i] as f64 - source[i - delay] as f64;
                error += d * d;
            }
            if error < best_error {
                best_error = error;
                best_delay = delay;
            }
        }
        let (mut energy, mut error, mut dot) = (0.0, 0.0, 0.0);
        for i in 5 * n..source.len() {
            let x = source[i - best_delay] as f64;
            let y = decoded[i] as f64;
            energy += x * x;
            dot += x * y;
            error += (x - y) * (x - y);
        }
        let snr = 10.0 * (energy / error).log10();
        let gain = dot / energy;
        let actual_bitrate = bytes as f64 * 8.0 * 24000.0 / source.len() as f64;
        println!(
            "QUALITY profile={profile:?} frame={n} rate=24000 bitrate={actual_bitrate:.1} delay_samples={best_delay} gain={gain:.6} chirp_snr_db={snr:.2} max_quantizer_iterations={max_iterations}"
        );
        assert!((0.85..1.15).contains(&gain), "unexpected signal gain {gain}, {config:?}");
        assert!(snr > 12.0, "excessive error in simple tonal check {snr}dB, {config:?}");
    }
}

#[test]
fn eld_couples_correlated_stereo_and_leaves_independent_channels_separate() {
    for rate in [44100, 48000] {
        let config = Config::eld(rate, 2);
        let mut enc = Encoder::new(config, 128000).unwrap();
        let mut dec = Decoder::new(config).unwrap();
        let mut work = EncodeScratch::new();
        let mut scratch = DecoderScratch::new();
        let mut packet = vec![0; enc.maximum_packet_bytes()];
        let mut output = [0; 960];
        let mut state = 17u32;
        for frame in 0..30 {
            let input: [i16; 960] = core::array::from_fn(|i| {
                let t = (frame * 480 + i / 2) as f64 / rate as f64;
                let x = (9000.0 * (core::f64::consts::TAU * 317.0 * t).sin()) as i16;
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                match frame {
                    0..10 => x,
                    10..20 => {
                        if i % 2 == 0 {
                            x
                        } else {
                            -x
                        }
                    }
                    _ => (state >> 16) as i16,
                }
            });
            let bytes = enc.encode(&input, &mut packet, &mut work).unwrap();
            assert!(bytes <= enc.last_frame_info().budget_bytes);
            assert_eq!(
                dec.decode(&packet[..bytes], &mut output, &mut scratch)
                    .unwrap(),
                960
            );
            if frame % 10 >= 5 {
                assert_eq!(dec.last_frame_info().mid_side_bands > 0, frame < 20);
                if frame < 20 {
                    let sign = if frame < 10 { 1 } else { -1 };
                    assert!(
                        output
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .all(|p| (i32::from(p[0]) - sign * i32::from(p[1])).abs() < 8)
                    );
                }
            }
        }
    }
}
