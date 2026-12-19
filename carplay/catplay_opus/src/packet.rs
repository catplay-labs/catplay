//! Ordinary, single-stream Opus packet framing and TOC inspection.
//!
//! [`Packet::parse`] validates the framing, duration and per-frame byte limits.
//! It does **not** validate the compressed audio inside each frame. Zero-byte
//! frames are legal, and padding is returned as opaque bytes. Self-delimited
//! multistream framing, extension parsing and 96 kHz output are unsupported.
//! No allocation or unsafe code is used; frame payloads borrow the input.

use core::iter::FusedIterator;

/// Maximum number of 2.5 ms frames in an ordinary 120 ms Opus packet.
pub const MAX_FRAMES: usize = 48;
/// Maximum encoded length of one ordinary Opus frame.
pub const MAX_FRAME_BYTES: usize = 1275;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketError {
    /// Missing bytes, inconsistent lengths, an excessive frame size or duration.
    InvalidPacket,
    /// The decoder accepts the classical 8, 12, 16, 24 and 48 kHz API rates.
    UnsupportedSampleRate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Silk,
    Hybrid,
    Celt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bandwidth {
    Narrowband,
    Mediumband,
    Wideband,
    Superwideband,
    Fullband,
}

impl Bandwidth {
    /// The corresponding `OPUS_BANDWIDTH_*` value from the C API.
    pub const fn opus_code(self) -> i32 {
        match self {
            Self::Narrowband => 1101,
            Self::Mediumband => 1102,
            Self::Wideband => 1103,
            Self::Superwideband => 1104,
            Self::Fullband => 1105,
        }
    }
}

/// A TOC byte can be inspected without claiming that the whole packet is valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Toc(u8);

impl Toc {
    pub const fn new(byte: u8) -> Self {
        Self(byte)
    }

    pub const fn byte(self) -> u8 {
        self.0
    }

    pub const fn mode(self) -> Mode {
        if self.0 & 0x80 != 0 {
            Mode::Celt
        } else if self.0 & 0x60 == 0x60 {
            Mode::Hybrid
        } else {
            Mode::Silk
        }
    }

    pub const fn bandwidth(self) -> Bandwidth {
        if self.0 & 0x80 != 0 {
            match (self.0 >> 5) & 3 {
                0 => Bandwidth::Narrowband,
                1 => Bandwidth::Wideband,
                2 => Bandwidth::Superwideband,
                _ => Bandwidth::Fullband,
            }
        } else if self.0 & 0x60 == 0x60 {
            if self.0 & 0x10 != 0 {
                Bandwidth::Fullband
            } else {
                Bandwidth::Superwideband
            }
        } else {
            match (self.0 >> 5) & 3 {
                0 => Bandwidth::Narrowband,
                1 => Bandwidth::Mediumband,
                _ => Bandwidth::Wideband,
            }
        }
    }

    pub const fn channels(self) -> usize {
        if self.0 & 4 != 0 { 2 } else { 1 }
    }

    /// Duration of a single frame, in microseconds, independently of PCM rate.
    pub const fn frame_duration_us(self) -> u32 {
        if self.0 & 0x80 != 0 {
            2500 << ((self.0 >> 3) & 3)
        } else if self.0 & 0x60 == 0x60 {
            if self.0 & 8 != 0 { 20_000 } else { 10_000 }
        } else {
            match (self.0 >> 3) & 3 {
                0 => 10_000,
                1 => 20_000,
                2 => 40_000,
                _ => 60_000,
            }
        }
    }

    /// Samples **per channel** in one frame at a classical Opus API rate.
    pub const fn samples_per_frame(self, sample_rate: u32) -> Result<usize, PacketError> {
        match sample_rate {
            8000 | 12000 | 16000 | 24000 | 48000 => {
                // First divide by 400 so every supported rate remains integral.
                Ok((sample_rate / 400 * (self.frame_duration_us() / 2500)) as usize)
            }
            _ => Err(PacketError::UnsupportedSampleRate),
        }
    }
}

/// Read only the frame-count header, matching `opus_packet_get_nb_frames`.
///
/// This deliberately does not validate the rest of the packet: a code-3 header
/// with a zero count returns `Ok(0)`, although [`Packet::parse`] rejects it.
pub fn packet_frame_count(data: &[u8]) -> Result<usize, PacketError> {
    let toc = *data.first().ok_or(PacketError::InvalidPacket)?;
    match toc & 3 {
        0 => Ok(1),
        1 | 2 => Ok(2),
        _ => data
            .get(1)
            .map(|&ch| (ch & 63) as usize)
            .ok_or(PacketError::InvalidPacket),
    }
}

/// Header-only sample-count query, with the C API's 120 ms duration check.
///
/// Like `opus_packet_get_nb_samples`, this does not validate payload lengths.
/// Use [`Packet::parse`] when framing validity matters.
pub fn packet_samples(data: &[u8], sample_rate: u32) -> Result<usize, PacketError> {
    let count = packet_frame_count(data)?;
    let toc = Toc(data[0]);
    let samples = toc.samples_per_frame(sample_rate)? * count;
    if samples * 25 > sample_rate as usize * 3 {
        return Err(PacketError::InvalidPacket);
    }
    Ok(samples)
}

/// A validated framing view of one ordinary single-stream packet.
///
/// The fixed frame-size table consumes 96 bytes regardless of frame count;
/// compressed data and padding are borrowed. No packet data is copied.
#[derive(Clone, Debug)]
pub struct Packet<'a> {
    data: &'a [u8],
    sizes: [u16; MAX_FRAMES],
    payload_offset: usize,
    padding_len: usize,
    count: u8,
}

impl<'a> Packet<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, PacketError> {
        let toc = Toc(*data.first().ok_or(PacketError::InvalidPacket)?);
        let mut cursor = 1usize;
        let mut end = data.len();
        let mut sizes = [0u16; MAX_FRAMES];
        let count;
        match toc.byte() & 3 {
            0 => {
                count = 1;
                sizes[0] = checked_size(end - cursor)?;
            }
            1 => {
                count = 2;
                let remaining = end - cursor;
                if !remaining.is_multiple_of(2) {
                    return Err(PacketError::InvalidPacket);
                }
                sizes[0] = checked_size(remaining / 2)?;
                sizes[1] = sizes[0];
            }
            2 => {
                count = 2;
                sizes[0] = read_size(data, &mut cursor, end)?;
                let remaining = end - cursor;
                if sizes[0] as usize > remaining {
                    return Err(PacketError::InvalidPacket);
                }
                sizes[1] = checked_size(remaining - sizes[0] as usize)?;
            }
            _ => {
                let ch = *data.get(cursor).ok_or(PacketError::InvalidPacket)?;
                cursor += 1;
                count = (ch & 63) as usize;
                if count == 0 || count > MAX_FRAMES || toc.frame_duration_us() as usize * count > 120_000 {
                    return Err(PacketError::InvalidPacket);
                }
                if ch & 64 != 0 {
                    loop {
                        if cursor >= end {
                            return Err(PacketError::InvalidPacket);
                        }
                        let p = data[cursor];
                        cursor += 1;
                        let padding = if p == 255 { 254 } else { p as usize };
                        // `end` excludes trailing padding while the length
                        // bytes are consumed from the front of the packet.
                        end = end
                            .checked_sub(padding)
                            .filter(|&value| value >= cursor)
                            .ok_or(PacketError::InvalidPacket)?;
                        if p != 255 {
                            break;
                        }
                    }
                }
                if ch & 128 != 0 {
                    let mut known_payload = 0usize;
                    for size in &mut sizes[..count - 1] {
                        *size = read_size(data, &mut cursor, end)?;
                        known_payload += *size as usize;
                    }
                    let remaining = end - cursor;
                    if known_payload > remaining {
                        return Err(PacketError::InvalidPacket);
                    }
                    sizes[count - 1] = checked_size(remaining - known_payload)?;
                } else {
                    let remaining = end - cursor;
                    if !remaining.is_multiple_of(count) {
                        return Err(PacketError::InvalidPacket);
                    }
                    let size = checked_size(remaining / count)?;
                    sizes[..count].fill(size);
                }
            }
        }
        Ok(Self {
            data,
            sizes,
            payload_offset: cursor,
            padding_len: data.len() - end,
            count: count as u8,
        })
    }

    pub fn toc(&self) -> Toc {
        Toc(self.data[0])
    }

    pub fn mode(&self) -> Mode {
        self.toc().mode()
    }

    pub fn bandwidth(&self) -> Bandwidth {
        self.toc().bandwidth()
    }

    pub fn channels(&self) -> usize {
        self.toc().channels()
    }

    pub fn frame_count(&self) -> usize {
        self.count as usize
    }

    pub fn frame_sizes(&self) -> &[u16] {
        &self.sizes[..self.frame_count()]
    }

    pub fn payload_offset(&self) -> usize {
        self.payload_offset
    }

    /// Opaque trailing padding; no assumption about extension contents is made.
    pub fn padding(&self) -> &'a [u8] {
        &self.data[self.data.len() - self.padding_len..]
    }

    /// The original complete packet, including its framing and padding.
    pub fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    pub fn frame(&self, index: usize) -> Option<&'a [u8]> {
        if index >= self.frame_count() {
            return None;
        }
        let offset = self.payload_offset
            + self.sizes[..index]
                .iter()
                .map(|&size| size as usize)
                .sum::<usize>();
        Some(&self.data[offset..offset + self.sizes[index] as usize])
    }

    pub fn frames(&self) -> Frames<'_, 'a> {
        Frames {
            data: self.data,
            sizes: self.frame_sizes().iter(),
            offset: self.payload_offset,
        }
    }

    pub fn samples_per_frame(&self, sample_rate: u32) -> Result<usize, PacketError> {
        self.toc().samples_per_frame(sample_rate)
    }

    /// Total samples per channel, not the interleaved channel count.
    pub fn samples(&self, sample_rate: u32) -> Result<usize, PacketError> {
        self.samples_per_frame(sample_rate)
            .map(|samples| samples * self.frame_count())
    }
}

fn checked_size(size: usize) -> Result<u16, PacketError> {
    if size > MAX_FRAME_BYTES {
        Err(PacketError::InvalidPacket)
    } else {
        Ok(size as u16)
    }
}

fn read_size(data: &[u8], cursor: &mut usize, end: usize) -> Result<u16, PacketError> {
    if *cursor >= end {
        return Err(PacketError::InvalidPacket);
    }
    let first = data[*cursor] as u16;
    *cursor += 1;
    if first < 252 {
        return Ok(first);
    }
    if *cursor >= end {
        return Err(PacketError::InvalidPacket);
    }
    let second = data[*cursor] as u16;
    *cursor += 1;
    Ok(first + 4 * second)
}

/// Borrowing, exact-size iterator over compressed frames.
#[derive(Clone, Debug)]
pub struct Frames<'p, 'a> {
    data: &'a [u8],
    sizes: core::slice::Iter<'p, u16>,
    offset: usize,
}

impl<'a> Iterator for Frames<'_, 'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        let size = *self.sizes.next()? as usize;
        let start = self.offset;
        self.offset += size;
        Some(&self.data[start..self.offset])
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.sizes.size_hint()
    }
}

impl ExactSizeIterator for Frames<'_, '_> {}
impl FusedIterator for Frames<'_, '_> {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_frames_are_legal_but_empty_packets_are_not() {
        assert!(Packet::parse(&[]).is_err());
        let packet = Packet::parse(&[0x80]).unwrap();
        assert_eq!(packet.frame_count(), 1);
        assert_eq!(packet.frame(0), Some(&[][..]));
        assert_eq!(packet.frame(1), None);
        assert_eq!(packet.samples(24_000), Ok(60));
    }

    #[test]
    fn code_three_vbr_and_padding_borrow_exact_bytes() {
        // CELT NB, 2.5 ms, two VBR frames, three bytes of padding.
        let bytes = [0x83, 0xc2, 3, 1, 0x11, 0x22, 0x23, 9, 8, 7];
        let packet = Packet::parse(&bytes).unwrap();
        assert_eq!(packet.frame_sizes(), &[1, 2]);
        assert_eq!(packet.payload_offset(), 4);
        assert_eq!(packet.frame(0), Some(&bytes[4..5]));
        assert_eq!(packet.frame(1), Some(&bytes[5..7]));
        assert_eq!(packet.padding(), &[9, 8, 7]);
        let mut frames = packet.frames();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames.next(), packet.frame(0));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames.next(), packet.frame(1));
        assert_eq!(frames.next(), None);
        assert_eq!(frames.next(), None);
    }

    #[test]
    fn header_queries_do_not_replace_validation() {
        assert_eq!(packet_frame_count(&[0x83, 0]), Ok(0));
        assert_eq!(packet_samples(&[0x83, 0], 24_000), Ok(0));
        assert!(Packet::parse(&[0x83, 0]).is_err());
        assert_eq!(packet_frame_count(&[0x81, 9]), Ok(2));
        assert!(Packet::parse(&[0x81, 9]).is_err());
    }

    #[test]
    fn duration_and_rate_limits_are_explicit() {
        assert_eq!(Toc::new(0x18).frame_duration_us(), 60_000);
        assert_eq!(Toc::new(0x80).samples_per_frame(24_000), Ok(60));
        assert_eq!(Toc::new(0x60).mode(), Mode::Hybrid);
        assert_eq!(Toc::new(0x60).bandwidth(), Bandwidth::Superwideband);
        assert_eq!(Toc::new(0x18).samples_per_frame(44_100), Err(PacketError::UnsupportedSampleRate));
        assert!(Packet::parse(&[0x1b, 3]).is_err());
        assert!(Packet::parse(&[0x83, 49]).is_err());
        assert_eq!(Packet::parse(&[0x83, 48]).unwrap().frame_count(), 48);
    }
}
