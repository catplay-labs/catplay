//! Allocation-free mono Opus decoding to 8, 12, 16, 24 or 48 kHz PCM.
//!
//! This combines SILK and CELT through their shared range coder, handles the
//! separately coded transition redundancy and combines hybrid high bands with
//! SILK. Packet framing supports the complete classical Opus duration range.
//! CELT periodic/noise concealment and SILK/hybrid concealment and forward
//! error correction follow the native fixed-point reference paths.

use crate::celt::codec::{CodecError, CodecScratch, MonoDecoder as CeltDecoder};
use crate::celt::tables::WINDOW;
use crate::fixed::{mul16_16, mul16_16_q15};
use crate::packet::{Bandwidth, Mode, Packet, PacketError};
use crate::range::{RangeDecoder, RangeError};
use crate::silk::{Decoder as SilkDecoder, SilkError};

pub const SAMPLE_RATE: u32 = 24000;
const MAX_F5: usize = 240;
const MAX_F10: usize = 480;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    UnsupportedSampleRate,
    UnsupportedChannels,
    UnsupportedDuration,
    OutputTooSmall,
    InvalidPacket,
    Packet(PacketError),
    Range(RangeError),
    Silk(SilkError),
    Celt(CodecError),
}
impl From<PacketError> for DecodeError {
    fn from(e: PacketError) -> Self {
        Self::Packet(e)
    }
}
impl From<RangeError> for DecodeError {
    fn from(e: RangeError) -> Self {
        Self::Range(e)
    }
}
impl From<SilkError> for DecodeError {
    fn from(e: SilkError) -> Self {
        Self::Silk(e)
    }
}
impl From<CodecError> for DecodeError {
    fn from(e: CodecError) -> Self {
        Self::Celt(e)
    }
}

/// Reusable work storage; it can be shared sequentially across decoder states.
pub struct DecoderScratch {
    celt: CodecScratch,
    transition: [i16; MAX_F5],
    redundant: [i16; MAX_F5],
    short_silk: [i16; MAX_F10],
}
impl DecoderScratch {
    pub const fn new() -> Self {
        Self {
            celt: CodecScratch::new(),
            transition: [0; MAX_F5],
            redundant: [0; MAX_F5],
            short_silk: [0; MAX_F10],
        }
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        // SAFETY: this scratch consists exclusively of integer/Complex integer
        // arrays and VqScratch integer/bool arrays. All fields accept all-zero
        // bits, and zero/false is exactly their new() value. No enum, reference,
        // pointer, or owned resource is present. Initialize the destination,
        // without materializing any nested scratch on the stack.
        unsafe {
            slot.as_mut_ptr().write_bytes(0, 1);
            slot.assume_init_mut()
        }
    }
}
impl Default for DecoderScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Mono Opus decoder with a configured classical API sample rate.
/// The packet TOC independently selects SILK, hybrid or CELT coding.
pub struct Decoder {
    sample_rate: u32,
    last_packet_duration: usize,
    silk: SilkDecoder,
    celt: CeltDecoder,
    // Packet metadata is published even when an empty payload runs PLC using
    // the previous synthesis mode and CELT end band.
    packet_mode: Option<Mode>,
    previous_mode: Option<Mode>,
    previous_redundancy: bool,
    packet_frame_samples: usize,
    bandwidth: Bandwidth,
    synthesis_bandwidth: Bandwidth,
    silk_rate: u32,
    final_range: u32,
}

/// Compatibility name whose `new()` and default initializer retain 24 kHz output.
pub type Decoder24k = Decoder;

impl Decoder {
    pub fn new() -> Self {
        Self::with_sample_rate(SAMPLE_RATE).expect("fixed supported rate")
    }
    pub fn with_sample_rate(sample_rate: u32) -> Result<Self, DecodeError> {
        validate_rate(sample_rate)?;
        Ok(Self {
            sample_rate,
            last_packet_duration: 0,
            silk: SilkDecoder::with_sample_rate(sample_rate)?,
            celt: CeltDecoder::new(sample_rate)?,
            packet_mode: None,
            previous_mode: None,
            previous_redundancy: false,
            packet_frame_samples: sample_rate as usize / 400,
            bandwidth: Bandwidth::Fullband,
            synthesis_bandwidth: Bandwidth::Fullband,
            silk_rate: 16000,
            final_range: 0,
        })
    }
    /// Initialize caller-owned storage at the compatibility 24 kHz rate.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        Self::init_in_place_with_sample_rate(slot, SAMPLE_RATE).expect("fixed supported rate")
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    /// Invalid rates are rejected before any field is written.
    pub fn init_in_place_with_sample_rate(slot: &mut core::mem::MaybeUninit<Self>, sample_rate: u32) -> Result<&mut Self, DecodeError> {
        validate_rate(sample_rate)?;
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).sample_rate).write(sample_rate);
            core::ptr::addr_of_mut!((*ptr).last_packet_duration).write(0);
            core::ptr::addr_of_mut!((*ptr).silk).write(SilkDecoder::with_sample_rate(sample_rate)?);
            core::ptr::addr_of_mut!((*ptr).celt).write(CeltDecoder::new(sample_rate)?);
            core::ptr::addr_of_mut!((*ptr).packet_mode).write(None);
            core::ptr::addr_of_mut!((*ptr).previous_mode).write(None);
            core::ptr::addr_of_mut!((*ptr).previous_redundancy).write(false);
            core::ptr::addr_of_mut!((*ptr).packet_frame_samples).write(sample_rate as usize / 400);
            core::ptr::addr_of_mut!((*ptr).bandwidth).write(Bandwidth::Fullband);
            core::ptr::addr_of_mut!((*ptr).synthesis_bandwidth).write(Bandwidth::Fullband);
            core::ptr::addr_of_mut!((*ptr).silk_rate).write(16000);
            core::ptr::addr_of_mut!((*ptr).final_range).write(0);
            Ok(slot.assume_init_mut())
        }
    }
    pub fn output_sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Samples produced by the most recent successful decode, PLC or FEC call.
    pub fn last_packet_duration(&self) -> usize {
        self.last_packet_duration
    }

    pub fn reset(&mut self) {
        *self = Self::with_sample_rate(self.sample_rate).expect("validated sample rate");
    }
    pub fn final_range(&self) -> u32 {
        self.final_range
    }
    pub fn previous_mode(&self) -> Option<Mode> {
        self.previous_mode
    }
    pub fn bandwidth(&self) -> Bandwidth {
        self.bandwidth
    }

    /// Decode a complete mono Opus packet. The caller provides enough output
    /// for [`Packet::samples`] at the configured rate, up to 120 ms.
    pub fn decode(&mut self, data: &[u8], pcm: &mut [i16], scratch: &mut DecoderScratch) -> Result<usize, DecodeError> {
        let packet = Packet::parse(data)?;
        if packet.channels() != 1 {
            return Err(DecodeError::UnsupportedChannels);
        }
        let total = packet.samples(self.sample_rate)?;
        if pcm.len() < total {
            return Err(DecodeError::OutputTooSmall);
        }
        let samples = packet.samples_per_frame(self.sample_rate)?;
        self.packet_frame_samples = samples;
        self.packet_mode = Some(packet.mode());
        self.bandwidth = packet.bandwidth();
        for (frame, output) in packet.frames().zip(pcm[..total].chunks_exact_mut(samples)) {
            self.decode_frame(frame, packet.mode(), packet.bandwidth(), samples, false, output, scratch)?;
        }
        self.last_packet_duration = total;
        Ok(total)
    }

    /// Recover a missing interval from the next packet's in-band FEC. Missing
    /// time preceding the recoverable packet is concealed first, as in Opus.
    pub fn decode_fec(
        &mut self,
        data: &[u8],
        missing_samples: usize,
        pcm: &mut [i16],
        scratch: &mut DecoderScratch,
    ) -> Result<usize, DecodeError> {
        validate_missing(missing_samples, pcm.len(), self.sample_rate)?;
        let packet = Packet::parse(data)?;
        if packet.channels() != 1 {
            return Err(DecodeError::UnsupportedChannels);
        }
        let frame_samples = packet.samples_per_frame(self.sample_rate)?;
        if missing_samples < frame_samples || packet.mode() == Mode::Celt || self.packet_mode == Some(Mode::Celt) {
            return self.conceal(missing_samples, pcm, scratch);
        }
        let prefix = missing_samples - frame_samples;
        if prefix != 0 {
            self.conceal(prefix, pcm, scratch)?;
        }
        self.packet_frame_samples = frame_samples;
        self.packet_mode = Some(packet.mode());
        self.bandwidth = packet.bandwidth();
        self.decode_frame(
            packet.frame(0).ok_or(DecodeError::InvalidPacket)?,
            packet.mode(),
            packet.bandwidth(),
            frame_samples,
            true,
            &mut pcm[prefix..missing_samples],
            scratch,
        )?;
        self.last_packet_duration = missing_samples;
        Ok(missing_samples)
    }

    /// Conceal a missing duration, in multiples of 2.5 ms, up to 120 ms.
    pub fn conceal(&mut self, samples: usize, pcm: &mut [i16], scratch: &mut DecoderScratch) -> Result<usize, DecodeError> {
        validate_missing(samples, pcm.len(), self.sample_rate)?;
        let f5 = self.sample_rate as usize / 200;
        let f10 = self.sample_rate as usize / 100;
        let f20 = self.sample_rate as usize / 50;
        let mut done = 0;
        while done < samples {
            // Even a null payload is limited to the last signalled Opus
            // frame duration. In particular 20 ms after a 10 ms packet uses
            // two SILK 10 ms calls, preserving its subframe/LPC history.
            let remaining = (samples - done).min(self.packet_frame_samples);
            let mode = if self.previous_redundancy {
                Some(Mode::Celt)
            } else {
                self.previous_mode
            };
            if mode.is_none() {
                pcm[done..samples].fill(0);
                self.final_range = 0;
                self.last_packet_duration = samples;
                return Ok(samples);
            }
            let count = if remaining >= f20 {
                f20
            } else if remaining > f10 {
                f10
            } else if mode != Some(Mode::Silk) && remaining > f5 && remaining < f10 {
                f5
            } else {
                remaining
            };
            self.conceal_frame(count, &mut pcm[done..done + count], &mut scratch.celt, &mut scratch.short_silk)?;
            done += count;
        }
        self.last_packet_duration = done;
        Ok(done)
    }

    fn conceal_frame(
        &mut self,
        samples: usize,
        pcm: &mut [i16],
        celt_scratch: &mut CodecScratch,
        short_silk: &mut [i16; MAX_F10],
    ) -> Result<(), DecodeError> {
        let f10 = self.sample_rate as usize / 100;
        let mode = if self.previous_redundancy {
            Some(Mode::Celt)
        } else {
            self.previous_mode
        };
        let Some(mode) = mode else {
            pcm[..samples].fill(0);
            self.final_range = 0;
            return Ok(());
        };
        if mode != Mode::Celt {
            let count = samples.max(f10);
            if samples < f10 {
                self.silk
                    .conceal(self.silk_rate, 10, &mut short_silk[..f10])?;
                pcm[..samples].copy_from_slice(&short_silk[..samples]);
            } else {
                self.silk
                    .conceal(self.silk_rate, (count * 1000 / self.sample_rate as usize) as u32, pcm)?;
            }
        }
        if mode != Mode::Silk {
            let lm = lm_from_samples(samples, self.sample_rate)?;
            self.celt.conceal(
                lm,
                if mode == Mode::Hybrid { 17 } else { 0 },
                band_end(self.synthesis_bandwidth),
                mode == Mode::Hybrid,
                pcm,
                celt_scratch,
            )?;
        }
        self.previous_mode = Some(mode);
        self.previous_redundancy = false;
        self.final_range = 0;
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "An explicit sample count avoids spilling the inlined SILK predictor on ARMv5TE"
    )]
    fn decode_frame(
        &mut self,
        payload: &[u8],
        mode: Mode,
        bandwidth: Bandwidth,
        samples: usize,
        fec: bool,
        pcm: &mut [i16],
        scratch: &mut DecoderScratch,
    ) -> Result<(), DecodeError> {
        let f2_5 = self.sample_rate as usize / 400;
        let f5 = self.sample_rate as usize / 200;
        let f20 = self.sample_rate as usize / 50;
        if payload.len() <= 1 {
            self.conceal(samples, pcm, scratch)?;
            return Ok(());
        }
        let mut range = RangeDecoder::new(payload)?;
        let old_mode = self.previous_mode;
        let old_redundancy = self.previous_redundancy;
        let mut transition = old_mode.is_some()
            && ((mode == Mode::Celt && old_mode != Some(Mode::Celt) && !old_redundancy)
                || (mode != Mode::Celt && old_mode == Some(Mode::Celt)));
        if transition && mode == Mode::Celt {
            let count = samples.min(f5);
            self.conceal_frame(count, &mut scratch.transition[..count], &mut scratch.celt, &mut scratch.short_silk)?;
        }
        if mode != Mode::Celt {
            if old_mode == Some(Mode::Celt) {
                self.silk.reset();
            }
            self.silk_rate = if mode == Mode::Hybrid {
                16000
            } else {
                match bandwidth {
                    Bandwidth::Narrowband => 8000,
                    Bandwidth::Mediumband => 12000,
                    Bandwidth::Wideband => 16000,
                    _ => return Err(DecodeError::InvalidPacket),
                }
            };
            let duration = (samples * 1000 / self.sample_rate as usize) as u32;
            if fec {
                self.silk
                    .decode_fec_payload(&mut range, self.silk_rate, duration, pcm)?;
            } else {
                self.silk
                    .decode_payload(&mut range, self.silk_rate, duration, pcm)?;
            }
        }
        let mut prefix_bytes = payload.len();
        let mut redundancy = false;
        let mut celt_to_silk = false;
        if !fec && mode != Mode::Celt && range.tell() + 17 + 20 * u32::from(mode == Mode::Hybrid) <= (payload.len() * 8) as u32 {
            redundancy = if mode == Mode::Hybrid { range.bit_logp(12)? } else { true };
            if redundancy {
                celt_to_silk = range.bit_logp(1)?;
                let bytes = if mode == Mode::Hybrid {
                    range.uint(256)? as usize + 2
                } else {
                    payload.len() - range.tell().div_ceil(8) as usize
                };
                prefix_bytes = payload
                    .len()
                    .checked_sub(bytes)
                    .ok_or(DecodeError::InvalidPacket)?;
                if prefix_bytes * 8 < range.tell() as usize {
                    return Err(DecodeError::InvalidPacket);
                }
                range.shrink_storage(prefix_bytes)?;
                transition = false;
            }
        }
        if transition && mode != Mode::Celt {
            let count = samples.min(f5);
            self.conceal_frame(count, &mut scratch.transition[..count], &mut scratch.celt, &mut scratch.short_silk)?;
        }
        let end = band_end(bandwidth);
        self.synthesis_bandwidth = bandwidth;
        let mut redundant_range = 0;
        if redundancy && celt_to_silk {
            self.celt
                .decode_frame(&payload[prefix_bytes..], 1, end, &mut scratch.redundant, &mut scratch.celt)?;
            redundant_range = self.celt.final_range();
        }
        if mode != Mode::Silk {
            if old_mode.is_some() && old_mode != Some(mode) && !old_redundancy {
                self.celt.reset();
            }
            let lm = lm_from_samples(samples.min(f20), self.sample_rate)?;
            let start = if mode == Mode::Hybrid { 17 } else { 0 };
            if fec {
                self.celt
                    .conceal(lm, start, end, mode == Mode::Hybrid, pcm, &mut scratch.celt)?;
            } else {
                self.celt
                    .decode_with_range(&mut range, lm, start, end, mode == Mode::Hybrid, pcm, &mut scratch.celt)?;
            }
            self.final_range = self.celt.final_range();
        } else {
            if old_mode == Some(Mode::Hybrid) && !(redundancy && celt_to_silk && old_redundancy) {
                let mut silent = RangeDecoder::new(&[0xff, 0xff])?;
                self.celt
                    .decode_with_range(&mut silent, 0, 0, end, true, pcm, &mut scratch.celt)?;
            }
            self.final_range = range.snapshot().rng;
        }
        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt
                .decode_frame(&payload[prefix_bytes..], 1, end, &mut scratch.redundant, &mut scratch.celt)?;
            redundant_range = self.celt.final_range();
            let start = samples - f2_5;
            for i in 0..f2_5 {
                pcm[start + i] = fade(pcm[start + i], scratch.redundant[f2_5 + i], i, self.sample_rate);
            }
        }
        if redundancy && celt_to_silk && (old_mode != Some(Mode::Silk) || old_redundancy) {
            pcm[..f2_5].copy_from_slice(&scratch.redundant[..f2_5]);
            for i in 0..f2_5 {
                pcm[f2_5 + i] = fade(scratch.redundant[f2_5 + i], pcm[f2_5 + i], i, self.sample_rate);
            }
        }
        if transition {
            if samples >= f5 {
                pcm[..f2_5].copy_from_slice(&scratch.transition[..f2_5]);
                for i in 0..f2_5 {
                    pcm[f2_5 + i] = fade(scratch.transition[f2_5 + i], pcm[f2_5 + i], i, self.sample_rate);
                }
            } else {
                #[expect(
                    clippy::needless_range_loop,
                    reason = "Indexing the fade avoids spills in the inlined ARMv7 SILK path"
                )]
                for i in 0..f2_5 {
                    pcm[i] = fade(scratch.transition[i], pcm[i], i, self.sample_rate);
                }
            }
        }
        if prefix_bytes <= 1 {
            self.final_range = 0;
        } else {
            self.final_range ^= redundant_range;
        }
        self.previous_mode = Some(mode);
        self.previous_redundancy = redundancy && !celt_to_silk;
        Ok(())
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_rate(sample_rate: u32) -> Result<(), DecodeError> {
    if matches!(sample_rate, 8000 | 12000 | 16000 | 24000 | 48000) {
        Ok(())
    } else {
        Err(DecodeError::UnsupportedSampleRate)
    }
}
fn validate_missing(samples: usize, capacity: usize, sample_rate: u32) -> Result<(), DecodeError> {
    if samples == 0 || samples > sample_rate as usize * 120 / 1000 || !samples.is_multiple_of(sample_rate as usize / 400) {
        return Err(DecodeError::UnsupportedDuration);
    }
    if capacity < samples {
        return Err(DecodeError::OutputTooSmall);
    }
    Ok(())
}
fn lm_from_samples(samples: usize, sample_rate: u32) -> Result<u8, DecodeError> {
    for lm in 0..=3 {
        if samples == (sample_rate as usize / 400) << lm {
            return Ok(lm);
        }
    }
    Err(DecodeError::UnsupportedDuration)
}
fn band_end(bandwidth: Bandwidth) -> usize {
    match bandwidth {
        Bandwidth::Narrowband => 13,
        Bandwidth::Mediumband | Bandwidth::Wideband => 17,
        Bandwidth::Superwideband => 19,
        Bandwidth::Fullband => 21,
    }
}
fn fade(first: i16, second: i16, index: usize, sample_rate: u32) -> i16 {
    let window = WINDOW[index * (48000 / sample_rate) as usize];
    let weight = mul16_16_q15(window, window) as i16;
    (mul16_16(weight, second).wrapping_add(mul16_16(i16::MAX - weight, first)) >> 15) as i16
}
