//! Bounded, borrowed, most-significant-bit first AAC bit reading.

use crate::bitwriter::BitError;

#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    input: &'a [u8],
    position: usize,
    length: usize,
}
impl<'a> BitReader<'a> {
    pub fn new(input: &'a [u8]) -> Self {
        Self {
            input,
            position: 0,
            length: input.len().saturating_mul(8),
        }
    }
    pub fn with_bits(input: &'a [u8], length: usize) -> Result<Self, BitError> {
        if length > input.len().saturating_mul(8) {
            return Err(BitError::InvalidLength);
        }
        Ok(Self {
            input,
            position: 0,
            length,
        })
    }
    pub fn position(&self) -> usize {
        self.position
    }
    pub fn remaining_bits(&self) -> usize {
        self.length - self.position
    }
    pub fn read(&mut self, width: u8) -> Result<u32, BitError> {
        if width > 32 {
            return Err(BitError::InvalidWidth);
        }
        if usize::from(width) > self.remaining_bits() {
            return Err(BitError::InputTooShort);
        }
        let mut left = width;
        let mut value = 0_u32;
        while left > 0 {
            let offset = (self.position & 7) as u8;
            let take = left.min(8 - offset);
            let mask = ((1_u16 << take) - 1) as u8;
            let bits = (self.input[self.position / 8] >> (8 - offset - take)) & mask;
            value = (value << take) | u32::from(bits);
            self.position += usize::from(take);
            left -= take;
        }
        Ok(value)
    }
    pub fn bit(&mut self) -> Result<bool, BitError> {
        Ok(self.read(1)? != 0)
    }
    /// A complete eight-bit Huffman prefix, without consuming padding.
    #[inline]
    pub(crate) fn prefix8(&self) -> Option<u8> {
        if self.remaining_bits() < 8 {
            return None;
        }
        let byte = self.position / 8;
        let offset = self.position & 7;
        let high = self.input[byte];
        Some(if offset == 0 {
            high
        } else {
            (high << offset) | (self.input[byte + 1] >> (8 - offset))
        })
    }

    pub fn peek(&self, width: u8) -> Result<u32, BitError> {
        self.clone().read(width)
    }
    pub fn read_signed(&mut self, width: u8) -> Result<i32, BitError> {
        let value = self.read(width)?;
        Ok(if width == 0 {
            0
        } else {
            (value << (32 - width)) as i32 >> (32 - width)
        })
    }
    pub fn skip(&mut self, bits: usize) -> Result<(), BitError> {
        if bits > self.remaining_bits() {
            return Err(BitError::InputTooShort);
        }
        self.position += bits;
        Ok(())
    }
    pub fn align(&mut self, anchor: usize) -> Result<(), BitError> {
        let relative = self
            .position
            .checked_sub(anchor)
            .ok_or(BitError::InvalidLength)?;
        self.skip((8 - (relative & 7)) & 7)
    }
}
