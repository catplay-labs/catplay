//! Allocation-free, most-significant-bit first AAC bit writing.
//!
//! The caller owns the output buffer. Each write checks its entire capacity
//! before changing output. Only written bytes are touched; unused low bits of
//! the last byte are zero. Counting uses the same `BitSink` interface.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitError {
    InvalidWidth,
    InvalidLength,
    OutputTooSmall,
    InputTooShort,
    PositionOverflow,
}

pub trait BitSink {
    fn position(&self) -> usize;
    /// Write the low `width` bits of `value`, most significant bit first.
    /// High bits are ignored, as in FDKwriteBits. Width may be 0..=32.
    fn write(&mut self, value: u32, width: u8) -> Result<(), BitError>;

    fn bit(&mut self, value: bool) -> Result<(), BitError> {
        self.write(u32::from(value), 1)
    }

    /// Pad to a byte boundary relative to `anchor` with zero bits.
    fn align(&mut self, anchor: usize) -> Result<(), BitError> {
        let relative = self
            .position()
            .checked_sub(anchor)
            .ok_or(BitError::InvalidLength)?;
        self.write(0, ((8 - (relative & 7)) & 7) as u8)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BitCounter {
    position: usize,
}
impl BitCounter {
    pub const fn new() -> Self {
        Self { position: 0 }
    }
    pub const fn with_position(position: usize) -> Self {
        Self { position }
    }
}
impl BitSink for BitCounter {
    fn position(&self) -> usize {
        self.position
    }
    fn write(&mut self, _value: u32, width: u8) -> Result<(), BitError> {
        if width > 32 {
            return Err(BitError::InvalidWidth);
        }
        self.position = self
            .position
            .checked_add(usize::from(width))
            .ok_or(BitError::PositionOverflow)?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct BitWriter<'a> {
    output: &'a mut [u8],
    position: usize,
}
impl<'a> BitWriter<'a> {
    pub fn new(output: &'a mut [u8]) -> Self {
        Self { output, position: 0 }
    }
    pub fn position(&self) -> usize {
        self.position
    }
    pub fn bytes_written(&self) -> usize {
        self.position.div_ceil(8)
    }
    pub fn capacity_bits(&self) -> usize {
        self.output.len().saturating_mul(8)
    }
    pub fn remaining_bits(&self) -> usize {
        self.capacity_bits() - self.position
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.output[..self.bytes_written()]
    }
    pub fn into_bytes(self) -> &'a mut [u8] {
        let length = self.bytes_written();
        &mut self.output[..length]
    }

    pub fn write(&mut self, value: u32, width: u8) -> Result<(), BitError> {
        <Self as BitSink>::write(self, value, width)
    }
    pub fn bit(&mut self, value: bool) -> Result<(), BitError> {
        <Self as BitSink>::bit(self, value)
    }
    pub fn align(&mut self, anchor: usize) -> Result<(), BitError> {
        <Self as BitSink>::align(self, anchor)
    }

    /// Replace already-written bits, for example a packet-length field.
    pub fn patch(&mut self, position: usize, value: u32, width: u8) -> Result<(), BitError> {
        if width > 32 {
            return Err(BitError::InvalidWidth);
        }
        if position
            .checked_add(usize::from(width))
            .is_none_or(|end| end > self.position)
        {
            return Err(BitError::InvalidLength);
        }
        self.write_at(position, value, width, false);
        Ok(())
    }

    /// Copy the first `bits` of a source into the current, possibly unaligned,
    /// position. Errors leave the writer and its output unchanged.
    pub fn copy_bits(&mut self, source: &[u8], bits: usize) -> Result<(), BitError> {
        if bits > source.len().saturating_mul(8) {
            return Err(BitError::InvalidLength);
        }
        self.check_capacity(bits)?;
        let bytes = bits / 8;
        if self.position.is_multiple_of(8) {
            let start = self.position / 8;
            self.output[start..start + bytes].copy_from_slice(&source[..bytes]);
            self.position += bytes * 8;
        } else {
            for &value in &source[..bytes] {
                self.write_at(self.position, u32::from(value), 8, true);
                self.position += 8;
            }
        }
        let rest = (bits & 7) as u8;
        if rest != 0 {
            self.write_at(self.position, u32::from(source[bytes] >> (8 - rest)), rest, true);
            self.position += usize::from(rest);
        }
        Ok(())
    }

    pub fn write_bytes(&mut self, source: &[u8]) -> Result<(), BitError> {
        let bits = source
            .len()
            .checked_mul(8)
            .ok_or(BitError::PositionOverflow)?;
        self.copy_bits(source, bits)
    }

    fn check_capacity(&self, width: usize) -> Result<(), BitError> {
        let end = self
            .position
            .checked_add(width)
            .ok_or(BitError::PositionOverflow)?;
        if end.div_ceil(8) > self.output.len() {
            return Err(BitError::OutputTooSmall);
        }
        Ok(())
    }

    fn write_at(&mut self, mut position: usize, value: u32, mut width: u8, clear_new_bytes: bool) {
        while width > 0 {
            let offset = (position & 7) as u8;
            let take = width.min(8 - offset);
            let index = position / 8;
            if clear_new_bytes && offset == 0 {
                self.output[index] = 0;
            }
            let mask = ((1_u16 << take) - 1) as u8;
            let shift = 8 - offset - take;
            let part = ((value >> (width - take)) as u8 & mask) << shift;
            self.output[index] = (self.output[index] & !(mask << shift)) | part;
            position += usize::from(take);
            width -= take;
        }
    }
}
impl BitSink for BitWriter<'_> {
    fn position(&self) -> usize {
        self.position
    }
    fn write(&mut self, value: u32, width: u8) -> Result<(), BitError> {
        if width > 32 {
            return Err(BitError::InvalidWidth);
        }
        self.check_capacity(usize::from(width))?;
        self.write_at(self.position, value, width, true);
        self.position += usize::from(width);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_transactional_and_patching_preserves_neighbors() {
        let mut bytes = [0xff; 4];
        let mut writer = BitWriter::new(&mut bytes);
        writer.write(0x15, 5).unwrap();
        writer.write(0x2a, 6).unwrap();
        assert_eq!(writer.as_bytes(), &[0xad, 0x40]);
        writer.patch(3, 0, 5).unwrap();
        assert_eq!(writer.as_bytes(), &[0xa0, 0x40]);
        let before = writer.as_bytes().to_vec();
        assert_eq!(writer.write(0, 32), Err(BitError::OutputTooSmall));
        assert_eq!(writer.patch(9, 0, 3), Err(BitError::InvalidLength));
        assert_eq!(writer.write(0, 33), Err(BitError::InvalidWidth));
        assert_eq!(writer.copy_bits(&[0], 9), Err(BitError::InvalidLength));
        assert_eq!(writer.position(), 11);
        assert_eq!(writer.as_bytes(), before);
    }
}

/// Sequential writer for the encoder's pre-counted, byte-aligned access unit.
/// Keep pending bits at the high end of a word until a complete word is ready.
pub(crate) struct PacketWriter<'a> {
    output: &'a mut [u8],
    position: usize,
    word: u32,
}

impl<'a> PacketWriter<'a> {
    pub(crate) fn new(output: &'a mut [u8]) -> Self {
        Self {
            output,
            position: 0,
            word: 0,
        }
    }

    pub(crate) fn finish(self) -> Result<usize, BitError> {
        if !self.position.is_multiple_of(8) {
            return Err(BitError::InvalidLength);
        }
        let bytes = self.position / 8;
        let pending = bytes % 4;
        self.output[bytes - pending..bytes].copy_from_slice(&self.word.to_be_bytes()[..pending]);
        Ok(bytes)
    }
}

impl BitSink for PacketWriter<'_> {
    fn position(&self) -> usize {
        self.position
    }

    #[inline]
    fn write(&mut self, value: u32, width: u8) -> Result<(), BitError> {
        if width == 0 {
            return Ok(());
        }
        if width > 32 {
            return Err(BitError::InvalidWidth);
        }
        let end = self
            .position
            .checked_add(usize::from(width))
            .ok_or(BitError::PositionOverflow)?;
        if end.div_ceil(8) > self.output.len() {
            return Err(BitError::OutputTooSmall);
        }
        let offset = self.position & 31;
        let aligned = value << (32 - width);
        self.word |= aligned >> offset;
        if offset + usize::from(width) >= 32 {
            let start = (self.position >> 5) * 4;
            self.output[start..start + 4].copy_from_slice(&self.word.to_be_bytes());
            self.word = if offset == 0 { 0 } else { aligned << (32 - offset) };
        }
        self.position = end;
        Ok(())
    }
}

#[test]
fn packet_words_match_byte_writer() {
    let mut reference = [0x55; 512];
    let mut candidate = reference;
    let mut bytes = BitWriter::new(&mut reference);
    let mut words = PacketWriter::new(&mut candidate);
    for width in (0..=32).chain((0..32).rev()).chain([3]) {
        for value in [0x12345678, u32::MAX, 0xabcdef01] {
            bytes.write(value, width).unwrap();
            words.write(value, width).unwrap();
        }
    }
    words.align(0).unwrap();
    bytes.align(0).unwrap();
    assert_eq!(words.finish().unwrap(), bytes.bytes_written());
    assert_eq!(candidate, reference);
}
