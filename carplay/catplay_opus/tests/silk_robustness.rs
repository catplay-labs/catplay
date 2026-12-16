use catplay_opus::{
    range::RangeDecoder,
    silk::{Decoder, Encoder, EncoderConfig},
};
fn random(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    *seed
}
#[test]
fn malformed_payloads_and_loss_do_not_panic() {
    let mut seed = 0x9ca341;
    for rate in [8000, 12000, 16000] {
        for duration in [10, 20, 40, 60] {
            let mut decoder = Decoder::new();
            let mut pcm = [0_i16; 1440];
            let mut bytes = [0_u8; 1275];
            for round in 0..300 {
                let size = 1 + (random(&mut seed) as usize % 1275);
                for b in &mut bytes[..size] {
                    *b = (random(&mut seed) >> 24) as u8;
                }
                let mut range = RangeDecoder::new(&bytes[..size]).unwrap();
                let _ = if round % 3 == 0 {
                    decoder.decode_fec_payload(&mut range, rate, duration, &mut pcm)
                } else {
                    decoder.decode_payload(&mut range, rate, duration, &mut pcm)
                };
                if round % 7 == 0 {
                    decoder.conceal(rate, duration, &mut pcm).unwrap();
                }
                if round % 13 == 0 {
                    decoder.reset();
                }
            }
        }
    }
}
#[test]
fn extreme_pcm_packets_stay_bounded() {
    for complexity in [0, 1] {
        let mut encoder = Encoder::new(EncoderConfig {
            complexity,
            ..Default::default()
        })
        .unwrap();
        let mut decoder = Decoder::new();
        let mut input = [0_i16; 480];
        let mut packet = [0_u8; 60];
        let mut pcm = [0_i16; 480];
        for pattern in 0..12 {
            for (i, sample) in input.iter_mut().enumerate() {
                *sample = match pattern % 6 {
                    0 => i16::MIN,
                    1 => i16::MAX,
                    2 => {
                        if i % 2 == 0 {
                            i16::MIN
                        } else {
                            i16::MAX
                        }
                    }
                    3 => {
                        if i == 0 {
                            i16::MAX
                        } else {
                            0
                        }
                    }
                    4 => 0,
                    _ => {
                        if i < 240 {
                            i16::MIN
                        } else {
                            i16::MAX
                        }
                    }
                };
            }
            let size = encoder.encode(&input, &mut packet).unwrap();
            assert!(size <= 60);
            let mut range = RangeDecoder::new(&packet[1..size]).unwrap();
            decoder
                .decode_payload(&mut range, 16000, 20, &mut pcm)
                .unwrap();
        }
    }
}
