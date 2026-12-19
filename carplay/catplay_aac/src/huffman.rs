//! AAC spectral Huffman books 0..11 and scale-factor differences.
//! Encoding, bit counting and decoding share the original integer code tables.

use crate::{
    bitreader::BitReader,
    bitwriter::{BitCounter, BitError, BitSink},
    encoder_tables::*,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HuffmanError {
    InvalidBook,
    InvalidTupleLength,
    CoefficientOutOfRange,
    ScaleFactorOutOfRange,
    InvalidCode,
    Bits(BitError),
}
impl From<BitError> for HuffmanError {
    fn from(value: BitError) -> Self {
        Self::Bits(value)
    }
}

const MAXIMUM: [u16; 12] = [0, 1, 1, 2, 2, 4, 4, 7, 7, 12, 12, 8191];

const fn pack_lengths<const N: usize>(first: &[u8; N], second: &[u8; N]) -> [u32; N] {
    let mut packed = [0; N];
    let mut i = 0;
    while i < N {
        assert!(first[i] <= 31 && second[i] <= 31);
        packed[i] = ((first[i] as u32) << 16) | second[i] as u32;
        i += 1;
    }
    packed
}
const BOOK_1_2_LENGTHS: [u32; 81] = pack_lengths(&BOOK_1_LENGTHS, &BOOK_2_LENGTHS);
const BOOK_3_4_LENGTHS: [u32; 81] = pack_lengths(&BOOK_3_LENGTHS, &BOOK_4_LENGTHS);
const BOOK_5_6_LENGTHS: [u32; 81] = pack_lengths(&BOOK_5_LENGTHS, &BOOK_6_LENGTHS);
const BOOK_7_8_LENGTHS: [u32; 64] = pack_lengths(&BOOK_7_LENGTHS, &BOOK_8_LENGTHS);
const BOOK_9_10_LENGTHS: [u32; 169] = pack_lengths(&BOOK_9_LENGTHS, &BOOK_10_LENGTHS);

type CodebookTables = (&'static [u16], &'static [u8], &'static [[i16; 2]]);

fn tables(book: u8) -> Result<CodebookTables, HuffmanError> {
    Ok(match book {
        1 => (&BOOK_1_CODES, &BOOK_1_LENGTHS, &BOOK_1_TREE),
        2 => (&BOOK_2_CODES, &BOOK_2_LENGTHS, &BOOK_2_TREE),
        3 => (&BOOK_3_CODES, &BOOK_3_LENGTHS, &BOOK_3_TREE),
        4 => (&BOOK_4_CODES, &BOOK_4_LENGTHS, &BOOK_4_TREE),
        5 => (&BOOK_5_CODES, &BOOK_5_LENGTHS, &BOOK_5_TREE),
        6 => (&BOOK_6_CODES, &BOOK_6_LENGTHS, &BOOK_6_TREE),
        7 => (&BOOK_7_CODES, &BOOK_7_LENGTHS, &BOOK_7_TREE),
        8 => (&BOOK_8_CODES, &BOOK_8_LENGTHS, &BOOK_8_TREE),
        9 => (&BOOK_9_CODES, &BOOK_9_LENGTHS, &BOOK_9_TREE),
        10 => (&BOOK_10_CODES, &BOOK_10_LENGTHS, &BOOK_10_TREE),
        11 => (&BOOK_11_CODES, &BOOK_11_LENGTHS, &BOOK_11_TREE),
        _ => return Err(HuffmanError::InvalidBook),
    })
}

fn check_length(book: u8, length: usize) -> Result<(), HuffmanError> {
    if book > 11 {
        return Err(HuffmanError::InvalidBook);
    }
    let alignment = if book <= 6 { 4 } else { 2 };
    if !length.is_multiple_of(alignment) {
        return Err(HuffmanError::InvalidTupleLength);
    }
    Ok(())
}

/// Write spectral lines. All coefficient and tuple bounds are validated before
/// any bits are written; output exhaustion can still leave a partial codeword.
pub fn write_spectrum(sink: &mut impl BitSink, values: &[i16], book: u8) -> Result<(), HuffmanError> {
    check_length(book, values.len())?;
    if values
        .iter()
        .any(|&v| v.unsigned_abs() > MAXIMUM[usize::from(book)])
    {
        return Err(HuffmanError::CoefficientOutOfRange);
    }
    if book == 0 {
        return Ok(());
    }
    if book == 11 {
        // Both components are unsigned escape symbols. The two sign
        // bits, when present, precede both escape suffixes.
        for pair in values.as_chunks::<2>().0 {
            let [x, y] = [pair[0], pair[1]];
            let a = usize::from(x.unsigned_abs());
            let b = usize::from(y.unsigned_abs());
            let index = a.min(16) * 17 + b.min(16);
            let signs = (u32::from(x < 0) << u32::from(y != 0)) | u32::from(y < 0);
            let count = u8::from(x != 0) + u8::from(y != 0);
            sink.write((u32::from(BOOK_11_CODES[index]) << count) | signs, ESCAPE_LENGTHS[index])?;
            for value in [a as u32, b as u32] {
                if value >= 16 {
                    let width = 31 - crate::fixed::clz(value);
                    let escape = (((1 << (width - 3)) - 2) << width) | (value - (1 << width));
                    sink.write(escape, (2 * width - 3) as u8)?;
                }
            }
        }
        return Ok(());
    }
    let (codes, lengths, _) = tables(book)?;
    let tuple = if book <= 4 { 4 } else { 2 };
    let signed = matches!(book, 1 | 2 | 5 | 6);
    let radix = match book {
        1..=4 => 3,
        5 | 6 => 9,
        7 | 8 => 8,
        9 | 10 => 13,
        _ => 17,
    };
    let bias = if book <= 2 { 1 } else { 4 };
    for group in values.chunks_exact(tuple) {
        let mut index = 0;
        for &value in group {
            let digit = if signed {
                (i32::from(value) + bias) as usize
            } else {
                usize::from(value.unsigned_abs().min(16))
            };
            index = index * radix + digit;
        }
        sink.write(u32::from(codes[index]), lengths[index])?;
        if !signed {
            let mut signs = 0;
            let mut count = 0;
            for &value in group {
                if value != 0 {
                    signs = (signs << 1) | u32::from(value < 0);
                    count += 1;
                }
            }
            sink.write(signs, count)?;
        }
    }
    Ok(())
}

pub fn spectrum_bits(values: &[i16], book: u8) -> Result<usize, HuffmanError> {
    let mut counter = BitCounter::new();
    write_spectrum(&mut counter, values, book)?;
    Ok(counter.position())
}

/// Count zero symbols after the caller has checked tuple alignment and the
/// same conservative length bound as the general fused counter.
fn zero_spectrum_bit_counts(lines: usize) -> [Option<usize>; 12] {
    // The writer encodes signed zero as digit+bias at every tuple position:
    // books1/2: radix3,bias1,quad; books5/6: radix9,bias4,pair.
    const SIGNED_QUAD_ZERO: usize = ((3 + 1) * 3 + 1) * 3 + 1;
    const SIGNED_PAIR_ZERO: usize = 4 * 9 + 4;
    let quads = lines / 4;
    let pairs = lines / 2;
    [
        Some(0),
        Some(quads * usize::from(BOOK_1_LENGTHS[SIGNED_QUAD_ZERO])),
        Some(quads * usize::from(BOOK_2_LENGTHS[SIGNED_QUAD_ZERO])),
        Some(quads * usize::from(BOOK_3_LENGTHS[0])),
        Some(quads * usize::from(BOOK_4_LENGTHS[0])),
        Some(pairs * usize::from(BOOK_5_LENGTHS[SIGNED_PAIR_ZERO])),
        Some(pairs * usize::from(BOOK_6_LENGTHS[SIGNED_PAIR_ZERO])),
        Some(pairs * usize::from(BOOK_7_LENGTHS[0])),
        Some(pairs * usize::from(BOOK_8_LENGTHS[0])),
        Some(pairs * usize::from(BOOK_9_LENGTHS[0])),
        Some(pairs * usize::from(BOOK_10_LENGTHS[0])),
        Some(pairs * usize::from(BOOK_11_LENGTHS[0])),
    ]
}

// For magnitudes above 12 only the escape book is legal. Include sign
// bits in the lookup and charge the escape suffix once per large value.
const ESCAPE_LENGTHS: [u8; 289] = {
    let mut lengths = BOOK_11_LENGTHS;
    let mut i = 0;
    while i < lengths.len() {
        lengths[i] += (i >= 17) as u8 + (i % 17 != 0) as u8;
        i += 1;
    }
    lengths
};

pub(crate) fn escape_bits(values: &[i16]) -> usize {
    let mut bits = 0usize;
    for pair in values.as_chunks::<2>().0 {
        let a = usize::from(pair[0].unsigned_abs());
        let b = usize::from(pair[1].unsigned_abs());
        bits += usize::from(ESCAPE_LENGTHS[a.min(16) * 17 + b.min(16)]);
        if a >= 16 {
            bits += 2 * (31 - crate::fixed::clz(a as u32)) as usize - 3;
        }
        if b >= 16 {
            bits += 2 * (31 - crate::fixed::clz(b as u32)) as usize - 3;
        }
    }
    bits
}

/// Costs of all compatible books; incompatible magnitude ranges are `None`.
pub fn spectrum_bit_counts(values: &[i16]) -> Result<[Option<usize>; 12], HuffmanError> {
    if !values.len().is_multiple_of(4) {
        return Err(HuffmanError::InvalidTupleLength);
    }
    let max = values.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    counts_with_maximum(values, max)
}

pub(crate) fn counts_with_maximum(values: &[i16], max: u16) -> Result<[Option<usize>; 12], HuffmanError> {
    debug_assert_eq!(max, values.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0));
    if max > 8191 {
        return Err(HuffmanError::CoefficientOutOfRange);
    }
    // Each line contributes fewer than 32 bits. Preserve BitCounter's checked
    // overflow error for extremely large caller slices instead of panicking.
    if values.len() > usize::MAX / 32 {
        let mut counts = [None; 12];
        for (book, &maximum) in MAXIMUM.iter().enumerate() {
            if max <= maximum {
                counts[book] = Some(spectrum_bits(values, book as u8)?);
            }
        }
        return Ok(counts);
    }
    if max == 0 {
        return Ok(zero_spectrum_bit_counts(values.len()));
    }
    if max > 12 {
        let mut counts = [None; 12];
        counts[11] = Some(escape_bits(values));
        return Ok(counts);
    }
    if values.len() <= 4096 {
        spectrum_bit_counts_kernel::<true>(values, max)
    } else {
        spectrum_bit_counts_kernel::<false>(values, max)
    }
}

// Packed is used only up to4096lines. Every constituent table length is<=31,
// so at most2048pair symbols keep both16-bit sums below65536. Sign/escape
// bits are accumulated separately; general larger inputs use the old kernel.
#[inline(always)]
fn spectrum_bit_counts_kernel<const PACKED: bool>(values: &[i16], max: u16) -> Result<[Option<usize>; 12], HuffmanError> {
    let mut bits = [0usize; 12];
    let mut total_signs = 0usize;
    // One scan shares tuple indices and sign bits across compatible books.
    for group in values.as_chunks::<4>().0 {
        let a = usize::from(group[0].unsigned_abs());
        let b = usize::from(group[1].unsigned_abs());
        let c = usize::from(group[2].unsigned_abs());
        let d = usize::from(group[3].unsigned_abs());
        let signs = usize::from(a != 0) + usize::from(b != 0) + usize::from(c != 0) + usize::from(d != 0);
        if PACKED {
            total_signs += signs;
        }
        if max <= 1 {
            let index =
                (((i32::from(group[0]) + 1) * 3 + i32::from(group[1]) + 1) * 3 + i32::from(group[2]) + 1) * 3 + i32::from(group[3]) + 1;
            if PACKED {
                bits[1] += BOOK_1_2_LENGTHS[index as usize] as usize;
            } else {
                bits[1] += usize::from(BOOK_1_LENGTHS[index as usize]);
                bits[2] += usize::from(BOOK_2_LENGTHS[index as usize]);
            }
        }
        if max <= 2 {
            let index = ((a * 3 + b) * 3 + c) * 3 + d;
            if PACKED {
                bits[3] += BOOK_3_4_LENGTHS[index] as usize;
            } else {
                bits[3] += usize::from(BOOK_3_LENGTHS[index]) + signs;
                bits[4] += usize::from(BOOK_4_LENGTHS[index]) + signs;
            }
        }
        if max <= 4 {
            let first = ((i32::from(group[0]) + 4) * 9 + i32::from(group[1]) + 4) as usize;
            let second = ((i32::from(group[2]) + 4) * 9 + i32::from(group[3]) + 4) as usize;
            if PACKED {
                bits[5] += BOOK_5_6_LENGTHS[first] as usize + BOOK_5_6_LENGTHS[second] as usize;
            } else {
                bits[5] += usize::from(BOOK_5_LENGTHS[first]) + usize::from(BOOK_5_LENGTHS[second]);
                bits[6] += usize::from(BOOK_6_LENGTHS[first]) + usize::from(BOOK_6_LENGTHS[second]);
            }
        }
        if max <= 7 {
            let first = a * 8 + b;
            let second = c * 8 + d;
            if PACKED {
                bits[7] += BOOK_7_8_LENGTHS[first] as usize + BOOK_7_8_LENGTHS[second] as usize;
            } else {
                bits[7] += usize::from(BOOK_7_LENGTHS[first]) + usize::from(BOOK_7_LENGTHS[second]) + signs;
                bits[8] += usize::from(BOOK_8_LENGTHS[first]) + usize::from(BOOK_8_LENGTHS[second]) + signs;
            }
        }
        if max <= 12 {
            let first = a * 13 + b;
            let second = c * 13 + d;
            if PACKED {
                bits[9] += BOOK_9_10_LENGTHS[first] as usize + BOOK_9_10_LENGTHS[second] as usize;
            } else {
                bits[9] += usize::from(BOOK_9_LENGTHS[first]) + usize::from(BOOK_9_LENGTHS[second]) + signs;
                bits[10] += usize::from(BOOK_10_LENGTHS[first]) + usize::from(BOOK_10_LENGTHS[second]) + signs;
            }
        }
        bits[11] += usize::from(BOOK_11_LENGTHS[a.min(16) * 17 + b.min(16)])
            + usize::from(BOOK_11_LENGTHS[c.min(16) * 17 + d.min(16)])
            + if PACKED { 0 } else { signs };
        if max >= 16 {
            for magnitude in [a, b, c, d] {
                if magnitude >= 16 {
                    bits[11] += 2 * (31 - crate::fixed::clz(magnitude as u32)) as usize - 3;
                }
            }
        }
    }
    if PACKED {
        let mut counts = [None; 12];
        if max == 0 {
            counts[0] = Some(0);
        }
        for (first, maximum, unsigned) in [(1, 1, false), (3, 2, true), (5, 4, false), (7, 7, true), (9, 12, true)] {
            if max <= maximum {
                let sign_bits = if unsigned { total_signs } else { 0 };
                counts[first] = Some((bits[first] >> 16) + sign_bits);
                counts[first + 1] = Some((bits[first] & 0xffff) + sign_bits);
            }
        }
        counts[11] = Some(bits[11] + total_signs);
        return Ok(counts);
    }
    let mut counts = [None; 12];
    for (book, &maximum) in MAXIMUM.iter().enumerate() {
        if max <= maximum {
            counts[book] = Some(bits[book]);
        }
    }
    Ok(counts)
}

pub fn write_scalefactor_delta(sink: &mut impl BitSink, delta: i32) -> Result<(), HuffmanError> {
    if !(-60..=60).contains(&delta) {
        return Err(HuffmanError::ScaleFactorOutOfRange);
    }
    let index = (delta + 60) as usize;
    sink.write(BOOK_SCF_CODES[index], BOOK_SCF_LENGTHS[index])?;
    Ok(())
}
pub fn scalefactor_delta_bits(delta: i32) -> Result<u8, HuffmanError> {
    if !(-60..=60).contains(&delta) {
        return Err(HuffmanError::ScaleFactorOutOfRange);
    }
    Ok(BOOK_SCF_LENGTHS[(delta + 60) as usize])
}

// A negative entry contains a leaf in the high bits and the consumed
// length in the low nibble. A positive entry continues at that tree node.
const fn prefixes(tree: &[[i16; 2]]) -> [i16; 256] {
    let mut result = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut node = 0i16;
        let mut left = 8;
        while node >= 0 && left > 0 {
            left -= 1;
            node = tree[node as usize][(index >> left) & 1];
            assert!(node != 0);
        }
        result[index] = if node < 0 { (node << 4) | (8 - left) } else { node };
        index += 1;
    }
    result
}

static PREFIXES: [[i16; 256]; 12] = [
    prefixes(&BOOK_SCF_TREE),
    prefixes(&BOOK_1_TREE),
    prefixes(&BOOK_2_TREE),
    prefixes(&BOOK_3_TREE),
    prefixes(&BOOK_4_TREE),
    prefixes(&BOOK_5_TREE),
    prefixes(&BOOK_6_TREE),
    prefixes(&BOOK_7_TREE),
    prefixes(&BOOK_8_TREE),
    prefixes(&BOOK_9_TREE),
    prefixes(&BOOK_10_TREE),
    prefixes(&BOOK_11_TREE),
];

#[inline]
fn read_symbol(reader: &mut BitReader<'_>, tree: &[[i16; 2]], table: &[i16; 256]) -> Result<usize, HuffmanError> {
    let mut node = 0;
    if let Some(prefix) = reader.prefix8() {
        let entry = table[usize::from(prefix)];
        if entry < 0 {
            reader.skip((entry & 15) as usize)?;
            return Ok((-1 - (entry >> 4)) as usize);
        }
        reader.skip(8)?;
        node = entry as usize;
    }
    for _ in 0..32 {
        let children = tree.get(node).ok_or(HuffmanError::InvalidCode)?;
        let next = children[usize::from(reader.bit()?)];
        if next < 0 {
            return Ok((-1 - i32::from(next)) as usize);
        }
        if next == 0 {
            return Err(HuffmanError::InvalidCode);
        }
        node = next as usize;
    }
    Err(HuffmanError::InvalidCode)
}

/// Decode whole AAC spectral tuples into caller storage. Truncated payloads
/// return an error; prior tuples and reader position can already have changed.
pub fn read_spectrum(reader: &mut BitReader<'_>, values: &mut [i16], book: u8) -> Result<(), HuffmanError> {
    check_length(book, values.len())?;
    if book == 0 {
        values.fill(0);
        return Ok(());
    }
    let (_, _, tree) = tables(book)?;
    let tuple = if book <= 4 { 4 } else { 2 };
    let signed = matches!(book, 1 | 2 | 5 | 6);
    let table = &PREFIXES[usize::from(book)];
    for group in values.chunks_exact_mut(tuple) {
        let symbol = read_symbol(reader, tree, table)? as i16;
        // Constant radices avoid software division per spectral coefficient.
        match book {
            1..=4 => {
                let bias = i16::from(signed);
                group[0] = symbol / 27 - bias;
                group[1] = symbol / 9 % 3 - bias;
                group[2] = symbol / 3 % 3 - bias;
                group[3] = symbol % 3 - bias;
            }
            5 | 6 => group.copy_from_slice(&[symbol / 9 - 4, symbol % 9 - 4]),
            7 | 8 => group.copy_from_slice(&[symbol / 8, symbol % 8]),
            9 | 10 => group.copy_from_slice(&[symbol / 13, symbol % 13]),
            _ => group.copy_from_slice(&[symbol / 17, symbol % 17]),
        }
        if !signed {
            for value in group.iter_mut() {
                if *value != 0 && reader.bit()? {
                    *value = -*value;
                }
            }
        }
        if book == 11 {
            for value in group {
                if value.unsigned_abs() == 16 {
                    let mut width = 4;
                    while reader.bit()? {
                        width += 1;
                        if width > 12 {
                            return Err(HuffmanError::CoefficientOutOfRange);
                        }
                    }
                    let magnitude = ((1 << width) | reader.read(width)?) as i16;
                    *value = if *value < 0 { -magnitude } else { magnitude };
                }
            }
        }
    }
    Ok(())
}
pub fn read_scalefactor_delta(reader: &mut BitReader<'_>) -> Result<i32, HuffmanError> {
    let index = read_symbol(reader, &BOOK_SCF_TREE, &PREFIXES[0])?;
    if index >= 121 {
        return Err(HuffmanError::InvalidCode);
    }
    Ok(index as i32 - 60)
}

#[cfg(test)]
mod zero_cost_tests {
    use super::*;

    #[test]
    fn zero_symbols_match_serialized_counts_and_preserve_validation() {
        let values = [0i16; 8192];
        let check = |length| {
            let input = &values[..length];
            let costs = spectrum_bit_counts(input).unwrap();
            for (book, &cost) in costs.iter().enumerate() {
                assert_eq!(cost, Some(spectrum_bits(input, book as u8).unwrap()));
            }
        };
        for length in (0..=4096).step_by(4) {
            check(length);
        }
        let mut seed = 0x7264_41a3u32;
        for _ in 0..256 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            check(seed as usize % 2049 * 4);
        }
        assert_eq!(spectrum_bit_counts(&[0; 3]), Err(HuffmanError::InvalidTupleLength));
        assert_eq!(spectrum_bit_counts(&[0, 0, 0, 8192]), Err(HuffmanError::CoefficientOutOfRange));
        let nonzero = [0, 0, 0, 1];
        let costs = spectrum_bit_counts(&nonzero).unwrap();
        assert_eq!(costs[0], None);
        for (book, &cost) in costs.iter().enumerate().skip(1) {
            assert_eq!(cost, Some(spectrum_bits(&nonzero, book as u8).unwrap()));
        }
    }

    #[test]
    fn zero_products_fit_at_the_existing_fused_length_bound() {
        let unit = zero_spectrum_bit_counts(4);
        for length in [0, 4, (usize::MAX / 32) & !3] {
            let actual = zero_spectrum_bit_counts(length);
            for book in 0..12 {
                let expected = (length as u128 / 4) * unit[book].unwrap() as u128;
                assert!(expected <= usize::MAX as u128);
                assert_eq!(actual[book], Some(expected as usize));
            }
        }
        // The serialized writer proves the derived signed zero indices as well
        // as the unsigned zero entries; no duplicate numeric length constants.
        for (book, &cost) in unit.iter().enumerate() {
            assert_eq!(cost, Some(spectrum_bits(&[0; 4], book as u8).unwrap()));
        }
    }
}

#[cfg(test)]
mod packed_counter_tests {
    use super::*;
    fn compare(v: &[i16]) {
        let max = v.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
        let actual = spectrum_bit_counts_kernel::<true>(v, max).unwrap();
        let mut expected = [None; 12];
        for (book, &bound) in MAXIMUM.iter().enumerate() {
            if max <= bound {
                expected[book] = Some(spectrum_bits(v, book as u8).unwrap());
            }
        }
        assert_eq!(actual, expected, "len{} max{}", v.len(), max);
    }
    #[test]
    fn packed_costs_match_original_serialized_writer() {
        for code in 0..625 {
            let mut n = code;
            let mut v = [0i16; 4];
            for x in &mut v {
                *x = (n % 5) as i16 - 2;
                n /= 5;
            }
            compare(&v);
        }
        for a in -12i16..=12 {
            for b in -12i16..=12 {
                compare(&[a, b, b, a]);
            }
        }
        for value in [
            0i16, 1, 15, 16, 17, 31, 32, 63, 64, 127, 128, 255, 256, 511, 512, 1023, 1024, 2047, 2048, 4095, 4096, 8191,
        ] {
            compare(&[value, -value, 0, value]);
            compare(&[value, value, value, value]);
        }
        let mut seed = 0x6432_758fu32;
        for maximum in [
            0, 1, 2, 4, 7, 12, 15, 16, 17, 31, 32, 63, 64, 127, 128, 255, 256, 511, 512, 1023, 1024, 2047, 2048, 4095, 4096, 8191,
        ] {
            for length in [0, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096] {
                let mut v = std::vec![0;length];
                for x in &mut v {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    *x = (seed % (2 * maximum + 1)) as i16 - maximum as i16;
                }
                compare(&v);
            }
        }
    }
    #[test]
    fn public_dispatch_preserves_costs_across_the_packed_length_bound() {
        for maximum in [0u32, 1, 2, 4, 7, 12, 16, 8191] {
            for length in [4096, 4100, 8192] {
                let mut seed = 0x5234_879au32;
                let values: std::vec::Vec<_> = (0..length)
                    .map(|_| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        (seed % (2 * maximum + 1)) as i16 - maximum as i16
                    })
                    .collect();
                let actual = spectrum_bit_counts(&values).unwrap();
                for (book, &bound) in MAXIMUM.iter().enumerate() {
                    let expected = if maximum <= u32::from(bound) {
                        Some(spectrum_bits(&values, book as u8).unwrap())
                    } else {
                        None
                    };
                    assert_eq!(actual[book], expected, "length{length} book{book}");
                }
            }
        }
    }

    #[test]
    fn packed_lane_sums_do_not_carry_at_the_dispatch_limit() {
        for (table, tuple) in [
            (&BOOK_1_2_LENGTHS[..], 4),
            (&BOOK_3_4_LENGTHS[..], 4),
            (&BOOK_5_6_LENGTHS[..], 2),
            (&BOOK_7_8_LENGTHS[..], 2),
            (&BOOK_9_10_LENGTHS[..], 2),
        ] {
            let symbols = 4096 / tuple;
            for word in [
                *table.iter().max_by_key(|&&x| x >> 16).unwrap(),
                *table.iter().max_by_key(|&&x| x & 0xffff).unwrap(),
            ] {
                let mut sum = 0u32;
                for _ in 0..symbols {
                    sum = sum.checked_add(word).unwrap();
                }
                assert_eq!(sum >> 16, (word >> 16) * symbols);
                assert_eq!(sum & 0xffff, (word & 0xffff) * symbols);
            }
        }
    }
}

#[test]
fn prefix_matches_every_code_at_each_bit_offset() {
    use crate::bitwriter::BitWriter;
    for book in 0..=11 {
        let (tree, lengths) = if book == 0 {
            (&BOOK_SCF_TREE[..], &BOOK_SCF_LENGTHS[..])
        } else {
            let (_, lengths, tree) = tables(book).unwrap();
            (tree, lengths)
        };
        let table = &PREFIXES[usize::from(book)];
        for (symbol, &length) in lengths.iter().enumerate() {
            let code = if book == 0 {
                BOOK_SCF_CODES[symbol]
            } else {
                u32::from(tables(book).unwrap().0[symbol])
            };
            for offset in 0..8 {
                let mut buf = [0xff; 8];
                let mut writer = BitWriter::new(&mut buf);
                writer.write(0, offset).unwrap();
                writer.write(code, length).unwrap();
                let end = writer.position();
                for limit in [end, 64] {
                    let mut reader = BitReader::with_bits(&buf, limit).unwrap();
                    reader.skip(usize::from(offset)).unwrap();
                    assert_eq!(read_symbol(&mut reader, tree, table), Ok(symbol));
                    assert_eq!(reader.position(), end);
                }
                let mut short = BitReader::with_bits(&buf, end - 1).unwrap();
                short.skip(usize::from(offset)).unwrap();
                assert_eq!(
                    read_symbol(&mut short, tree, table),
                    Err(HuffmanError::Bits(BitError::InputTooShort))
                );
            }
        }
    }
}
