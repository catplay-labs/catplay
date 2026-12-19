use crate::DecodeError as E;
use crate::parser::{Header, ZIG};

#[derive(Clone, Copy, Default)]
struct Entry {
    symbol: u8,
    bits: u8,
}

// Zero value denotes a raw symbol (including EOB and ZRL).
#[derive(Clone, Copy, Default)]
#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
struct FastAc(i16, u8, u8);

#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
impl FastAc {
    fn new(value: i16, run_or_symbol: u8, bits: u8) -> Self {
        Self(value, run_or_symbol, bits)
    }

    fn unpack(self) -> (i16, u8, u8) {
        (self.0, self.1, self.2)
    }
}

// On Cortex-A7 one aligned load replaces two byte loads and a halfword
// load. ARM926, X1600 and V821 generate better code for separate fields.
#[cfg(all(target_arch = "arm", target_feature = "neon"))]
#[derive(Clone, Copy, Default)]
struct FastAc(u32);

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
impl FastAc {
    fn new(value: i16, run_or_symbol: u8, bits: u8) -> Self {
        Self((u32::from(run_or_symbol) << 24) | (u32::from(bits) << 16) | u32::from(value as u16))
    }

    fn unpack(self) -> (i16, u8, u8) {
        (self.0 as i16, (self.0 >> 24) as u8, (self.0 >> 16) as u8)
    }
}

#[inline(always)]
fn prefix(buf: u32, bits: u32) -> usize {
    if cfg!(all(target_arch = "arm", target_feature = "neon")) {
        // ROR already masks its shift count. Only the low byte is used.
        buf.rotate_right(bits - 8) as u8 as usize
    } else {
        ((buf >> (bits - 8)) & 255) as usize
    }
}

pub(crate) struct Huffman {
    ac_fast: [FastAc; 256],
    fast: [Entry; 256],
    max: [i32; 17],
    offset: [i32; 17],
    symbols: Vec<u8>,
}
impl Huffman {
    pub fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, E> {
        if symbols.is_empty() || symbols.len() > 256 {
            return Err(E::invalid("Huffman symbol count"));
        }
        let mut h = Self {
            ac_fast: [FastAc::default(); 256],
            fast: [Entry::default(); 256],
            max: [-1; 17],
            offset: [0; 17],
            symbols: symbols.to_vec(),
        };
        let (mut code, mut at) = (0u32, 0usize);
        for len in 1..=16 {
            let n = counts[len - 1] as usize;
            if n > 0 && code + n as u32 >= 1u32 << len {
                return Err(E::invalid("oversubscribed/all-one Huffman"));
            }
            if n > 0 {
                h.max[len] = (code + n as u32 - 1) as i32;
                h.offset[len] = at as i32 - code as i32;
            }
            for _ in 0..n {
                if len <= 8 {
                    let first = (code as usize) << (8 - len);
                    for entry in &mut h.fast[first..first + (1 << (8 - len))] {
                        *entry = Entry {
                            symbol: symbols[at],
                            bits: len as u8,
                        };
                    }
                }
                at += 1;
                code += 1;
            }
            code <<= 1;
        }
        // A single lookup consumes both a short Huffman code and its signed
        // amplitude. This avoids a second bit-reader round trip for common ACs.
        for (prefix, entry) in h.fast.iter().enumerate() {
            let size = entry.symbol & 15;
            let run = entry.symbol >> 4;
            if entry.bits == 0 {
                continue;
            }
            if size > 0 && entry.bits + size <= 8 {
                let raw = ((prefix as u32) >> (8 - entry.bits - size)) & ((1 << size) - 1);
                h.ac_fast[prefix] = FastAc::new(extend(raw, size as u32) as i16, run, entry.bits + size);
            } else {
                // Keep the raw symbol for EOB, ZRL, larger amplitudes and
                // invalid symbols so all short codes need just one lookup.
                h.ac_fast[prefix] = FastAc::new(0, entry.symbol, entry.bits);
            }
        }
        Ok(h)
    }
    #[inline(always)]
    fn symbol(&self, r: &mut Reader<'_>) -> Result<u8, E> {
        r.fill(8)?;
        let (code, first_len) = if r.bits >= 8 {
            let prefix = prefix(r.buf, r.bits);
            let e = self.fast[prefix];
            if e.bits != 0 {
                r.bits -= e.bits as u32;
                return Ok(e.symbol);
            }
            // No code <=8 bits matches this prefix. Consume it once instead
            // of repeating eight bit-reader calls in the canonical slow path.
            r.bits -= 8;
            (prefix as i32, 9)
        } else {
            (0, 1)
        };
        self.canonical(r, code, first_len)
    }

    // ARMv5 has fewer registers. Outlining the two uncommon paths keeps
    // short ACs in registers there. MIPS and RV32 benefit from inlining.
    #[cfg_attr(target_arch = "arm", inline(never))]
    #[cfg_attr(not(target_arch = "arm"), inline(always))]
    fn canonical(&self, r: &mut Reader<'_>, mut code: i32, first_len: usize) -> Result<u8, E> {
        for len in first_len..=16 {
            code = (code << 1) | r.take(1)? as i32;
            // Canonical prefixes are consecutive: if code < min[len],
            // a shorter code would already have matched.
            if code <= self.max[len] {
                return self
                    .symbols
                    .get((code + self.offset[len]) as usize)
                    .copied()
                    .ok_or_else(|| E::invalid("Huffman index"));
            }
        }
        Err(E::invalid("Huffman code"))
    }
}
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u32,
    marker: Option<u8>,
}
impl Reader<'_> {
    #[inline(always)]
    fn fill(&mut self, n: u32) -> Result<(), E> {
        if self.bits >= n {
            return Ok(());
        }
        // A native-word refill for the frequent three unstuffed bytes. The
        // slow path below handles every FF, marker, and short input boundary.
        if self.bits <= 7
            && n <= 24
            && self.marker.is_none()
            && let Some(bytes) = self.data.get(self.pos..self.pos + 3)
            && bytes[0] != 255
            && bytes[1] != 255
            && bytes[2] != 255
        {
            self.buf = (self.buf << 24) | (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
            self.bits += 24;
            self.pos += 3;
            return Ok(());
        }
        self.refill_slow(n).map_err(E::propagate)
    }

    #[cfg_attr(target_arch = "arm", cold, inline(never))]
    #[cfg_attr(not(target_arch = "arm"), inline(always))]
    fn refill_slow(&mut self, n: u32) -> Result<(), E> {
        // Refill in batches, retaining at most31 live bits in the native word.
        // Marker handling stops before reading any byte from the next segment.
        let target = n.max(24);
        while self.bits < target && self.marker.is_none() {
            let mut b = *self
                .data
                .get(self.pos)
                .ok_or_else(|| E::invalid("truncated entropy"))?;
            self.pos += 1;
            if b == 255 {
                loop {
                    b = *self
                        .data
                        .get(self.pos)
                        .ok_or_else(|| E::invalid("truncated marker"))?;
                    self.pos += 1;
                    if b != 255 {
                        break;
                    }
                }
                if b != 0 {
                    self.marker = Some(b);
                    break;
                }
                b = 255;
            }
            self.buf = (self.buf << 8) | b as u32;
            self.bits += 8;
        }
        Ok(())
    }
    #[inline(always)]
    fn take(&mut self, n: u32) -> Result<u32, E> {
        if n == 0 {
            return Ok(0);
        }
        self.fill(n)?;
        if self.bits < n {
            return Err(E::invalid("premature marker"));
        }
        self.bits -= n;
        Ok((self.buf >> self.bits) & ((1 << n) - 1))
    }
    fn marker(&mut self) -> Result<u8, E> {
        self.bits = 0;
        self.buf = 0;
        if let Some(m) = self.marker.take() {
            return Ok(m);
        }
        if self.data.get(self.pos) != Some(&255) {
            return Err(E::invalid("expected entropy marker"));
        }
        self.pos += 1;
        while self.data.get(self.pos) == Some(&255) {
            self.pos += 1;
        }
        let m = *self
            .data
            .get(self.pos)
            .ok_or_else(|| E::invalid("missing EOI"))?;
        self.pos += 1;
        Ok(m)
    }
}
#[inline(always)]
fn extend(v: u32, n: u32) -> i32 {
    if n == 0 {
        0
    } else if v < (1 << (n - 1)) {
        v as i32 + 1 - (1i32 << n)
    } else {
        v as i32
    }
}
pub(crate) struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
}
#[inline(never)]
fn block(r: &mut Reader<'_>, dc: &Huffman, ac: &Huffman, prediction: &mut i32, block: &mut [i16; 64]) -> Result<usize, E> {
    block.fill(0);
    let n = dc.symbol(r).map_err(E::propagate)? as u32;
    if n > 11 {
        return Err(E::invalid("DC size"));
    }
    *prediction = prediction
        .checked_add(extend(r.take(n)?, n))
        .ok_or_else(|| E::invalid("DC overflow"))?;
    block[0] = i16::try_from(*prediction).map_err(|_| E::invalid("DC coefficient range"))?;
    let mut k = 1;
    let mut last = 0;
    // Consume a run of short ACs entirely in registers. Synchronize
    // the bit count only when refilling, leaving the loop or decoding
    // a symbol whose amplitude does not fit the eight-bit prefix.
    let mut bits = r.bits;
    let mut buf = r.buf;
    'coeff: while k < 64 {
        if bits < 8 {
            r.bits = bits;
            r.fill(8)?;
            bits = r.bits;
            buf = r.buf;
        }
        // Long codes and short tails before a marker share one canonical
        // decoder. Separate calls cause LLVM to unroll the tail and spill
        // several Huffman thresholds on every block, even far from EOI.
        let symbol = 'decode: {
            let (prefix, first_len) = if bits >= 8 {
                let prefix = prefix(buf, bits);
                let (value, run_or_symbol, consumed) = ac.ac_fast[prefix].unpack();
                bits -= consumed as u32;
                if value != 0 {
                    k += run_or_symbol as usize;
                    if k >= 64 {
                        return Err(E::invalid("AC coefficient overflow"));
                    }
                    let at = ZIG[k] as usize;
                    block[at] = value;
                    last = k;
                    k += 1;
                    continue 'coeff;
                }
                r.bits = bits;
                if consumed != 0 {
                    break 'decode run_or_symbol;
                }
                r.bits -= 8;
                (prefix as i32, 9)
            } else {
                (0, 1)
            };
            ac.canonical(r, prefix, first_len).map_err(E::propagate)?
        };
        bits = r.bits;
        buf = r.buf;
        let run = (symbol >> 4) as usize;
        let n = (symbol & 15) as u32;
        if n == 0 {
            if run == 0 {
                break;
            }
            if run != 15 {
                return Err(E::invalid("AC run"));
            }
            k += 16;
            if k > 64 {
                return Err(E::invalid("AC run overflow"));
            }
            continue;
        }
        if n > 10 {
            return Err(E::invalid("AC size"));
        }
        k += run;
        if k >= 64 {
            return Err(E::invalid("AC coefficient overflow"));
        }
        let at = ZIG[k] as usize;
        block[at] = extend(r.take(n)?, n) as i16;
        bits = r.bits;
        buf = r.buf;
        last = k;
        k += 1;
    }
    r.bits = bits;
    Ok(last)
}

/// Emit each completed MCU row with its predecessor still available.
/// Plane rows wrap every 16 lines (32 for 4:2:0 luma).
// Keeping this loop separate from header parsing reduces spills on ARM926.
#[inline(never)]
pub(crate) fn decode(data: &[u8], h: &Header, mut emit: impl FnMut(usize, &[Plane])) -> Result<(), E> {
    let mw = h.width.div_ceil(h.max_h * 8);
    let mh = h.height.div_ceil(h.max_v * 8);
    let mut planes: Vec<Plane> = h
        .components
        .iter()
        .map(|c| {
            let stride = mw * c.h * 8;
            Ok(Plane {
                data: crate::zeros(stride * mh.min(2) * c.v * 8)?,
                stride,
            })
        })
        .collect::<Result<_, E>>()
        .map_err(E::propagate)?;
    let mut prediction = [0i32; 3];
    let mut coeff = [0i16; 64];
    let mut r = Reader {
        data,
        pos: h.start,
        buf: 0,
        bits: 0,
        marker: None,
    };
    let mut rst = 0;
    for my in 0..mh {
        for mx in 0..mw {
            let index = my * mw + mx;
            if index > 0 && h.restart > 0 && index.is_multiple_of(h.restart) {
                if r.marker().map_err(E::propagate)? != 0xd0 + (rst & 7) {
                    return Err(E::invalid("restart sequence"));
                }
                rst = rst.wrapping_add(1);
                prediction.fill(0);
            }
            for &ci in &h.scan {
                let c = &h.components[ci];
                let plane = &mut planes[ci];
                let dc = h.dc[c.dc].as_ref().unwrap();
                let ac = h.ac[c.ac].as_ref().unwrap();
                for by in 0..c.v {
                    for bx in 0..c.h {
                        let last = block(&mut r, dc, ac, &mut prediction[ci], &mut coeff).map_err(E::propagate)?;
                        let at = ((my & 1) * c.v + by) * 8 * plane.stride + (mx * c.h + bx) * 8;
                        if last == 0 {
                            crate::idct::idct_int_1x1(
                                i32::from(coeff[0]) * i32::from(h.quant[c.qt][0]),
                                &mut plane.data[at..],
                                plane.stride,
                            );
                        } else if last <= 9 {
                            crate::idct::idct4x4(&coeff, &h.quant[c.qt], &mut plane.data[at..], plane.stride);
                        } else {
                            crate::idct::idct_int(&coeff, &h.quant[c.qt], &mut plane.data[at..], plane.stride);
                        }
                    }
                }
            }
        }
        emit(my, &planes);
    }
    if r.marker().map_err(E::propagate)? != 0xd9 {
        return Err(E::invalid("missing EOI"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_huffman_trees_reserving_no_padding_code_are_rejected() {
        let mut counts = [0; 16];
        counts[0] = 2;
        assert!(Huffman::new(&counts, &[0, 1]).is_err());
        counts[0] = 1;
        assert!(Huffman::new(&counts, &[0]).is_ok());
    }
}

#[cfg(test)]
mod fast_ac_contract {
    use super::*;
    #[test]
    fn short_codes_retain_a_raw_symbol_when_the_amplitude_does_not_fit() {
        let mut counts = [0; 16];
        counts[1] = 3;
        let h = Huffman::new(&counts, &[0x27, 0xf0, 0x00]).unwrap();
        for (prefix, symbol) in [(0, 0x27), (64, 0xf0), (128, 0x00)] {
            let entry = h.ac_fast[prefix];
            assert_eq!(entry.unpack(), (0, symbol, 2));
        }
        assert_eq!(h.ac_fast[192].unpack().2, 0);
    }
    #[test]
    fn combined_ac_lookup_extends_values_and_preserves_run_and_bit_count() {
        let mut counts = [0; 16];
        counts[0] = 1;
        let h = Huffman::new(&counts, &[0x22]).unwrap();
        for (prefix, value) in [(0x00, -3), (0x20, -2), (0x40, 2), (0x60, 3)] {
            let e = h.ac_fast[prefix];
            assert_eq!(e.unpack(), (value, 2, 3));
        }
        assert_eq!(h.ac_fast[0x80].unpack().2, 0);
        let h = Huffman::new(&counts, &[0]).unwrap();
        assert_eq!(h.ac_fast[0].unpack(), (0, 0, 1));
    }
}

#[cfg(test)]
mod refill_contract {
    use super::*;
    #[test]
    fn refill_preserves_data_with_stuffing_at_each_batch_position() {
        for at in 0..6 {
            let mut plain = vec![0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc];
            plain[at] = 255;
            let mut encoded = Vec::new();
            for &b in &plain {
                encoded.push(b);
                if b == 255 {
                    encoded.push(0);
                }
            }
            encoded.extend([255, 217]);
            let mut r = Reader {
                data: &encoded,
                pos: 0,
                buf: 0,
                bits: 0,
                marker: None,
            };
            for b in plain {
                assert_eq!(r.take(8).unwrap(), b as u32);
            }
            assert_eq!(r.marker().unwrap(), 217);
        }
    }
    #[test]
    fn batched_native_word_refill_preserves_stuffed_bytes_and_marker_boundary() {
        let data = [0x12, 0x34, 0x56, 0xff, 0, 0x78, 0xff, 0xd9];
        let mut r = Reader {
            data: &data,
            pos: 0,
            buf: 0,
            bits: 0,
            marker: None,
        };
        for want in [1, 2, 3, 4, 5, 6, 15, 15, 7, 8] {
            assert_eq!(r.take(4).unwrap(), want);
            assert!(r.bits <= 31);
        }
        assert_eq!(r.marker().unwrap(), 0xd9);
    }
}

#[cfg(test)]
mod reused_coefficients {
    use super::*;
    #[test]
    fn dc_narrowing_is_checked_at_both_signed_boundaries() {
        let mut counts = [0; 16];
        counts[0] = 1;
        let dc = Huffman::new(&counts, &[1]).unwrap();
        let ac = Huffman::new(&counts, &[0]).unwrap();
        for (start, byte, want) in [
            (32766, 0x5f, Some(32767)),
            (32767, 0x5f, None),
            (-32767, 0x1f, Some(-32768)),
            (-32768, 0x1f, None),
        ] {
            let data = [byte, 255, 217];
            let mut r = Reader {
                data: &data,
                pos: 0,
                buf: 0,
                bits: 0,
                marker: None,
            };
            let mut prediction = start;
            let mut c = [123i16; 64];
            let result = block(&mut r, &dc, &ac, &mut prediction, &mut c);
            if let Some(value) = want {
                assert_eq!(result.unwrap(), 0);
                assert_eq!(i32::from(c[0]), value);
            } else {
                assert!(matches!(result, Err(E::Invalid("DC coefficient range"))));
            }
        }
    }
    #[test]
    fn zero_run_can_end_at_the_block_boundary_but_cannot_cross_it() {
        let mut counts = [0; 16];
        counts[0] = 1;
        let dc = Huffman::new(&counts, &[0]).unwrap();
        counts[0] = 0;
        counts[1] = 2;
        let ac = Huffman::new(&counts, &[0xf0, 0xe1]).unwrap();
        let decode = |data: &[u8]| {
            let mut reader = Reader {
                data,
                pos: 0,
                buf: 0,
                bits: 0,
                marker: None,
            };
            block(&mut reader, &dc, &ac, &mut 0, &mut [0; 64])
        };
        // DC, two ZRLs, a +1 at zigzag index 47 and a final ZRL.
        assert_eq!(decode(&[0x03, 0x3f, 0xff, 0xd9]).unwrap(), 47);
        // DC followed by four ZRLs would consume 65 coefficients.
        assert!(matches!(decode(&[0, 0x7f, 0xff, 0xd9]), Err(E::Invalid("AC run overflow"))));
    }

    #[test]
    fn dc_only_block_clears_all_previous_coefficients() {
        let mut counts = [0; 16];
        counts[0] = 1;
        let table = Huffman::new(&counts, &[0]).unwrap();
        let mut r = Reader {
            data: &[0x3f, 0xff, 0xd9],
            pos: 0,
            buf: 0,
            bits: 0,
            marker: None,
        };
        let mut coeff = [123; 64];
        let last = block(&mut r, &table, &table, &mut 0, &mut coeff).unwrap();
        assert_eq!(last, 0);
        assert_eq!(coeff, [0; 64]);
        assert_eq!(r.marker().unwrap(), 0xd9);
    }
}

#[cfg(test)]
mod long_codes {
    use super::*;
    #[test]
    fn long_huffman_codes_consume_exact_bits_before_marker() {
        for len in 9..=16 {
            let mut counts = [0; 16];
            counts[len - 1] = 1;
            let h = Huffman::new(&counts, &[0x23]).unwrap();
            let data = [0, ((1u16 << (16 - len)) - 1) as u8, 0xff, 0xd9];
            let mut r = Reader {
                data: &data,
                pos: 0,
                buf: 0,
                bits: 0,
                marker: None,
            };
            assert_eq!(h.symbol(&mut r).unwrap(), 0x23);
            assert_eq!(r.take((16 - len) as u32).unwrap(), (1 << (16 - len)) - 1);
            assert_eq!(r.marker().unwrap(), 0xd9);
        }
    }
}
