//! Fixed-size analysis layout checks over every supported configuration.
use catplay_aac::{
    config::{Config, Profile},
    psy::{AnalysisResult, Analyzer},
};

fn next(seed: &mut u32) -> i32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    *seed as i32
}
fn input(n: usize, case: usize, seed: &mut u32) -> Vec<i16> {
    (0..n)
        .map(|i| match case % 16 {
            0 | 1 => 0,
            2 => {
                if i == n / 2 {
                    32767
                } else {
                    0
                }
            }
            3 => {
                if i == n - 1 {
                    -32768
                } else {
                    0
                }
            }
            4 => {
                if i & 1 != 0 {
                    -32768
                } else {
                    32767
                }
            }
            5 => 32767,
            6 => -32768,
            7 => {
                if i > n * 7 / 8 {
                    next(seed) as i16
                } else {
                    0
                }
            }
            _ => next(seed) as i16 >> ((case % 6) as u32),
        })
        .collect()
}
#[test]
fn all_lc_eld_configurations_preserve_bounded_band_layouts() {
    let mut seed = 0xff41298a;
    for rate in [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000] {
        for (n, profile) in [(960, Profile::Lc), (1024, Profile::Lc), (480, Profile::Eld), (512, Profile::Eld)] {
            let config = Config {
                sample_rate: rate,
                frame_length: n,
                channels: 1,
                profile,
            };
            let mut a = Analyzer::new(config, 48000, rate / 2).unwrap();
            let mut out = AnalysisResult::default();
            for case in 0..20 {
                let pcm = input(n, case, &mut seed);
                a.analyze(&pcm, &mut out).unwrap();
                out.layout().validate(n).unwrap();
                assert!(out.ics.max_sfb as usize <= out.bands_per_group);
            }
        }
    }
}
