//! Fixed-point AAC-LC and AAC-ELD decoding of raw access units.
//!
//! Mono/stereo, LC long/short window switching, pulse coding, TNS, PNS,
//! mid/side and intensity stereo are decoded natively. SBR, MPEG Surround,
//! prediction, gain control and error-resilient spectral coding are rejected.
//! Caller-owned scratch contains the spectra and intermediate PCM; persistent
//! state consists only of filter-bank overlap and noise-generator seeds.

use crate::bitreader::BitReader;
use crate::bitwriter::BitError;
use crate::config::{Config, ConfigError, Profile};
use crate::decoder_tables::*;
use crate::fixed::{f_mult, f_mult_div2, scale_value};
use crate::huffman::{self, HuffmanError};
use crate::transform::{EldSynthesis, LcSynthesis, TransformError, WindowSequence, WindowShape};
use crate::transport::{self, TransportError};

const MAX_FRAME: usize = 1024;
const SIDE_BANDS: usize = 128;
const MAX_TNS_ORDER: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    Config(ConfigError),
    Bits(BitError),
    Huffman(HuffmanError),
    Transform(TransformError),
    Transport(TransportError),
    BufferTooSmall,
    InvalidData,
    InvalidBand,
    InvalidScaleFactor,
    InvalidTns,
    UnsupportedElement,
    UnsupportedPrediction,
    UnsupportedGainControl,
    UnsupportedExtension,
    ConfigurationChanged,
}
impl From<ConfigError> for DecodeError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}
impl From<BitError> for DecodeError {
    fn from(e: BitError) -> Self {
        Self::Bits(e)
    }
}
impl From<HuffmanError> for DecodeError {
    fn from(e: HuffmanError) -> Self {
        Self::Huffman(e)
    }
}
impl From<TransformError> for DecodeError {
    fn from(e: TransformError) -> Self {
        Self::Transform(e)
    }
}
impl From<TransportError> for DecodeError {
    fn from(e: TransportError) -> Self {
        Self::Transport(e)
    }
}

#[derive(Clone, Copy)]
struct Ics {
    sequence: WindowSequence,
    shape: WindowShape,
    max_bands: usize,
    groups: usize,
    group_lengths: [usize; 8],
}
impl Ics {
    const fn new() -> Self {
        Self {
            sequence: WindowSequence::Long,
            shape: WindowShape::Sine,
            max_bands: 0,
            groups: 1,
            group_lengths: [1, 0, 0, 0, 0, 0, 0, 0],
        }
    }
    fn short(self) -> bool {
        self.sequence == WindowSequence::Short
    }
    fn windows(self) -> usize {
        if self.short() { 8 } else { 1 }
    }
}
#[derive(Clone, Copy)]
struct TnsFilter {
    start: usize,
    stop: usize,
    order: usize,
    reverse: bool,
    resolution: u8,
    coefficients: [i8; MAX_TNS_ORDER],
}
impl TnsFilter {
    const fn new() -> Self {
        Self {
            start: 0,
            stop: 0,
            order: 0,
            reverse: false,
            resolution: 0,
            coefficients: [0; MAX_TNS_ORDER],
        }
    }
}
#[derive(Clone, Copy)]
struct Tns {
    counts: [usize; 8],
    filters: [[TnsFilter; 3]; 8],
    gain: i32,
}
impl Tns {
    const fn new() -> Self {
        Self {
            counts: [0; 8],
            filters: [[TnsFilter::new(); 3]; 8],
            gain: 0,
        }
    }
}

struct ChannelFrame {
    ics: Ics,
    books: [u8; SIDE_BANDS],
    factors: [i16; SIDE_BANDS],
    band_scales: [i16; SIDE_BANDS],
    exponents: [i32; 8],
    spectrum: [i32; MAX_FRAME],
    tns: Tns,
}
impl ChannelFrame {
    const fn new() -> Self {
        Self {
            ics: Ics::new(),
            books: [0; SIDE_BANDS],
            factors: [0; SIDE_BANDS],
            band_scales: [0; SIDE_BANDS],
            exponents: [0; 8],
            spectrum: [0; MAX_FRAME],
            tns: Tns::new(),
        }
    }
    fn reset(&mut self) {
        self.ics = Ics::new();
        self.books.fill(0);
        self.factors.fill(0);
        self.band_scales.fill(0);
        self.exponents.fill(0);
        self.spectrum.fill(0);
        self.tns = Tns::new();
    }
}

/// Coding tools observed in the last successfully parsed frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameInfo {
    pub consumed_bits: usize,
    pub short_channels: u8,
    pub tns_filters: u8,
    pub noise_bands: u16,
    pub intensity_bands: u16,
    pub mid_side_bands: u16,
    pub pulse_channels: u8,
}

/// Fixed work area reusable between independent decoder streams.
pub struct DecoderScratch {
    channels: [ChannelFrame; 2],
    quantized: [i16; MAX_FRAME],
    pcm: [i32; MAX_FRAME],
    ms: [u8; 64],
    correlation: [u8; SIDE_BANDS],
    noise_seeds: [u32; SIDE_BANDS],
    common_window: bool,
    paired: bool,
    mask_present: u8,
    info: FrameInfo,
}
impl DecoderScratch {
    pub const fn new() -> Self {
        Self {
            channels: [ChannelFrame::new(), ChannelFrame::new()],
            quantized: [0; MAX_FRAME],
            pcm: [0; MAX_FRAME],
            ms: [0; 64],
            correlation: [0; SIDE_BANDS],
            noise_seeds: [0; SIDE_BANDS],
            common_window: false,
            paired: false,
            mask_present: 0,
            info: FrameInfo {
                consumed_bits: 0,
                short_channels: 0,
                tns_filters: 0,
                noise_bands: 0,
                intensity_bands: 0,
                mid_side_bands: 0,
                pulse_channels: 0,
            },
        }
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).channels).write([ChannelFrame::new(), ChannelFrame::new()]);
            core::ptr::addr_of_mut!((*ptr).quantized).write([0; MAX_FRAME]);
            core::ptr::addr_of_mut!((*ptr).pcm).write([0; MAX_FRAME]);
            core::ptr::addr_of_mut!((*ptr).ms).write([0; 64]);
            core::ptr::addr_of_mut!((*ptr).correlation).write([0; SIDE_BANDS]);
            core::ptr::addr_of_mut!((*ptr).noise_seeds).write([0; SIDE_BANDS]);
            core::ptr::addr_of_mut!((*ptr).common_window).write(false);
            core::ptr::addr_of_mut!((*ptr).paired).write(false);
            core::ptr::addr_of_mut!((*ptr).mask_present).write(0);
            core::ptr::addr_of_mut!((*ptr).info).write(FrameInfo {
                consumed_bits: 0,
                short_channels: 0,
                tns_filters: 0,
                noise_bands: 0,
                intensity_bands: 0,
                mid_side_bands: 0,
                pulse_channels: 0,
            });
            slot.assume_init_mut()
        }
    }

    fn reset(&mut self) {
        for channel in &mut self.channels {
            channel.reset();
        }
        self.ms.fill(0);
        self.correlation.fill(0);
        self.common_window = false;
        self.paired = false;
        self.mask_present = 0;
        self.info = FrameInfo::default();
    }
}
impl Default for DecoderScratch {
    fn default() -> Self {
        Self::new()
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "The decoder owns both channels of filter history without a heap allocator"
)]
enum Synthesis {
    Lc([LcSynthesis; 2]),
    Eld([EldSynthesis; 2]),
}

impl Synthesis {
    fn new(config: Config) -> Result<Self, TransformError> {
        Ok(match config.profile {
            Profile::Lc => Self::Lc([LcSynthesis::new(config.frame_length)?, LcSynthesis::new(config.frame_length)?]),
            Profile::Eld => Self::Eld([EldSynthesis::new(config.frame_length)?, EldSynthesis::new(config.frame_length)?]),
        })
    }
}

/// Stateful decoder. Output is interleaved signed PCM16; return values count
/// scalar samples (frame length multiplied by channel count).
pub struct Decoder {
    config: Config,
    synthesis: Synthesis,
    noise_seed: [u32; 2],
    last_info: FrameInfo,
}
impl Decoder {
    pub fn new(config: Config) -> Result<Self, DecodeError> {
        let config = config.validate()?;
        let synthesis = Synthesis::new(config)?;
        Ok(Self {
            config,
            synthesis,
            noise_seed: [0; 2],
            last_info: FrameInfo::default(),
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>, config: Config) -> Result<&mut Self, DecodeError> {
        let config = config.validate()?;
        let synthesis = Synthesis::new(config)?;

        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).config).write(config);
            core::ptr::addr_of_mut!((*ptr).synthesis).write(synthesis);
            core::ptr::addr_of_mut!((*ptr).noise_seed).write([0; 2]);
            core::ptr::addr_of_mut!((*ptr).last_info).write(FrameInfo::default());
            Ok(slot.assume_init_mut())
        }
    }

    pub fn from_asc(asc: &[u8]) -> Result<Self, DecodeError> {
        Self::new(transport::read_asc(&mut BitReader::new(asc))?)
    }
    pub fn config(&self) -> Config {
        self.config
    }
    pub fn last_frame_info(&self) -> FrameInfo {
        self.last_info
    }
    pub fn reset(&mut self) {
        *self = Self::new(self.config).expect("validated configuration");
    }
    /// Parse and validate the access unit before changing persistent synthesis
    /// state. Scratch may be changed on a malformed or truncated input.
    pub fn decode(&mut self, raw: &[u8], output: &mut [i16], scratch: &mut DecoderScratch) -> Result<usize, DecodeError> {
        self.decode_reader(&mut BitReader::new(raw), output, scratch)
    }
    /// Decode from an already bounded bit reader, including an unaligned LATM
    /// payload, without copying its bytes.
    pub fn decode_reader(
        &mut self,
        reader: &mut BitReader<'_>,
        output: &mut [i16],
        scratch: &mut DecoderScratch,
    ) -> Result<usize, DecodeError> {
        if output.len() < self.config.samples_per_frame() {
            return Err(DecodeError::BufferTooSmall);
        }
        parse_frame(reader, self.config, scratch)?;
        for channel in &mut scratch.channels[..self.config.channels as usize] {
            inverse_quantize(channel, self.config)?;
        }
        if scratch.paired && scratch.common_window {
            joint_stereo(scratch, self.config)?;
        }
        for channel in &mut scratch.channels[..self.config.channels as usize] {
            scale_spectrum(channel, self.config)?;
        }
        let mut seeds = self.noise_seed;
        let length = self.config.frame_length;
        let count = self.config.channels as usize;
        for ch in 0..count {
            let seed_index = if scratch.paired { 0 } else { ch };
            let frame = &mut scratch.channels[ch];
            apply_noise(
                frame,
                self.config,
                ch,
                &scratch.correlation,
                &mut seeds[seed_index],
                &mut scratch.noise_seeds,
            )?;
            apply_tns(frame, self.config)?;
            let output_shift = match &mut self.synthesis {
                Synthesis::Lc(state) => {
                    state[ch].synthesize(
                        &mut frame.spectrum[..length],
                        &frame.exponents[..frame.ics.windows()],
                        frame.ics.sequence,
                        frame.ics.shape,
                        &mut scratch.pcm[..length],
                    )?;
                    14
                }
                Synthesis::Eld(state) => {
                    state[ch].synthesize(&mut frame.spectrum[..length], frame.exponents[0], &mut scratch.pcm[..length])?;
                    13
                }
            };
            for i in 0..length {
                output[i * count + ch] =
                    ((scratch.pcm[i] as i64 + (1i64 << (output_shift - 1))) >> output_shift).clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            }
        }
        self.noise_seed = seeds;
        self.last_info = scratch.info;
        Ok(self.config.samples_per_frame())
    }
    /// Decode one ADTS frame and return (samples written, bytes consumed).
    pub fn decode_adts(&mut self, data: &[u8], output: &mut [i16], scratch: &mut DecoderScratch) -> Result<(usize, usize), DecodeError> {
        let frame = transport::parse_adts(data)?;
        if frame.config != self.config {
            return Err(DecodeError::ConfigurationChanged);
        }
        Ok((self.decode(frame.payload, output, scratch)?, frame.frame_bytes))
    }
    /// Decode one LATM AudioMuxElement or LOAS frame, using the current
    /// configuration when useSameStreamMux is set.
    pub fn decode_latm(
        &mut self,
        data: &[u8],
        loas: bool,
        output: &mut [i16],
        scratch: &mut DecoderScratch,
    ) -> Result<(usize, usize), DecodeError> {
        let mut frame = transport::parse_latm(data, Some(self.config), loas)?;
        if frame.config != self.config {
            return Err(DecodeError::ConfigurationChanged);
        }
        Ok((self.decode_reader(&mut frame.payload, output, scratch)?, frame.frame_bytes))
    }
}

fn read_ics(reader: &mut BitReader<'_>, config: Config) -> Result<Ics, DecodeError> {
    let mut ics = Ics::new();
    if config.profile == Profile::Lc {
        reader.skip(1)?;
        ics.sequence = match reader.read(2)? {
            0 => WindowSequence::Long,
            1 => WindowSequence::Start,
            2 => WindowSequence::Short,
            _ => WindowSequence::Stop,
        };
        ics.shape = if reader.bit()? { WindowShape::Kbd } else { WindowShape::Sine };
    }
    ics.max_bands = reader.read(if ics.short() { 4 } else { 6 })? as usize;
    let bands = band_offsets(config, ics.short()).ok_or(DecodeError::InvalidBand)?;
    if ics.max_bands >= bands.len() {
        return Err(DecodeError::InvalidBand);
    }
    if ics.short() {
        let grouping = reader.read(7)?;
        ics.groups = 1;
        ics.group_lengths = [0; 8];
        ics.group_lengths[0] = 1;
        for bit in (0..7).rev() {
            if grouping & (1 << bit) == 0 {
                ics.groups += 1;
            }
            ics.group_lengths[ics.groups - 1] += 1;
        }
    } else if config.profile == Profile::Lc && reader.bit()? {
        return Err(DecodeError::UnsupportedPrediction);
    }
    Ok(ics)
}
fn read_ms(reader: &mut BitReader<'_>, scratch: &mut DecoderScratch, ics: Ics) -> Result<(), DecodeError> {
    scratch.mask_present = reader.read(2)? as u8;
    match scratch.mask_present {
        0 => {}
        1 => {
            for group in 0..ics.groups {
                for band in 0..ics.max_bands {
                    if reader.bit()? {
                        scratch.ms[band] |= 1 << group;
                    }
                }
            }
        }
        2 => scratch.ms[..ics.max_bands].fill(255),
        _ => return Err(DecodeError::InvalidData),
    }
    Ok(())
}
fn read_sections(reader: &mut BitReader<'_>, frame: &mut ChannelFrame, common: bool) -> Result<(), DecodeError> {
    let width = if frame.ics.short() { 3 } else { 5 };
    let escape = (1usize << width) - 1;
    for group in 0..frame.ics.groups {
        let mut band = 0;
        while band < frame.ics.max_bands {
            let book = reader.read(4)? as u8;
            if book == 12 || (!common && book >= 14) {
                return Err(DecodeError::InvalidData);
            }
            let mut length = 0;
            loop {
                let piece = reader.read(width)? as usize;
                length += piece;
                if length > frame.ics.max_bands - band {
                    return Err(DecodeError::InvalidBand);
                }
                if piece != escape {
                    break;
                }
            }
            if length == 0 {
                return Err(DecodeError::InvalidBand);
            }
            frame.books[group * 16 + band..group * 16 + band + length].fill(book);
            band += length;
        }
    }
    Ok(())
}
fn read_scalefactors(reader: &mut BitReader<'_>, frame: &mut ChannelFrame, gain: i32, info: &mut FrameInfo) -> Result<(), DecodeError> {
    let (mut factor, mut intensity, mut noise) = (gain, 0, gain - 90);
    let mut first_noise = true;
    for group in 0..frame.ics.groups {
        for band in 0..frame.ics.max_bands {
            let index = group * 16 + band;
            let value = match frame.books[index] {
                0 => 0,
                13 => {
                    noise += if first_noise {
                        first_noise = false;
                        reader.read(9)? as i32 - 256
                    } else {
                        huffman::read_scalefactor_delta(reader)?
                    };
                    info.noise_bands += 1;
                    noise
                }
                14 | 15 => {
                    intensity += huffman::read_scalefactor_delta(reader)?;
                    info.intensity_bands += 1;
                    intensity - 100
                }
                _ => {
                    factor += huffman::read_scalefactor_delta(reader)?;
                    factor - 100
                }
            };
            if !(-8192..=8191).contains(&value) {
                return Err(DecodeError::InvalidScaleFactor);
            }
            frame.factors[index] = value as i16;
        }
    }
    Ok(())
}
fn read_tns(reader: &mut BitReader<'_>, frame: &mut ChannelFrame, total_bands: usize, info: &mut FrameInfo) -> Result<(), DecodeError> {
    if !reader.bit()? {
        return Ok(());
    }
    let short = frame.ics.short();
    for window in 0..frame.ics.windows() {
        let count = reader.read(if short { 1 } else { 2 })? as usize;
        frame.tns.counts[window] = count;
        info.tns_filters += count as u8;
        if count == 0 {
            continue;
        }
        let resolution = reader.read(1)? as u8 + 3;
        let mut next = total_bands;
        for index in 0..count {
            let length = (reader.read(if short { 4 } else { 6 })? as usize).min(next);
            let filter = &mut frame.tns.filters[window][index];
            filter.start = next - length;
            filter.stop = next;
            next -= length;
            filter.order = reader.read(if short { 3 } else { 5 })? as usize;
            if filter.order > MAX_TNS_ORDER {
                return Err(DecodeError::InvalidTns);
            }
            if filter.order > 0 {
                filter.reverse = reader.bit()?;
                let compress = reader.bit()? as u8;
                filter.resolution = resolution;
                for coefficient in &mut filter.coefficients[..filter.order] {
                    *coefficient = reader.read_signed(resolution - compress)? as i8;
                }
                frame.tns.gain = 4;
            }
        }
    }
    Ok(())
}
fn read_channel(
    reader: &mut BitReader<'_>,
    config: Config,
    frame: &mut ChannelFrame,
    common: Option<Ics>,
    quantized: &mut [i16; MAX_FRAME],
    info: &mut FrameInfo,
) -> Result<(), DecodeError> {
    let gain = reader.read(8)? as i32;
    frame.ics = if let Some(ics) = common { ics } else { read_ics(reader, config)? };
    if frame.ics.short() {
        info.short_channels += 1;
    }
    let bands = band_offsets(config, frame.ics.short()).ok_or(DecodeError::InvalidBand)?;
    read_sections(reader, frame, common.is_some())?;
    read_scalefactors(reader, frame, gain, info)?;
    let mut pulses = [(0usize, 0i32); 4];
    let mut pulse_count = 0;
    if config.profile == Profile::Lc && reader.bit()? {
        if frame.ics.short() {
            return Err(DecodeError::InvalidData);
        }
        info.pulse_channels += 1;
        pulse_count = reader.read(2)? as usize + 1;
        let start = reader.read(6)? as usize;
        if start >= frame.ics.max_bands {
            return Err(DecodeError::InvalidBand);
        }
        let mut position = bands[start] as usize;
        for pulse in &mut pulses[..pulse_count] {
            position += reader.read(5)? as usize;
            if position >= config.frame_length {
                return Err(DecodeError::InvalidData);
            }
            *pulse = (position, reader.read(4)? as i32);
        }
    }
    read_tns(reader, frame, bands.len() - 1, info)?;
    if config.profile == Profile::Lc && reader.bit()? {
        return Err(DecodeError::UnsupportedGainControl);
    }
    let granule = config.frame_length / frame.ics.windows();
    let mut first_window = 0;
    for group in 0..frame.ics.groups {
        for band in 0..frame.ics.max_bands {
            let book = frame.books[group * 16 + band];
            if !(1..=11).contains(&book) {
                continue;
            }
            let begin = bands[band] as usize;
            let end = bands[band + 1] as usize;
            for window in first_window..first_window + frame.ics.group_lengths[group] {
                huffman::read_spectrum(reader, &mut quantized[begin..end], book)?;
                for (dst, &value) in frame.spectrum[window * granule + begin..window * granule + end]
                    .iter_mut()
                    .zip(&quantized[begin..end])
                {
                    *dst = value as i32;
                }
            }
        }
        first_window += frame.ics.group_lengths[group];
    }
    for &(position, amplitude) in &pulses[..pulse_count] {
        let value = &mut frame.spectrum[position];
        *value += if *value > 0 { amplitude } else { -amplitude };
    }
    Ok(())
}
fn skip_extension(reader: &mut BitReader<'_>, bits: usize) -> Result<(), DecodeError> {
    if bits == 0 {
        return Ok(());
    }
    if bits < 4 {
        return Err(DecodeError::InvalidData);
    }
    let kind = reader.read(4)?;
    if matches!(kind, 9 | 12 | 13 | 14) {
        return Err(DecodeError::UnsupportedExtension);
    }
    reader.skip(bits - 4)?;
    Ok(())
}
fn parse_frame(reader: &mut BitReader<'_>, config: Config, scratch: &mut DecoderScratch) -> Result<(), DecodeError> {
    scratch.reset();
    let anchor = reader.position();
    if config.profile == Profile::Eld {
        if config.channels == 2 {
            scratch.paired = true;
            scratch.common_window = true;
            let ics = read_ics(reader, config)?;
            read_ms(reader, scratch, ics)?;
            for channel in &mut scratch.channels {
                read_channel(reader, config, channel, Some(ics), &mut scratch.quantized, &mut scratch.info)?;
            }
        } else {
            read_channel(
                reader,
                config,
                &mut scratch.channels[0],
                None,
                &mut scratch.quantized,
                &mut scratch.info,
            )?;
        }
        // ER syntax places extension data directly after the known elements.
        // Explicit SBR is excluded by Config/ASC; reject implicit unsupported tools.
        if reader.remaining_bits() > 7 {
            skip_extension(reader, reader.remaining_bits())?;
        }
    } else {
        let mut channels = 0;
        loop {
            match reader.read(3)? {
                0 => {
                    if channels >= config.channels as usize {
                        return Err(DecodeError::InvalidData);
                    }
                    reader.skip(4)?;
                    read_channel(
                        reader,
                        config,
                        &mut scratch.channels[channels],
                        None,
                        &mut scratch.quantized,
                        &mut scratch.info,
                    )?;
                    channels += 1;
                }
                1 => {
                    if channels != 0 || config.channels != 2 {
                        return Err(DecodeError::InvalidData);
                    }
                    reader.skip(4)?;
                    scratch.paired = true;
                    scratch.common_window = reader.bit()?;
                    let common = if scratch.common_window {
                        let ics = read_ics(reader, config)?;
                        read_ms(reader, scratch, ics)?;
                        Some(ics)
                    } else {
                        None
                    };
                    for channel in &mut scratch.channels {
                        read_channel(reader, config, channel, common, &mut scratch.quantized, &mut scratch.info)?;
                    }
                    channels = 2;
                }
                4 => {
                    reader.skip(4)?;
                    let align = reader.bit()?;
                    let mut count = reader.read(8)? as usize;
                    if count == 255 {
                        count += reader.read(8)? as usize;
                    }
                    if align {
                        reader.align(anchor)?;
                    }
                    reader.skip(count * 8)?;
                }
                6 => {
                    let mut count = reader.read(4)? as usize;
                    if count == 15 {
                        count = 14 + reader.read(8)? as usize;
                    }
                    skip_extension(reader, count * 8)?;
                }
                7 => break,
                _ => return Err(DecodeError::UnsupportedElement),
            }
        }
        if channels != config.channels as usize {
            return Err(DecodeError::InvalidData);
        }
    }
    reader.align(anchor)?;
    scratch.info.consumed_bits = reader.position() - anchor;
    Ok(())
}

fn evaluate_power43(value: i32, lsb: usize) -> (i32, i32) {
    debug_assert!((1..=8191).contains(&value) && lsb < 4);
    let free = value.leading_zeros();
    let exponent = 32 - free;
    let x = (value as u32).wrapping_shl(free) >> 19;
    let index = ((x & 0xfff) >> 4) as usize;
    let fraction = x & 15;
    let interpolation = (INVERSE_QUANT[index] as u32)
        .wrapping_mul(16 - fraction)
        .wrapping_add((INVERSE_QUANT[index + 1] as u32).wrapping_mul(fraction));
    (
        f_mult_div2(interpolation as i32, MANTISSA[lsb * 14 + exponent as usize]),
        EXPONENT[lsb * 14 + exponent as usize] as i32 + 1,
    )
}
fn inverse_quantize(frame: &mut ChannelFrame, config: Config) -> Result<(), DecodeError> {
    let bands = band_offsets(config, frame.ics.short()).ok_or(DecodeError::InvalidBand)?;
    let granule = config.frame_length / frame.ics.windows();
    let mut window = 0;
    for group in 0..frame.ics.groups {
        for _ in 0..frame.ics.group_lengths[group] {
            for band in 0..frame.ics.max_bands {
                let index = group * 16 + band;
                let scale_index = window * 16 + band;
                let factor = frame.factors[index] as i32;
                let msb = factor >> 2;
                let values = &mut frame.spectrum[window * granule + bands[band] as usize..window * granule + bands[band + 1] as usize];
                match frame.books[index] {
                    0 | 14 | 15 => continue,
                    13 => {
                        frame.band_scales[scale_index] = (msb + 1) as i16;
                        continue;
                    }
                    _ => {}
                }
                let maximum = values.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
                if maximum > 8191 {
                    return Err(DecodeError::InvalidData);
                }
                if maximum == 0 {
                    frame.band_scales[scale_index] = msb as i16;
                    continue;
                }
                let lsb = (factor & 3) as usize;
                let (mantissa, exponent) = evaluate_power43(maximum as i32, lsb);
                let scale = mantissa.leading_zeros() as i32 - exponent - 2;
                frame.band_scales[scale_index] = (msb - scale) as i16;
                for value in values {
                    if *value != 0 {
                        let (mantissa, exponent) = evaluate_power43(value.abs(), lsb);
                        let result = scale_value(mantissa, scale + exponent);
                        *value = if *value < 0 { -result } else { result };
                    }
                }
            }
            frame.spectrum[window * granule + bands[frame.ics.max_bands] as usize..(window + 1) * granule].fill(0);
            window += 1;
        }
    }
    Ok(())
}

fn joint_stereo(scratch: &mut DecoderScratch, config: Config) -> Result<(), DecodeError> {
    let (left, right) = scratch.channels.split_at_mut(1);
    let left = &mut left[0];
    let right = &mut right[0];
    let ics = left.ics;
    let bands = band_offsets(config, ics.short()).ok_or(DecodeError::InvalidBand)?;
    let granule = config.frame_length / ics.windows();
    for group in 0..ics.groups {
        for band in 0..ics.max_bands {
            let index = group * 16 + band;
            // Only a left-channel PNS band writes the seed that the right
            // channel can reuse. Unpaired noise uses the stream's PRNG.
            if scratch.ms[band] & (1 << group) != 0 && left.books[index] == 13 && right.books[index] == 13 {
                scratch.correlation[index] = 1;
                scratch.ms[band] ^= 1 << group;
            }
        }
    }
    let mut window = 0;
    for group in 0..ics.groups {
        for _ in 0..ics.group_lengths[group] {
            for band in 0..ics.max_bands {
                if scratch.ms[band] & (1 << group) == 0 {
                    continue;
                }
                scratch.info.mid_side_bands += 1;
                let index = window * 16 + band;
                let l = left.band_scales[index] as i32;
                let r = right.band_scales[index] as i32;
                let common = l.max(r) + 1;
                left.band_scales[index] = common as i16;
                right.band_scales[index] = common as i16;
                for i in bands[band] as usize..bands[band + 1] as usize {
                    let at = window * granule + i;
                    let l = left.spectrum[at] >> (common - l).min(31);
                    let r = right.spectrum[at] >> (common - r).min(31);
                    left.spectrum[at] = l.wrapping_add(r);
                    right.spectrum[at] = l.wrapping_sub(r);
                }
            }
            window += 1;
        }
    }
    if scratch.mask_present == 2 {
        scratch.ms.fill(0);
    }
    let mut window = 0;
    for group in 0..ics.groups {
        for _ in 0..ics.group_lengths[group] {
            for band in 0..ics.max_bands {
                let index = group * 16 + band;
                let book = right.books[index];
                if !matches!(book, 14 | 15) {
                    continue;
                }
                let factor = -(right.factors[index] as i32 + 100);
                let mut scale = MANTISSA[(factor as usize & 3) * 14];
                right.band_scales[window * 16 + band] = (left.band_scales[window * 16 + band] as i32 + (factor >> 2) + 1) as i16;
                let ms = scratch.ms[band] & (1 << group) != 0;
                if (ms && book == 15) || (!ms && book == 14) {
                    scale = -scale;
                }
                for i in bands[band] as usize..bands[band + 1] as usize {
                    let at = window * granule + i;
                    right.spectrum[at] = f_mult(left.spectrum[at], scale);
                }
            }
            window += 1;
        }
    }
    Ok(())
}

fn headroom(values: &[i32]) -> i32 {
    let bits = values
        .iter()
        .fold(0u32, |bits, &v| bits | ((v ^ (v >> 31)) as u32));
    (bits.leading_zeros() as i32 - 1).max(0)
}
fn scale_spectrum(frame: &mut ChannelFrame, config: Config) -> Result<(), DecodeError> {
    let bands = band_offsets(config, frame.ics.short()).ok_or(DecodeError::InvalidBand)?;
    let granule = config.frame_length / frame.ics.windows();
    let rate = config.sampling_frequency_index()? as usize;
    for window in 0..frame.ics.windows() {
        let scales = &frame.band_scales[window * 16..window * 16 + frame.ics.max_bands];
        let mut exponent = scales.iter().copied().max().unwrap_or(0).max(0) as i32;
        if frame.tns.counts[window] > 0 {
            let mut tns_exponent = 0;
            let mut start = TNS_MAX[2 * rate + frame.ics.short() as usize] as usize;
            let mut stop = 0;
            for filter in &frame.tns.filters[window][..frame.tns.counts[window]] {
                for band in filter.start..filter.stop {
                    tns_exponent = tns_exponent.max(frame.band_scales[window * 16 + band] as i32);
                }
                start = start.min(filter.start);
                stop = stop.max(filter.stop);
            }
            if stop > start {
                tns_exponent += frame.tns.gain
                    - headroom(&frame.spectrum[window * granule + bands[start] as usize..window * granule + bands[stop] as usize]);
                if exponent <= 17 {
                    tns_exponent += 1;
                }
                exponent = exponent.max(tns_exponent);
            }
        }
        frame.exponents[window] = exponent;
        for band in 0..frame.ics.max_bands {
            let shift = (exponent - frame.band_scales[window * 16 + band] as i32).min(31);
            if shift < 0 {
                return Err(DecodeError::InvalidScaleFactor);
            }
            for value in &mut frame.spectrum[window * granule + bands[band] as usize..window * granule + bands[band + 1] as usize] {
                *value >>= shift;
            }
        }
    }
    Ok(())
}

fn random_vector(values: &mut [i32], seed: &mut u32) -> i32 {
    let mut energy = 0i32;
    for value in values.iter_mut() {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *value = *seed as i32;
        let v = *value >> 7;
        energy = energy.wrapping_add(f_mult_div2(v, v));
    }
    let (mantissa, exponent) = crate::math::inv_sqrt_norm2(energy << 1);
    for value in values {
        *value = f_mult(*value, mantissa);
    }
    exponent - 7
}
fn apply_noise(
    frame: &mut ChannelFrame,
    config: Config,
    channel: usize,
    correlation: &[u8; SIDE_BANDS],
    seed: &mut u32,
    stored_seeds: &mut [u32; SIDE_BANDS],
) -> Result<(), DecodeError> {
    let bands = band_offsets(config, frame.ics.short()).ok_or(DecodeError::InvalidBand)?;
    let granule = config.frame_length / frame.ics.windows();
    let mut window = 0;
    for group in 0..frame.ics.groups {
        for _ in 0..frame.ics.group_lengths[group] {
            for band in 0..frame.ics.max_bands {
                let index = group * 16 + band;
                if frame.books[index] != 13 {
                    continue;
                }
                let values = &mut frame.spectrum[window * granule + bands[band] as usize..window * granule + bands[band + 1] as usize];
                let stored = window * 16 + band;
                let noise_exp = if channel > 0 && correlation[index] & 1 != 0 {
                    random_vector(values, &mut stored_seeds[stored])
                } else {
                    stored_seeds[stored] = *seed;
                    random_vector(values, seed)
                };
                let factor = frame.factors[index] as i32;
                let mantissa = MANTISSA[(factor as usize & 3) * 14];
                let shift = (factor >> 2) + 2 - frame.exponents[window] + noise_exp;
                for value in values {
                    *value = scale_value(f_mult_div2(*value, mantissa), shift);
                }
            }
            window += 1;
        }
    }
    Ok(())
}
#[inline]
fn tns_scale_double(value: i32) -> i32 {
    #[cfg(target_arch = "arm")]
    {
        tns_scale_double_arm(value)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        crate::fixed::scale_value_saturating(value, 1)
    }
}

#[cfg(any(test, target_arch = "arm"))]
#[inline]
fn tns_scale_double_arm(value: i32) -> i32 {
    // Equivalent to scaleValueSaturate(x,1), including exclusion of i32::MIN.
    // ARM LLVM uses QADD where supported. Only ARM device gains were
    // demonstrated; other backends retain the generic expression.
    value.saturating_add(value).max(i32::MIN + 1)
}

fn apply_tns(frame: &mut ChannelFrame, config: Config) -> Result<(), DecodeError> {
    let bands = band_offsets(config, frame.ics.short()).ok_or(DecodeError::InvalidBand)?;
    let granule = config.frame_length / frame.ics.windows();
    let rate = config.sampling_frequency_index()? as usize;
    let max_band = match granule {
        480 => TNS_MAX_480[rate],
        512 => TNS_MAX_512[rate],
        _ => TNS_MAX[2 * rate + frame.ics.short() as usize],
    } as usize;
    for window in 0..frame.ics.windows() {
        for filter in &frame.tns.filters[window][..frame.tns.counts[window]] {
            if filter.order == 0 {
                continue;
            }
            let begin = bands[filter.start.min(max_band).min(frame.ics.max_bands)] as usize;
            let end = bands[filter.stop.min(max_band).min(frame.ics.max_bands)] as usize;
            let values = &mut frame.spectrum[window * granule + begin..window * granule + end];
            let mut coefficients = [0i32; MAX_TNS_ORDER];
            let mut state = [0i32; MAX_TNS_ORDER];
            for i in 0..filter.order {
                coefficients[i] = if filter.resolution == 3 {
                    TNS_COEF3[(filter.coefficients[i] as i32 + 4) as usize]
                } else {
                    TNS_COEF4[(filter.coefficients[i] as i32 + 8) as usize]
                };
            }
            for index in 0..values.len() {
                let index = if filter.reverse { values.len() - 1 - index } else { index };
                let mut value = tns_scale_double(
                    (values[index] >> 1).wrapping_sub(f_mult_div2(coefficients[filter.order - 1], state[filter.order - 1])),
                );
                for i in (0..filter.order - 1).rev() {
                    value = tns_scale_double((value >> 1).wrapping_sub(f_mult_div2(coefficients[i], state[i])));
                    state[i + 1] = tns_scale_double((state[i] >> 1).wrapping_add(f_mult_div2(coefficients[i], value)));
                }
                values[index] = value;
                state[0] = value;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tns_double_matches_generic_boundaries_and_random() {
        let check = |v| {
            let expected = crate::fixed::scale_value_saturating(v, 1);
            assert_eq!(tns_scale_double_arm(v), expected, "ARM formula value{v}");
            assert_eq!(tns_scale_double(v), expected, "dispatch value{v}");
        };
        for v in [
            i32::MIN,
            i32::MIN + 1,
            -1073741825,
            -1073741824,
            -1073741823,
            -2,
            -1,
            0,
            1,
            2,
            1073741823,
            1073741824,
            1073741825,
            i32::MAX - 1,
            i32::MAX,
        ] {
            check(v);
        }
        for centre in [i32::MIN, i32::MIN / 2, 0, i32::MAX / 2, i32::MAX] {
            for d in -1024i64..=1024 {
                let v = i64::from(centre) + d;
                if let Ok(v) = i32::try_from(v) {
                    check(v);
                }
            }
        }
        let mut seed = 0x6132_7485u32;
        for _ in 0..1_000_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            check(seed as i32);
        }
    }
    #[test]
    fn arbitrary_payloads_return_bounded_results() {
        let mut scratch = DecoderScratch::new();
        let mut output = [0i16; 2048];
        let mut bytes = [0u8; 192];
        let mut random = 0x9e3779b9u32;
        for profile in [Profile::Lc, Profile::Eld] {
            for channels in [1, 2] {
                let config = Config {
                    profile,
                    sample_rate: 24000,
                    channels,
                    frame_length: if profile == Profile::Lc { 1024 } else { 480 },
                };
                let mut decoder = Decoder::new(config).unwrap();
                for case in 0..2048 {
                    for byte in &mut bytes {
                        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                        *byte = (random >> 24) as u8;
                    }
                    let size = case % 193;
                    let result = decoder.decode(&bytes[..size], &mut output, &mut scratch);
                    if let Ok(count) = result {
                        assert_eq!(count, config.samples_per_frame());
                    }
                }
            }
        }
    }

    #[test]
    fn short_grouping_covers_all_windows() {
        for bits in 0u8..128 {
            let mut data = [0u8; 3];
            data[0] = 0b01000000;
            data[1] = bits << 1;
            let mut reader = BitReader::new(&data);
            let ics = read_ics(&mut reader, Config::lc(24000, 1)).unwrap();
            assert_eq!(ics.group_lengths[..ics.groups].iter().sum::<usize>(), 8);
        }
    }
}
