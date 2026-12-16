//! Stateful mono CELT packet coding with caller-owned work buffers.
//!
//! The decoder handles the standard CELT bitstream at all four frame lengths,
//! including transient windows, time/frequency changes, dynamic allocation,
//! anti-collapse and the pitch postfilter. The initial encoder deliberately
//! uses long windows, neutral allocation trim and no pitch prefilter; these
//! are valid Opus coding decisions and keep the first encoder small.
//!
//! All signal processing is fixed point and allocation free. PCM is signed
//! 16-bit. The internal transform rate is 48 kHz, independent of the selected
//! API sample rate. SILK/hybrid and stereo packets require other codec paths.

use crate::celt::bands::{self, BandConfig, BandsError, BandsScratch};
use crate::celt::energy::{self, EnergyError};
use crate::celt::entropy::{Coder, EntropyError};
use crate::celt::mul16_32_q15;
use crate::celt::rate::{self, Allocation, AllocationConfig};
use crate::celt::tables::{EBANDS, WINDOW};
use crate::celt::transform::{self, Complex, TransformError};
use crate::fixed::{mul16_16_p15, mul16_16_q15, pshr32, saturate16};
use crate::packet::{Bandwidth, Mode, Packet, PacketError};
use crate::range::{Icdf8, RangeDecoder, RangeError};
use crate::range_encoder::{EncodeError, RangeEncoder};

mod plc;

const BANDS: usize = 21;
const MAX_SAMPLES: usize = 960;
const HISTORY: usize = 2048;
const OVERLAP: usize = 120;
const PREEMPHASIS: i16 = 27853;
const SIGNAL_LIMIT: i32 = 536870911;
const LOG_FLOOR: i32 = -(28 << 24);
const TF_SELECT: [[i32; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];
const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];
const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
const TAPSET_ICDF: [u8; 3] = [2, 1, 0];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecError {
    UnsupportedSampleRate,
    UnsupportedMode,
    UnsupportedChannels,
    UnsupportedFrameSize,
    InvalidBandwidth,
    BufferTooSmall,
    PacketTooLarge,
    CorruptPayload,
    Packet(PacketError),
    Decode(RangeError),
    Encode(EncodeError),
    Entropy(EntropyError),
    Energy(EnergyError),
    Bands(BandsError),
    Transform(TransformError),
}
impl From<PacketError> for CodecError {
    fn from(e: PacketError) -> Self {
        Self::Packet(e)
    }
}
impl From<RangeError> for CodecError {
    fn from(e: RangeError) -> Self {
        Self::Decode(e)
    }
}
impl From<EncodeError> for CodecError {
    fn from(e: EncodeError) -> Self {
        Self::Encode(e)
    }
}
impl From<EntropyError> for CodecError {
    fn from(e: EntropyError) -> Self {
        Self::Entropy(e)
    }
}
impl From<EnergyError> for CodecError {
    fn from(e: EnergyError) -> Self {
        Self::Energy(e)
    }
}
impl From<BandsError> for CodecError {
    fn from(e: BandsError) -> Self {
        Self::Bands(e)
    }
}
impl From<TransformError> for CodecError {
    fn from(e: TransformError) -> Self {
        Self::Transform(e)
    }
}

/// A reusable work area shared by encoder and decoder; it contains no state
/// that needs to survive between frames and can be reused across streams.
pub struct CodecScratch {
    input: [i32; MAX_SAMPLES + OVERLAP],
    frequency: [i32; MAX_SAMPLES],
    normalized: [i32; MAX_SAMPLES],
    transform: [Complex; transform::MAX_SCRATCH],
    bands: BandsScratch,
    plc: plc::PlcScratch,
}
impl CodecScratch {
    pub const fn new() -> Self {
        Self {
            input: [0; MAX_SAMPLES + OVERLAP],
            frequency: [0; MAX_SAMPLES],
            normalized: [0; MAX_SAMPLES],
            transform: [Complex::ZERO; transform::MAX_SCRATCH],
            bands: BandsScratch::new(),
            plc: plc::PlcScratch::new(),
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
impl Default for CodecScratch {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Postfilter {
    period: usize,
    gain: i16,
    tapset: usize,
}

/// Observable decisions from the most recently decoded CELT frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    pub samples: usize,
    pub transient: bool,
    pub postfilter_period: usize,
    pub postfilter_gain: i16,
    pub spread: u8,
    pub anti_collapse: bool,
    pub final_range: u32,
}

fn rate_factor(sample_rate: u32) -> Result<usize, CodecError> {
    match sample_rate {
        48000 => Ok(1),
        24000 => Ok(2),
        16000 => Ok(3),
        12000 => Ok(4),
        8000 => Ok(6),
        _ => Err(CodecError::UnsupportedSampleRate),
    }
}

fn bandwidth_end(bandwidth: Bandwidth) -> Result<usize, CodecError> {
    match bandwidth {
        Bandwidth::Narrowband => Ok(13),
        Bandwidth::Wideband => Ok(17),
        Bandwidth::Superwideband => Ok(19),
        Bandwidth::Fullband => Ok(21),
        Bandwidth::Mediumband => Err(CodecError::InvalidBandwidth),
    }
}

fn frame_lm(samples: usize) -> Result<u8, CodecError> {
    match samples {
        120 => Ok(0),
        240 => Ok(1),
        480 => Ok(2),
        960 => Ok(3),
        _ => Err(CodecError::UnsupportedFrameSize),
    }
}

/// Stateful mono CELT decoder. Call [`Self::decode`] with complete Opus packets.
pub struct MonoDecoder {
    sample_rate: u32,
    downsample: usize,
    signal: [i32; HISTORY + OVERLAP],
    old_energy: [i32; BANDS],
    retained_energy: [i32; BANDS],
    previous_log: [i32; BANDS],
    previous_log2: [i32; BANDS],
    background_log: [i32; BANDS],
    loss_duration: usize,
    plc_duration: usize,
    skip_plc: bool,
    last_was_noise: bool,
    last_was_periodic: bool,
    prefilter_and_fold: bool,
    last_pitch: usize,
    plc_decay: i16,
    lpc: [i16; 24],
    deemphasis_memory: i32,
    current_filter: Postfilter,
    previous_filter: Postfilter,
    rng: u32,
    last_frame: FrameInfo,
}

impl MonoDecoder {
    pub fn new(sample_rate: u32) -> Result<Self, CodecError> {
        Ok(Self {
            sample_rate,
            downsample: rate_factor(sample_rate)?,
            signal: [0; HISTORY + OVERLAP],
            old_energy: [0; BANDS],
            retained_energy: [0; BANDS],
            previous_log: [LOG_FLOOR; BANDS],
            previous_log2: [LOG_FLOOR; BANDS],
            background_log: [0; BANDS],
            loss_duration: 0,
            plc_duration: 0,
            skip_plc: true,
            last_was_noise: false,
            last_was_periodic: false,
            prefilter_and_fold: false,
            last_pitch: 0,
            plc_decay: 0,
            lpc: [0; 24],
            deemphasis_memory: 0,
            current_filter: Postfilter::default(),
            previous_filter: Postfilter::default(),
            rng: 0,
            last_frame: FrameInfo::default(),
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>, sample_rate: u32) -> Result<&mut Self, CodecError> {
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).sample_rate).write(sample_rate);
            core::ptr::addr_of_mut!((*ptr).downsample).write(rate_factor(sample_rate)?);
            core::ptr::addr_of_mut!((*ptr).signal).write([0; HISTORY + OVERLAP]);
            core::ptr::addr_of_mut!((*ptr).old_energy).write([0; BANDS]);
            core::ptr::addr_of_mut!((*ptr).retained_energy).write([0; BANDS]);
            core::ptr::addr_of_mut!((*ptr).previous_log).write([LOG_FLOOR; BANDS]);
            core::ptr::addr_of_mut!((*ptr).previous_log2).write([LOG_FLOOR; BANDS]);
            core::ptr::addr_of_mut!((*ptr).background_log).write([0; BANDS]);
            core::ptr::addr_of_mut!((*ptr).loss_duration).write(0);
            core::ptr::addr_of_mut!((*ptr).plc_duration).write(0);
            core::ptr::addr_of_mut!((*ptr).skip_plc).write(true);
            core::ptr::addr_of_mut!((*ptr).last_was_noise).write(false);
            core::ptr::addr_of_mut!((*ptr).last_was_periodic).write(false);
            core::ptr::addr_of_mut!((*ptr).prefilter_and_fold).write(false);
            core::ptr::addr_of_mut!((*ptr).last_pitch).write(0);
            core::ptr::addr_of_mut!((*ptr).plc_decay).write(0);
            core::ptr::addr_of_mut!((*ptr).lpc).write([0; 24]);
            core::ptr::addr_of_mut!((*ptr).deemphasis_memory).write(0);
            core::ptr::addr_of_mut!((*ptr).current_filter).write(Postfilter::default());
            core::ptr::addr_of_mut!((*ptr).previous_filter).write(Postfilter::default());
            core::ptr::addr_of_mut!((*ptr).rng).write(0);
            core::ptr::addr_of_mut!((*ptr).last_frame).write(FrameInfo::default());
            Ok(slot.assume_init_mut())
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.sample_rate).expect("validated sample rate");
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn final_range(&self) -> u32 {
        self.rng
    }
    pub fn last_frame_info(&self) -> FrameInfo {
        self.last_frame
    }

    /// Conceal a missing frame with periodic LPC extrapolation or noise,
    /// following the original CELT decision. Hybrid high bands, startup and
    /// long loss bursts use noise; recent full-band audio uses pitch and LPC.
    pub fn conceal(
        &mut self,
        lm: u8,
        start: usize,
        end: usize,
        accumulate: bool,
        pcm: &mut [i16],
        scratch: &mut CodecScratch,
    ) -> Result<usize, CodecError> {
        if lm > 3 {
            return Err(CodecError::UnsupportedFrameSize);
        }
        if !matches!(start, 0 | 17) || start >= end || end > BANDS {
            return Err(CodecError::InvalidBandwidth);
        }
        let n = 120 << lm;
        if pcm.len() < n / self.downsample {
            return Err(CodecError::BufferTooSmall);
        }
        if start == 0 && self.plc_duration < 40 && !self.skip_plc {
            return self.conceal_periodic(lm, accumulate, pcm, scratch);
        }
        let mut decay = (1i32 << lm) << 20;
        if !self.last_was_noise {
            decay += (1 << 24).max((self.loss_duration.min(160) as i32) << 20);
        }
        for i in start..end {
            self.old_energy[i] = self.background_log[i].max(self.old_energy[i] - decay);
        }
        for i in start..end {
            let begin = (EBANDS[i] as usize) << lm;
            let finish = (EBANDS[i + 1] as usize) << lm;
            for value in &mut scratch.normalized[begin..finish] {
                self.rng = bands::lcg(self.rng);
                *value = ((self.rng as i32) >> 20) << 10;
            }
            crate::celt::vq::renormalise_vector(&mut scratch.normalized[begin..finish], i32::MAX).map_err(BandsError::from)?;
        }
        self.synthesize(lm, start, end, false, false, scratch)?;
        let mut next = self.current_filter;
        next.period = next.period.max(15);
        self.apply_postfilter(n, lm, next);
        self.deemphasize(n, accumulate, pcm);
        self.skip_plc = true;
        self.loss_duration = (self.loss_duration + (1usize << lm)).min(10000);
        self.plc_duration = (self.plc_duration + (1usize << lm)).min(10000);
        self.last_was_noise = true;
        self.last_was_periodic = false;
        Ok(n / self.downsample)
    }

    /// Decode all frames in a mono CELT Opus packet, returning PCM sample count.
    /// Output capacity and packet syntax are checked before changing stream state.
    /// Empty and one-byte frames invoke packet-loss concealment.
    pub fn decode(&mut self, packet: &[u8], pcm: &mut [i16], scratch: &mut CodecScratch) -> Result<usize, CodecError> {
        let packet = Packet::parse(packet)?;
        if packet.mode() != Mode::Celt {
            return Err(CodecError::UnsupportedMode);
        }
        if packet.channels() != 1 {
            return Err(CodecError::UnsupportedChannels);
        }
        let total = packet.samples(self.sample_rate)?;
        if pcm.len() < total {
            return Err(CodecError::BufferTooSmall);
        }
        let end = bandwidth_end(packet.bandwidth())?;
        let lm = (packet.toc().byte() >> 3) & 3;
        let frame_size = (120 << lm) / self.downsample;
        for (frame, output) in packet
            .frames()
            .zip(pcm[..total].chunks_exact_mut(frame_size))
        {
            self.decode_frame(frame, lm, end, output, scratch)?;
        }
        Ok(total)
    }

    /// Decode one CELT range-coded payload without its Opus TOC/framing bytes.
    /// `end` is 13, 17, 19 or 21 for narrow/wide/superwide/full bandwidth.
    pub fn decode_frame(
        &mut self,
        payload: &[u8],
        lm: u8,
        end: usize,
        pcm: &mut [i16],
        scratch: &mut CodecScratch,
    ) -> Result<usize, CodecError> {
        if payload.len() <= 1 {
            return self.conceal(lm, 0, end, false, pcm, scratch);
        }
        let mut decoder = RangeDecoder::new(payload)?;
        self.decode_with_range(&mut decoder, lm, 0, end, false, pcm, scratch)
    }

    /// Decode the CELT portion of a shared Opus range coder. Hybrid packets
    /// start at band 17 and accumulate onto the SILK PCM already in `pcm`.
    /// Storage must already exclude any separately coded redundancy tail.
    #[expect(
        clippy::too_many_arguments,
        reason = "Hybrid decoding shares the range coder, output samples and caller-owned scratch"
    )]
    pub fn decode_with_range(
        &mut self,
        decoder: &mut RangeDecoder<'_>,
        lm: u8,
        start_band: usize,
        end: usize,
        accumulate: bool,
        pcm: &mut [i16],
        scratch: &mut CodecScratch,
    ) -> Result<usize, CodecError> {
        let payload_bytes = decoder.snapshot().storage as usize;
        if !matches!(start_band, 0 | 17) || start_band >= end {
            return Err(CodecError::InvalidBandwidth);
        }
        if lm > 3 {
            return Err(CodecError::UnsupportedFrameSize);
        }
        if !matches!(end, 13 | 17 | 19 | 21) {
            return Err(CodecError::InvalidBandwidth);
        }
        if payload_bytes <= 1 {
            return self.conceal(lm, start_band, end, accumulate, pcm, scratch);
        }
        if payload_bytes > 1275 {
            return Err(CodecError::PacketTooLarge);
        }
        let n = 120 << lm;
        if pcm.len() < n / self.downsample {
            return Err(CodecError::BufferTooSmall);
        }
        if self.loss_duration == 0 {
            self.skip_plc = false;
        }
        // The reference keeps two energy histories even for mono. Only the
        // active channel decays during noise PLC; merge the retained channel
        // before predicting the first received frame after a loss burst.
        for i in 0..BANDS {
            self.old_energy[i] = self.old_energy[i].max(self.retained_energy[i]);
        }
        let total_bits = (payload_bytes * 8) as u32;
        let mut tell = decoder.tell();
        if tell > total_bits {
            return Err(CodecError::CorruptPayload);
        }
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            decoder.bit_logp(15)?
        } else {
            false
        };
        if silence {
            decoder.account_bits(total_bits - decoder.tell())?;
            tell = total_bits;
        }
        let mut postfilter = Postfilter::default();
        if start_band == 0 && tell + 16 <= total_bits {
            if decoder.bit_logp(1)? {
                let octave = decoder.uint(6)?;
                postfilter.period = ((16 << octave) + decoder.bits(4 + octave)? - 1) as usize;
                let quantized_gain = decoder.bits(3)?;
                if decoder.tell() + 2 <= total_bits {
                    postfilter.tapset = decoder.icdf(&Icdf8::new(&TAPSET_ICDF, 2)?)?;
                }
                postfilter.gain = (3072 * (quantized_gain + 1)) as i16;
            }
            tell = decoder.tell();
        }
        let transient = if lm > 0 && tell + 3 <= total_bits {
            let value = decoder.bit_logp(3)?;
            tell = decoder.tell();
            value
        } else {
            false
        };
        let intra = if tell + 3 <= total_bits { decoder.bit_logp(3)? } else { false };
        if !intra && self.loss_duration != 0 {
            let missing = (self.loss_duration >> lm).min(10) as i32;
            let safety = match lm {
                0 => 25165824,
                1 => 8388608,
                _ => 0,
            };
            for i in start_band..end {
                let old = self.old_energy[i];
                let first = self.previous_log[i];
                let second = self.previous_log2[i];
                self.old_energy[i] = if old < first.max(second) {
                    let slope = (first - old).max((second - old) >> 1).min(2 << 24);
                    (old - ((1 + missing) * slope).max(0)).max(-(20 << 24))
                } else {
                    old.min(first).min(second)
                } - safety;
            }
        }
        energy::unquant_coarse_energy(&mut self.old_energy, start_band, end, intra, decoder, 1, lm as usize)?;
        let tf_res = tf_resolution(&mut Coder::Decode(&mut *decoder), lm, transient, start_band, end, total_bits)?;
        let spread = if decoder.tell() + 4 <= total_bits {
            decoder.icdf(&Icdf8::new(&SPREAD_ICDF, 5)?)? as u8
        } else {
            2
        };
        let caps = rate::init_caps(lm, 1)?;
        let (offsets, trim) = dynamic_allocation(&mut Coder::Decode(&mut *decoder), lm, start_band, end, total_bits, &caps)?;
        let mut bits = (total_bits << 3) as i32 - decoder.tell_frac() as i32 - 1;
        let anti_reserve = if transient && lm >= 2 && bits >= ((lm as i32 + 2) << 3) {
            8
        } else {
            0
        };
        bits -= anti_reserve;
        let mut allocation = Allocation::default();
        rate::allocate(
            &mut Coder::Decode(&mut *decoder),
            AllocationConfig {
                start: start_band,
                end,
                channels: 1,
                lm,
                trim,
                total: bits,
                previous_bands: 0,
                signal_bandwidth: 0,
            },
            &offsets,
            &caps,
            &mut allocation,
        )?;
        energy::unquant_fine_energy(&mut self.old_energy, start_band, end, None, &allocation.fine_bits, decoder, 1)?;
        let config = BandConfig {
            start: start_band,
            end,
            lm,
            short_blocks: transient,
            spread,
            tf_res,
            total_bits: (total_bits << 3) as i32 - anti_reserve,
            balance: allocation.balance,
            coded_bands: allocation.coded_bands,
            avoid_split_noise: transient,
        };
        let mut collapse = [0u8; BANDS];
        bands::quant_all_bands(
            &mut Coder::Decode(&mut *decoder),
            &config,
            &mut scratch.normalized[..n],
            &allocation.bits,
            &mut collapse,
            &mut self.rng,
            &mut scratch.bands,
        )?;
        let anti_collapse = anti_reserve > 0 && decoder.bits(1)? != 0;
        let remaining = total_bits as i32 - decoder.tell() as i32;
        energy::unquant_energy_finalise(
            &mut self.old_energy,
            start_band,
            end,
            &allocation.fine_bits,
            &allocation.fine_priority,
            remaining,
            decoder,
            1,
        )?;
        if anti_collapse {
            bands::anti_collapse(
                &mut scratch.normalized[..n],
                &collapse,
                lm,
                start_band,
                end,
                &self.old_energy,
                &self.previous_log,
                &self.previous_log2,
                &allocation.bits,
                self.rng,
                false,
            )?;
        }
        if silence {
            self.old_energy.fill(LOG_FLOOR);
        }
        self.synthesize(lm, start_band, end, transient, silence, scratch)?;
        self.apply_postfilter(n, lm, postfilter);
        self.retained_energy = self.old_energy;
        if !transient {
            self.previous_log2 = self.previous_log;
            self.previous_log = self.old_energy;
        } else {
            for i in 0..BANDS {
                self.previous_log[i] = self.previous_log[i].min(self.old_energy[i]);
            }
        }
        let increase = ((self.loss_duration + (1usize << lm)).min(160) as i32) * 16777;
        for i in 0..BANDS {
            self.background_log[i] = self.background_log[i]
                .wrapping_add(increase)
                .min(self.old_energy[i]);
        }
        for i in 0..BANDS {
            if i < start_band || i >= end {
                self.old_energy[i] = 0;
                self.retained_energy[i] = 0;
                self.previous_log[i] = LOG_FLOOR;
                self.previous_log2[i] = LOG_FLOOR;
            }
        }
        self.rng = decoder.snapshot().rng;
        self.last_frame = FrameInfo {
            samples: n / self.downsample,
            transient,
            postfilter_period: postfilter.period,
            postfilter_gain: postfilter.gain,
            spread,
            anti_collapse,
            final_range: self.rng,
        };
        self.deemphasize(n, accumulate, pcm);
        self.loss_duration = 0;
        self.plc_duration = 0;
        self.last_was_noise = false;
        self.last_was_periodic = false;
        if decoder.tell() > total_bits || decoder.has_error() {
            return Err(CodecError::CorruptPayload);
        }
        Ok(n / self.downsample)
    }

    fn synthesize(
        &mut self,
        lm: u8,
        start_band: usize,
        end: usize,
        transient: bool,
        silence: bool,
        scratch: &mut CodecScratch,
    ) -> Result<(), CodecError> {
        let n = 120 << lm;
        self.signal.copy_within(n..HISTORY + OVERLAP, 0);
        if self.prefilter_and_fold {
            plc::fold_previous(self, n, &mut scratch.plc);
        }
        bands::denormalise_bands(
            &scratch.normalized[..n],
            &mut scratch.frequency[..n],
            &self.old_energy,
            start_band,
            end,
            lm,
            self.downsample,
            silence,
        )?;
        let (blocks, block_size, transform_shift) = if transient { (1usize << lm, 120, 3) } else { (1, n, 3 - lm) };
        let output_start = HISTORY - n;
        for block in 0..blocks {
            let start = output_start + block * block_size;
            transform::mdct_inverse(
                &scratch.frequency[block..n],
                &mut self.signal[start..start + block_size + OVERLAP / 2],
                transform_shift,
                blocks,
                &mut scratch.transform,
            )?;
        }
        for sample in &mut self.signal[output_start..HISTORY] {
            *sample = (*sample).clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
        }
        Ok(())
    }

    fn deemphasize(&mut self, n: usize, accumulate: bool, pcm: &mut [i16]) {
        let signal = &self.signal[HISTORY - n..HISTORY];
        let mut memory = self.deemphasis_memory;
        let mut filter = |sample: i32| {
            let value = sample
                .wrapping_add(memory)
                .clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
            memory = mul16_32_q15(PREEMPHASIS, value);
            value
        };
        if self.downsample == 1 && !accumulate {
            // Every CELT frame has 120 << lm samples. Keep the recursive
            // filter in order and amortize the loop branch over four samples.
            for (input, out) in signal
                .as_chunks::<4>()
                .0
                .iter()
                .zip(pcm.as_chunks_mut::<4>().0.iter_mut())
            {
                for j in 0..4 {
                    out[j] = saturate16(pshr32(filter(input[j]), 12));
                }
            }
        } else {
            // The filter state advances at 48 kHz even for decimated PCM.
            for (group, out) in signal.chunks_exact(self.downsample).zip(pcm) {
                let value = saturate16(pshr32(filter(group[0]), 12));
                *out = if accumulate {
                    saturate16(*out as i32 + value as i32)
                } else {
                    value
                };
                for &sample in &group[1..] {
                    filter(sample);
                }
            }
        }
        self.deemphasis_memory = memory;
    }

    fn apply_postfilter(&mut self, n: usize, lm: u8, next: Postfilter) {
        let start = HISTORY - n;
        self.previous_filter.period = self.previous_filter.period.max(15);
        self.current_filter.period = self.current_filter.period.max(15);
        comb_filter(&mut self.signal, start, 120, self.previous_filter, self.current_filter);
        if lm != 0 {
            comb_filter(&mut self.signal, start + 120, n - 120, self.current_filter, next);
        }
        self.previous_filter = self.current_filter;
        self.current_filter = next;
        if lm != 0 {
            self.previous_filter = next;
        }
    }
}

fn tf_resolution(
    coder: &mut Coder<'_, '_>,
    lm: u8,
    transient: bool,
    start: usize,
    end: usize,
    mut budget: u32,
) -> Result<[i32; BANDS], CodecError> {
    let mut tell = coder.tell();
    let mut logp = if transient { 2 } else { 4 };
    let reserved = lm > 0 && tell + logp < budget;
    budget -= reserved as u32;
    let mut current = 0usize;
    let mut changed = 0;
    let mut result = [0i32; BANDS];
    for value in &mut result[start..end] {
        if tell + logp <= budget {
            current ^= coder.bit(false, logp)? as usize;
            tell = coder.tell();
            changed |= current;
        }
        *value = current as i32;
        logp = if transient { 4 } else { 5 };
    }
    let table = &TF_SELECT[lm as usize];
    let base = 4 * transient as usize;
    let select = if reserved && table[base + changed] != table[base + 2 + changed] {
        coder.bit(false, 1)? as usize
    } else {
        0
    };
    for value in &mut result[start..end] {
        *value = table[base + 2 * select + *value as usize];
    }
    Ok(result)
}

fn dynamic_allocation(
    coder: &mut Coder<'_, '_>,
    lm: u8,
    start: usize,
    end: usize,
    total_bits: u32,
    caps: &[i32; BANDS],
) -> Result<([i32; BANDS], u8), CodecError> {
    let mut budget = (total_bits << 3) as i32;
    let mut tell = coder.tell_frac() as i32;
    let mut logp = 6;
    let mut offsets = [0; BANDS];
    for i in start..end {
        let width = ((EBANDS[i + 1] - EBANDS[i]) as i32) << lm;
        let quanta = (width << 3).min(48.max(width));
        let mut loop_logp = logp;
        let mut boost = 0;
        while tell + (loop_logp << 3) < budget && boost < caps[i] {
            let flag = coder.bit(false, loop_logp as u32)?;
            tell = coder.tell_frac() as i32;
            if !flag {
                break;
            }
            boost += quanta;
            budget -= quanta;
            loop_logp = 1;
        }
        offsets[i] = boost;
        if boost > 0 {
            logp = (logp - 1).max(2);
        }
    }
    let trim = if tell + 48 <= budget {
        coder.icdf(5, &Icdf8::new(&TRIM_ICDF, 7)?)? as u8
    } else {
        5
    };
    Ok((offsets, trim))
}

/// In-place generic fixed-point pitch postfilter. Buffer contains sufficient
/// past samples before `start`; callers validate periods through bitstream syntax.
fn comb_filter(signal: &mut [i32], start: usize, n: usize, old: Postfilter, new: Postfilter) {
    if old.gain == 0 && new.gain == 0 {
        return;
    }
    const GAINS: [[i16; 3]; 3] = [[10048, 7112, 4248], [15200, 8784, 0], [26208, 3280, 0]];
    let t0 = old.period.max(15);
    let t1 = new.period.max(15);
    let g0 = GAINS[old.tapset].map(|g| mul16_16_p15(old.gain, g) as i16);
    let g1 = GAINS[new.tapset].map(|g| mul16_16_p15(new.gain, g) as i16);
    let overlap = if old.gain == new.gain && t0 == t1 && old.tapset == new.tapset {
        0
    } else {
        OVERLAP.min(n)
    };
    #[expect(
        clippy::needless_range_loop,
        reason = "Indexing the window keeps the filter state in registers on ARM and RV32"
    )]
    for i in 0..overlap {
        let p = start + i;
        let fade = mul16_16_q15(WINDOW[i], WINDOW[i]) as i16;
        let reverse = i16::MAX - fade;
        let mut value = signal[p];
        for (period, gains, amount) in [(t0, g0, reverse), (t1, g1, fade)] {
            value = value.wrapping_add(mul16_32_q15(mul16_16_q15(amount, gains[0]) as i16, signal[p - period]));
            value = value.wrapping_add(mul16_32_q15(
                mul16_16_q15(amount, gains[1]) as i16,
                signal[p - period + 1].wrapping_add(signal[p - period - 1]),
            ));
            value = value.wrapping_add(mul16_32_q15(
                mul16_16_q15(amount, gains[2]) as i16,
                signal[p - period + 2].wrapping_add(signal[p - period - 2]),
            ));
        }
        signal[p] = value.wrapping_sub(3).clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
    }
    if new.gain != 0 {
        for i in overlap..n {
            let p = start + i;
            let mut value = signal[p].wrapping_add(mul16_32_q15(g1[0], signal[p - t1]));
            value = value.wrapping_add(mul16_32_q15(g1[1], signal[p - t1 + 1].wrapping_add(signal[p - t1 - 1])));
            value = value.wrapping_add(mul16_32_q15(g1[2], signal[p - t1 + 2].wrapping_add(signal[p - t1 - 2])));
            signal[p] = value.wrapping_sub(1).clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
        }
    }
}

/// A compact mono CELT encoder with fixed, valid coding decisions.
/// Output buffer length determines the exact packet budget, including the TOC.
pub struct MonoEncoder {
    sample_rate: u32,
    upsample: usize,
    bandwidth: Bandwidth,
    overlap: [i32; OVERLAP],
    preemphasis_memory: i32,
    old_energy: [i32; BANDS],
    rng: u32,
    previous_bands: usize,
}

impl MonoEncoder {
    pub fn new(sample_rate: u32) -> Result<Self, CodecError> {
        let upsample = rate_factor(sample_rate)?;
        let bandwidth = match sample_rate {
            8000 => Bandwidth::Narrowband,
            12000 | 16000 => Bandwidth::Wideband,
            24000 => Bandwidth::Superwideband,
            _ => Bandwidth::Fullband,
        };
        Ok(Self {
            sample_rate,
            upsample,
            bandwidth,
            overlap: [0; OVERLAP],
            preemphasis_memory: 0,
            old_energy: [0; BANDS],
            rng: 0,
            previous_bands: 0,
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>, sample_rate: u32) -> Result<&mut Self, CodecError> {
        let upsample = rate_factor(sample_rate)?;
        let bandwidth = match sample_rate {
            8000 => Bandwidth::Narrowband,
            12000 | 16000 => Bandwidth::Wideband,
            24000 => Bandwidth::Superwideband,
            _ => Bandwidth::Fullband,
        };

        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).sample_rate).write(sample_rate);
            core::ptr::addr_of_mut!((*ptr).upsample).write(upsample);
            core::ptr::addr_of_mut!((*ptr).bandwidth).write(bandwidth);
            core::ptr::addr_of_mut!((*ptr).overlap).write([0; OVERLAP]);
            core::ptr::addr_of_mut!((*ptr).preemphasis_memory).write(0);
            core::ptr::addr_of_mut!((*ptr).old_energy).write([0; BANDS]);
            core::ptr::addr_of_mut!((*ptr).rng).write(0);
            core::ptr::addr_of_mut!((*ptr).previous_bands).write(0);
            Ok(slot.assume_init_mut())
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.sample_rate).expect("validated sample rate");
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn final_range(&self) -> u32 {
        self.rng
    }
    pub fn bandwidth(&self) -> Bandwidth {
        self.bandwidth
    }
    pub fn set_bandwidth(&mut self, bandwidth: Bandwidth) -> Result<(), CodecError> {
        bandwidth_end(bandwidth)?;
        self.bandwidth = bandwidth;
        Ok(())
    }

    /// Encode 2.5/5/10/20 ms of mono PCM into one complete Opus packet.
    /// Packet storage must be 3..=1276 bytes; its entire length is emitted.
    /// The initial profile uses intra energies, long windows, neutral trim,
    /// no dynamic boost and no pitch prefilter, without claiming upstream
    /// encoder decision equivalence or its quality at a given bitrate.
    pub fn encode(&mut self, pcm: &[i16], packet: &mut [u8], scratch: &mut CodecScratch) -> Result<usize, CodecError> {
        let n = pcm
            .len()
            .checked_mul(self.upsample)
            .ok_or(CodecError::UnsupportedFrameSize)?;
        let lm = frame_lm(n)?;
        if packet.len() < 3 {
            return Err(CodecError::BufferTooSmall);
        }
        if packet.len() > 1276 {
            return Err(CodecError::PacketTooLarge);
        }
        let end = bandwidth_end(self.bandwidth)?;
        let bandwidth_code = match self.bandwidth {
            Bandwidth::Narrowband => 0,
            Bandwidth::Wideband => 1,
            Bandwidth::Superwideband => 2,
            Bandwidth::Fullband => 3,
            _ => unreachable!(),
        };
        packet[0] = 0x80 | (bandwidth_code << 5) | (lm << 3);
        let packet_length = packet.len();
        let mut encoder = RangeEncoder::new(&mut packet[1..])?;
        let total_bits = ((packet_length - 1) * 8) as u32;
        scratch.input[..OVERLAP].copy_from_slice(&self.overlap);
        let mut memory = self.preemphasis_memory;
        let input = &mut scratch.input[OVERLAP..OVERLAP + n];
        if self.upsample == 1 {
            for (&sample, out) in pcm.iter().zip(input) {
                let sample = (sample as i32) << 12;
                *out = sample.wrapping_sub(memory);
                memory = mul16_32_q15(PREEMPHASIS, sample);
            }
        } else {
            // Between input samples the upsampler inserts zeros. Only the
            // first is affected by the previous sample's pre-emphasis.
            for (&sample, group) in pcm.iter().zip(input.chunks_exact_mut(self.upsample)) {
                let sample = (sample as i32) << 12;
                group[0] = sample.wrapping_sub(memory);
                group[1] = mul16_32_q15(PREEMPHASIS, sample).wrapping_neg();
                group[2..].fill(0);
                memory = 0;
            }
        }
        self.preemphasis_memory = memory;
        self.overlap.copy_from_slice(&scratch.input[n..n + OVERLAP]);
        transform::mdct_forward(
            &scratch.input[..n + OVERLAP],
            &mut scratch.frequency[..n],
            3 - lm,
            1,
            &mut scratch.transform,
        )?;
        if self.upsample != 1 {
            for value in &mut scratch.frequency[..n / self.upsample] {
                *value = value.wrapping_mul(self.upsample as i32);
            }
            scratch.frequency[n / self.upsample..n].fill(0);
        }
        let mut energies = [0i32; BANDS];
        let mut log_energy = [0i32; BANDS];
        let mut error = [0i32; BANDS];
        bands::compute_band_energies(&scratch.frequency[..n], &mut energies, end, lm)?;
        bands::normalise_bands(&scratch.frequency[..n], &mut scratch.normalized[..n], &energies, end, lm)?;
        energy::amp2log2(&energies, &mut log_energy, end, end, 1)?;
        // Even digital silence uses the ordinary spectral syntax in this lean
        // encoder. This avoids a separate DTX policy while remaining valid Opus.
        encoder.bit_logp(false, 15)?;
        if encoder.tell() + 16 <= total_bits {
            encoder.bit_logp(false, 1)?;
        }
        if lm > 0 && encoder.tell() + 3 <= total_bits {
            encoder.bit_logp(false, 3)?;
        }
        let intra = encoder.tell() + 3 <= total_bits;
        // quant_coarse_energy_pass writes the intra bit when the budget allows it.
        let decay = ((packet_length - 1).min(128) as i32) << 21;
        energy::quant_coarse_energy_pass(
            &log_energy,
            &mut self.old_energy,
            &mut error,
            0,
            end,
            total_bits,
            &mut encoder,
            1,
            lm as usize,
            intra,
            decay,
            false,
        )?;
        let tf_res = tf_resolution(&mut Coder::Encode(&mut encoder), lm, false, 0, end, total_bits)?;
        let spread = 2;
        if encoder.tell() + 4 <= total_bits {
            encoder.icdf(spread as usize, &Icdf8::new(&SPREAD_ICDF, 5)?)?;
        }
        let caps = rate::init_caps(lm, 1)?;
        let (offsets, trim) = dynamic_allocation(&mut Coder::Encode(&mut encoder), lm, 0, end, total_bits, &caps)?;
        let bits = (total_bits << 3) as i32 - encoder.tell_frac() as i32 - 1;
        let mut allocation = Allocation::default();
        rate::allocate(
            &mut Coder::Encode(&mut encoder),
            AllocationConfig {
                start: 0,
                end,
                channels: 1,
                lm,
                trim,
                total: bits,
                previous_bands: self.previous_bands,
                signal_bandwidth: end - 1,
            },
            &offsets,
            &caps,
            &mut allocation,
        )?;
        self.previous_bands = if self.previous_bands == 0 {
            allocation.coded_bands
        } else {
            allocation
                .coded_bands
                .clamp(self.previous_bands - 1, self.previous_bands + 1)
        };
        energy::quant_fine_energy(
            &mut self.old_energy,
            &mut error,
            0,
            end,
            None,
            &allocation.fine_bits,
            &mut encoder,
            1,
        )?;
        let config = BandConfig {
            start: 0,
            end,
            lm,
            short_blocks: false,
            spread,
            tf_res,
            total_bits: (total_bits << 3) as i32,
            balance: allocation.balance,
            coded_bands: allocation.coded_bands,
            avoid_split_noise: false,
        };
        let mut collapse = [0u8; BANDS];
        bands::quant_all_bands(
            &mut Coder::Encode(&mut encoder),
            &config,
            &mut scratch.normalized[..n],
            &allocation.bits,
            &mut collapse,
            &mut self.rng,
            &mut scratch.bands,
        )?;
        let remaining = total_bits as i32 - encoder.tell() as i32;
        energy::quant_energy_finalise(
            Some(&mut self.old_energy),
            &mut error,
            0,
            end,
            &allocation.fine_bits,
            &allocation.fine_priority,
            remaining,
            &mut encoder,
            1,
        )?;
        self.rng = encoder.snapshot().rng;
        if encoder.tell() > total_bits {
            return Err(CodecError::CorruptPayload);
        }
        encoder.done()?;
        Ok(packet_length)
    }
}
