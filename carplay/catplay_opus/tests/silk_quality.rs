//! Objective regression checks for the restricted speech encoder; these are
//! waveform checks, not a substitute for speech listening/MOS evaluation.
use catplay_opus::{
    range::RangeDecoder,
    silk::{
        Decoder, Encoder, EncoderConfig,
        resampler::{Resampler16k, Resampler24k},
    },
};
#[test]
fn harmonic_voice_roundtrip_has_useful_signal_quality() {
    for complexity in [0, 1] {
        let mut encoder = Encoder::new(EncoderConfig {
            complexity,
            ..Default::default()
        })
        .unwrap();
        let mut decoder = Decoder::new();
        let mut down = Resampler16k::new(24000).unwrap();
        let mut up = Resampler24k::new(16000).unwrap();
        let mut previous = 0;
        let mut signal_energy = 0_f64;
        let mut error_energy = 0_f64;
        let mut input = [0_i16; 480];
        let mut internal = [0_i16; 320];
        let mut delayed = [0_i16; 320];
        let mut expected = [0_i16; 480];
        let mut actual = [0_i16; 480];
        let mut packet = [0_u8; 60];
        for frame in 0..80 {
            for (i, x) in input.iter_mut().enumerate() {
                let t = (frame * 480 + i) as f64 / 24000.0;
                let phase = 2.0 * std::f64::consts::PI * (170.0 * t + 8.0 * t * t);
                *x = (10000.0 * phase.sin() + 3600.0 * (3.0 * phase).sin() + 1200.0 * (5.0 * phase).sin()) as i16;
            }
            down.process(&input, &mut internal).unwrap();
            delayed[0] = previous;
            delayed[1..].copy_from_slice(&internal[..319]);
            previous = internal[319];
            up.process(&delayed, &mut expected).unwrap();
            let n = encoder.encode(&input, &mut packet).unwrap();
            let mut range = RangeDecoder::new(&packet[1..n]).unwrap();
            decoder
                .decode_payload(&mut range, 16000, 20, &mut actual)
                .unwrap();
            if frame > 4 {
                for (&a, &b) in expected.iter().zip(&actual) {
                    signal_energy += f64::from(a) * f64::from(a);
                    let error = f64::from(a) - f64::from(b);
                    error_energy += error * error;
                }
            }
        }
        let snr = 10.0 * (signal_energy / error_energy).log10();
        eprintln!("restricted encoder complexity={complexity}, 24kbps harmonic signal SNR={snr:.2}dB");
        assert!(snr > 10.0, "harmonic voice signal regressed: {snr:.2}dB");
    }
}
