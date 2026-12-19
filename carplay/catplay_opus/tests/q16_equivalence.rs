use catplay_opus::fixed::mul16_32_q16;
#[test]
fn q16_matches_signed_split_on_edges_and_random_words() {
    let words = [
        i32::MIN,
        i32::MIN + 1,
        -65537,
        -65536,
        -65535,
        -32769,
        -1,
        0,
        1,
        32767,
        32768,
        65535,
        65536,
        i32::MAX - 1,
        i32::MAX,
    ];
    for coefficient in i16::MIN..=i16::MAX {
        for &sample in &words {
            let expected =
                (i32::from(coefficient) * (sample >> 16)).wrapping_add((i32::from(coefficient) * i32::from(sample as u16)) >> 16);
            assert_eq!(mul16_32_q16(coefficient, sample), expected);
        }
    }
    let mut seed = 0x94d049bbu32;
    for _ in 0..1_000_000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let coefficient = seed as i16;
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let sample = seed as i32;
        let expected = (i32::from(coefficient) * (sample >> 16)).wrapping_add((i32::from(coefficient) * i32::from(sample as u16)) >> 16);
        assert_eq!(mul16_32_q16(coefficient, sample), expected);
    }
}
