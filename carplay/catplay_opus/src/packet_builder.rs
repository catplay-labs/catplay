//! Assemble classical single-stream Opus frames without allocation.
//!
//! Frames are borrowed until writing into caller-owned output. The compact
//! framing matches libopus codes 0..3, including 80 ms made from four 20 ms
//! frames. Extension-bearing padding is not silently discarded: ordinary
//! `push_packet` rejects it, while `push_packet_discard_padding` makes that
//! choice explicit. This is a frame assembler, not an extension-preserving
//! replacement for the newer libopus repacketizer extension API.

use crate::packet::{MAX_FRAME_BYTES, MAX_FRAMES, Packet, Toc};
use core::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketBuildError {
    InvalidPacket,
    IncompatibleToc,
    TooManyFrames,
    DurationTooLong,
    FrameTooLong,
    Empty,
    InvalidRange,
    OutputTooSmall,
    ExtensionsUnsupported,
}

#[derive(Clone, Debug)]
pub struct PacketBuilder<'a> {
    frames: [&'a [u8]; MAX_FRAMES],
    count: usize,
    toc: Option<Toc>,
}

impl Default for PacketBuilder<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> PacketBuilder<'a> {
    pub const fn new() -> Self {
        Self {
            frames: [&[]; MAX_FRAMES],
            count: 0,
            toc: None,
        }
    }

    pub fn clear(&mut self) {
        self.frames.fill(&[]);
        self.count = 0;
        self.toc = None;
    }

    pub fn frame_count(&self) -> usize {
        self.count
    }
    pub fn toc(&self) -> Option<Toc> {
        self.toc
    }
    pub fn frames(&self) -> &[&'a [u8]] {
        &self.frames[..self.count]
    }

    /// Append one compressed frame; low framing bits of `toc` are ignored.
    /// All frames must have the same configuration, channels and duration.
    pub fn push_frame(&mut self, toc: Toc, frame: &'a [u8]) -> Result<(), PacketBuildError> {
        if frame.len() > MAX_FRAME_BYTES {
            return Err(PacketBuildError::FrameTooLong);
        }
        self.check_append(toc, 1)?;
        self.frames[self.count] = frame;
        self.count += 1;
        self.toc = Some(Toc::new(toc.byte() & !3));
        Ok(())
    }

    /// Append all frames from a validated packet. Pure 0/1 padding is ignored;
    /// other padding could carry Opus extensions and is rejected explicitly.
    /// Failed validation leaves this builder unchanged.
    pub fn push_packet(&mut self, bytes: &'a [u8]) -> Result<(), PacketBuildError> {
        let packet = Packet::parse(bytes).map_err(|_| PacketBuildError::InvalidPacket)?;
        if packet.padding().iter().any(|&value| value > 1) {
            return Err(PacketBuildError::ExtensionsUnsupported);
        }
        self.append_packet(&packet)
    }

    /// Append frames while explicitly dropping all padding and extensions.
    pub fn push_packet_discard_padding(&mut self, bytes: &'a [u8]) -> Result<(), PacketBuildError> {
        let packet = Packet::parse(bytes).map_err(|_| PacketBuildError::InvalidPacket)?;
        self.append_packet(&packet)
    }

    /// Required size of compact output using the shortest applicable framing.
    pub fn packet_len(&self) -> Result<usize, PacketBuildError> {
        self.packet_len_range(0..self.count)
    }

    pub fn packet_len_range(&self, range: Range<usize>) -> Result<usize, PacketBuildError> {
        self.check_range(&range)?;
        Ok(self.plan(range, None)?.length)
    }

    /// Write every frame compactly. Bytes past the returned length are untouched.
    pub fn write(&self, output: &mut [u8]) -> Result<usize, PacketBuildError> {
        self.write_range(0..self.count, output)
    }

    pub fn write_range(&self, range: Range<usize>, output: &mut [u8]) -> Result<usize, PacketBuildError> {
        let plan = self.plan(range, None)?;
        self.write_plan(plan, output)
    }

    /// Write exactly `length` bytes, adding zero-filled Opus padding when needed.
    pub fn write_padded(&self, output: &mut [u8], length: usize) -> Result<usize, PacketBuildError> {
        self.write_range_padded(0..self.count, output, length)
    }

    pub fn write_range_padded(&self, range: Range<usize>, output: &mut [u8], length: usize) -> Result<usize, PacketBuildError> {
        let plan = self.plan(range, Some(length))?;
        self.write_plan(plan, output)
    }

    fn check_append(&self, toc: Toc, added: usize) -> Result<(), PacketBuildError> {
        if let Some(current) = self.toc
            && current.byte() & !3 != toc.byte() & !3
        {
            return Err(PacketBuildError::IncompatibleToc);
        }
        if added > MAX_FRAMES - self.count {
            return Err(PacketBuildError::TooManyFrames);
        }
        if toc.frame_duration_us() as usize * (self.count + added) > 120_000 {
            return Err(PacketBuildError::DurationTooLong);
        }
        Ok(())
    }

    fn append_packet(&mut self, packet: &Packet<'a>) -> Result<(), PacketBuildError> {
        self.check_append(packet.toc(), packet.frame_count())?;
        for frame in packet.frames() {
            self.frames[self.count] = frame;
            self.count += 1;
        }
        self.toc = Some(Toc::new(packet.toc().byte() & !3));
        Ok(())
    }

    fn check_range(&self, range: &Range<usize>) -> Result<(), PacketBuildError> {
        if self.count == 0 {
            return Err(PacketBuildError::Empty);
        }
        if range.start >= range.end || range.end > self.count {
            return Err(PacketBuildError::InvalidRange);
        }
        Ok(())
    }

    fn plan(&self, range: Range<usize>, padded: Option<usize>) -> Result<Plan, PacketBuildError> {
        self.check_range(&range)?;
        let frames = &self.frames[range.clone()];
        let count = frames.len();
        let payload = frames.iter().map(|frame| frame.len()).sum::<usize>();
        let vbr = frames[1..]
            .iter()
            .any(|frame| frame.len() != frames[0].len());
        let compact_code = match count {
            1 => 0,
            2 if !vbr => 1,
            2 => 2,
            _ => 3,
        };
        let size_fields = frames[..count - 1]
            .iter()
            .map(|frame| encoded_size_len(frame.len()))
            .sum::<usize>();
        let compact = payload
            + match compact_code {
                0 | 1 => 1,
                2 => 1 + size_fields,
                _ => 2 + if vbr { size_fields } else { 0 },
            };
        let length = padded.unwrap_or(compact);
        if length < compact {
            return Err(PacketBuildError::OutputTooSmall);
        }
        let code = if length > compact { 3 } else { compact_code };
        let base = if code == 3 {
            payload + 2 + if vbr { size_fields } else { 0 }
        } else {
            compact
        };
        // Moving codes 0/1/2 to code 3 adds exactly one header byte, and only
        // happens when at least one extra byte was requested.
        let padding_amount = length - base;
        Ok(Plan {
            start: range.start,
            end: range.end,
            code,
            vbr,
            length,
            padding_amount,
        })
    }

    fn write_plan(&self, plan: Plan, output: &mut [u8]) -> Result<usize, PacketBuildError> {
        if output.len() < plan.length {
            return Err(PacketBuildError::OutputTooSmall);
        }
        let frames = &self.frames[plan.start..plan.end];
        let count = frames.len();
        // A valid range implies a TOC exists; no input/output aliasing is
        // possible through this safe API while the frame borrows are alive.
        output[0] = self.toc.expect("nonempty builder").byte() | plan.code;
        let mut cursor = 1;
        match plan.code {
            2 => write_size(frames[0].len(), output, &mut cursor),
            3 => {
                output[cursor] = count as u8 | if plan.vbr { 0x80 } else { 0 };
                cursor += 1;
                if plan.padding_amount != 0 {
                    output[1] |= 0x40;
                    let continuations = (plan.padding_amount - 1) / 255;
                    output[cursor..cursor + continuations].fill(255);
                    cursor += continuations;
                    output[cursor] = (plan.padding_amount - 255 * continuations - 1) as u8;
                    cursor += 1;
                }
                if plan.vbr {
                    for frame in &frames[..count - 1] {
                        write_size(frame.len(), output, &mut cursor);
                    }
                }
            }
            _ => {}
        }
        for frame in frames {
            output[cursor..cursor + frame.len()].copy_from_slice(frame);
            cursor += frame.len();
        }
        output[cursor..plan.length].fill(0);
        Ok(plan.length)
    }
}

struct Plan {
    start: usize,
    end: usize,
    code: u8,
    vbr: bool,
    length: usize,
    padding_amount: usize,
}

fn encoded_size_len(length: usize) -> usize {
    1 + usize::from(length >= 252)
}

fn write_size(length: usize, output: &mut [u8], cursor: &mut usize) {
    if length < 252 {
        output[*cursor] = length as u8;
        *cursor += 1;
    } else {
        let first = 252 + (length & 3);
        output[*cursor] = first as u8;
        output[*cursor + 1] = ((length - first) >> 2) as u8;
        *cursor += 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_twenty_ms_frames_form_eighty_ms_at_24khz() {
        let mut builder = PacketBuilder::new();
        let frames = [[0x11, 0x22], [0x33, 0x44], [0x55, 0x66], [0x77, 0x88]];
        for frame in &frames {
            builder.push_frame(Toc::new(0x78), frame).unwrap();
        }
        let mut bytes = [0; 20];
        let length = builder.write(&mut bytes).unwrap();
        let packet = Packet::parse(&bytes[..length]).unwrap();
        assert_eq!(packet.frame_count(), 4);
        assert_eq!(packet.samples(24_000), Ok(1920));
        assert_eq!(packet.frame(3), Some(frames[3].as_slice()));
    }

    #[test]
    fn invalid_append_and_output_leave_state_and_destination_unchanged() {
        let mut builder = PacketBuilder::new();
        builder.push_frame(Toc::new(0x18), &[1, 2]).unwrap();
        assert_eq!(builder.push_frame(Toc::new(0x10), &[3]), Err(PacketBuildError::IncompatibleToc));
        builder.push_frame(Toc::new(0x18), &[3]).unwrap();
        assert_eq!(builder.push_frame(Toc::new(0x18), &[]), Err(PacketBuildError::DurationTooLong));
        assert_eq!(builder.frame_count(), 2);
        let mut short = [0xaa; 2];
        assert_eq!(builder.write(&mut short), Err(PacketBuildError::OutputTooSmall));
        assert_eq!(short, [0xaa; 2]);
        assert_eq!(builder.write_range(2..2, &mut short), Err(PacketBuildError::InvalidRange));
        assert_eq!(short, [0xaa; 2]);
    }

    #[test]
    fn extension_discard_is_explicit() {
        // Code3, one CBR frame, 2 padding bytes with extension-like content.
        let bytes = [0x83, 0x41, 2, 0x99, 0x80, 0x55];
        let mut builder = PacketBuilder::new();
        assert_eq!(builder.push_packet(&bytes), Err(PacketBuildError::ExtensionsUnsupported));
        assert_eq!(builder.frame_count(), 0);
        builder.push_packet_discard_padding(&bytes).unwrap();
        let mut compact = [0; 2];
        assert_eq!(builder.write(&mut compact), Ok(2));
        assert_eq!(compact, [0x80, 0x99]);
    }
}
