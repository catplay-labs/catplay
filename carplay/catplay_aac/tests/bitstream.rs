//! Bounded bit I/O and Huffman roundtrips, independent of any C/Python tools.
use catplay_aac::{
    bitreader::BitReader,
    bitwriter::{BitCounter, BitError, BitSink, BitWriter},
    huffman::*,
};

fn next(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

#[test]
fn all_bit_widths_and_offsets_roundtrip_and_match_the_bit_counter() {
    let mut random = 0x65a1_2c97;
    for case in 0..64 {
        let mut values = [0; 257];
        let mut widths = [0; 257];
        let mut bytes = [0xa5; 2048];
        let mut writer = BitWriter::new(&mut bytes);
        let mut counter = BitCounter::new();
        for i in 0..values.len() {
            values[i] = next(&mut random);
            widths[i] = ((i + case) % 33) as u8;
            writer.write(values[i], widths[i]).unwrap();
            counter.write(values[i], widths[i]).unwrap();
        }
        assert_eq!(counter.position(), writer.position());
        let mut reader = BitReader::with_bits(writer.as_bytes(), writer.position()).unwrap();
        for i in 0..values.len() {
            let mask = if widths[i] == 32 { u32::MAX } else { (1 << widths[i]) - 1 };
            assert_eq!(reader.read(widths[i]).unwrap(), values[i] & mask);
        }
        assert_eq!(reader.remaining_bits(), 0);
        let position = reader.position();
        assert_eq!(reader.read(1), Err(BitError::InputTooShort));
        assert_eq!(reader.position(), position);
    }
}

fn check_spectrum(values: &[i16], book: u8, prefix: u8) {
    let mut bytes = [0xa5; 8192];
    let mut writer = BitWriter::new(&mut bytes);
    writer.write(0xa6b8_579d, prefix).unwrap();
    write_spectrum(&mut writer, values, book).unwrap();
    assert_eq!(spectrum_bits(values, book).unwrap() + usize::from(prefix), writer.position());
    let mut reader = BitReader::with_bits(writer.as_bytes(), writer.position()).unwrap();
    reader.skip(usize::from(prefix)).unwrap();
    let mut decoded = vec![0; values.len()];
    read_spectrum(&mut reader, &mut decoded, book).unwrap();
    assert_eq!(values, decoded);
    assert_eq!(reader.remaining_bits(), 0);
}

#[test]
fn all_huffman_books_and_escape_boundaries_roundtrip() {
    check_spectrum(&[0; 16], 0, 0);
    let mut random = 0x45bb_f61a;
    for case in 0..512 {
        let book = (case % 11 + 1) as u8;
        let maximum = [0, 1, 1, 2, 2, 4, 4, 7, 7, 12, 12, 8191][usize::from(book)];
        let values: Vec<i16> = (0..4 * (1 + case % 64))
            .map(|_| (next(&mut random) % (2 * maximum + 1)) as i16 - maximum as i16)
            .collect();
        check_spectrum(&values, book, (case % 32) as u8);
        assert_eq!(
            spectrum_bit_counts(&values).unwrap()[usize::from(book)],
            Some(spectrum_bits(&values, book).unwrap())
        );
    }
    for value in [
        0, 1, 15, 16, 17, 31, 32, 63, 64, 127, 128, 255, 256, 511, 512, 1023, 1024, 2047, 2048, 4095, 4096, 8191,
    ] {
        for sign in [-1, 1] {
            check_spectrum(&[value * sign, -value * sign], 11, (value % 32) as u8);
        }
    }
}

#[test]
fn every_scalefactor_delta_roundtrips_at_all_offsets() {
    for delta in -60..=60 {
        for prefix in 0..32 {
            let mut bytes = [0xa5; 64];
            let mut writer = BitWriter::new(&mut bytes);
            writer.write(0xc341_98ab, prefix).unwrap();
            write_scalefactor_delta(&mut writer, delta).unwrap();
            assert_eq!(
                usize::from(scalefactor_delta_bits(delta).unwrap()) + usize::from(prefix),
                writer.position()
            );
            let mut reader = BitReader::with_bits(writer.as_bytes(), writer.position()).unwrap();
            reader.skip(usize::from(prefix)).unwrap();
            assert_eq!(read_scalefactor_delta(&mut reader).unwrap(), delta);
            assert_eq!(reader.remaining_bits(), 0);
        }
    }
}

#[test]
fn invalid_widths_lengths_and_huffman_inputs_return_errors() {
    let mut reader = BitReader::new(&[0; 2]);
    assert_eq!(reader.read(33), Err(BitError::InvalidWidth));
    assert_eq!(reader.skip(17), Err(BitError::InputTooShort));
    assert_eq!(reader.position(), 0);
    assert!(BitReader::with_bits(&[0], 9).is_err());
    assert!(spectrum_bits(&[0, 0], 12).is_err());
    assert!(spectrum_bits(&[0, 0, 0], 1).is_err());
    assert!(spectrum_bits(&[8192, 0], 11).is_err());
    assert!(scalefactor_delta_bits(-61).is_err());
    assert!(scalefactor_delta_bits(61).is_err());
}
