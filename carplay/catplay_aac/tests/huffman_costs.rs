use catplay_aac::huffman::{spectrum_bit_counts, spectrum_bits};
#[test]
fn compatible_costs_match_actual_serialized_bits() {
    let mut random = 0x9e3779b9u32;
    for maximum in [0i16, 1, 2, 4, 7, 12, 15, 16, 31, 255, 8191] {
        for length in [0, 4, 8, 64, 128, 1024] {
            for _ in 0..16 {
                let mut values = vec![0i16; length];
                for value in &mut values {
                    random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                    *value = ((random % (maximum as u32 * 2 + 1)) as i32 - maximum as i32) as i16;
                }
                let costs = spectrum_bit_counts(&values).unwrap();
                for (book, cost) in costs.iter().enumerate() {
                    match spectrum_bits(&values, book as u8) {
                        Ok(bits) => assert_eq!(*cost, Some(bits)),
                        Err(_) => assert_eq!(*cost, None),
                    }
                }
            }
        }
    }
    assert!(spectrum_bit_counts(&[0; 2]).is_err());
    assert!(spectrum_bit_counts(&[i16::MIN; 4]).is_err());
    assert!(spectrum_bit_counts(&[8192; 4]).is_err());
}
