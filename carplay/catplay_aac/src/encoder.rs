//! Native fixed-point PCM-to-AAC-LC/ELD encoder with bounded work storage.
//!
//! Analysis, transforms, quantization and noiseless coding use FDK algorithms.
//! The rate controller checks the exact payload size before accepting a
//! candidate. It omits the original encoder's full perceptual-entropy reservoir
//! and afterburner. Each frame produces one raw access unit. [`crate::transport`]
//! provides ASC, ADTS and LATM/LOAS.

use crate::{
    channel_writer::{self, ChannelData, ChannelError, ElementOptions, IcsInfo},
    config::{Config, ConfigError, Profile},
    psy::{AnalysisResult, Analyzer, PsyError},
    quantize::{self, QuantizeError},
    scalefactors::{self, ScaleFactorError, ScaleFactorScratch, ScaleFactors},
    sections::{self, BandLayout, SectionError, SectionPlan, SectionScratch},
    transport::{self, TransportError},
};

#[derive(Clone, Copy, Debug)]
pub struct EncoderSettings {
    pub config: Config,
    /// Maximum average raw-payload bitrate; transport overhead is separate.
    pub bitrate: u32,
    /// Zero selects a conservative bitrate-dependent passband. Otherwise Hz.
    pub bandwidth_hz: u32,
    /// Original FDK per-band analysis-by-synthesis gain refinement.
    pub refine_quantizer: bool,
    /// Original fixed-point temporal-noise-shaping analysis and filtering.
    pub temporal_noise_shaping: bool,
    pub dead_zone: bool,
}
impl EncoderSettings {
    pub const fn new(config: Config, bitrate: u32) -> Self {
        Self {
            config,
            bitrate,
            bandwidth_hz: 0,
            refine_quantizer: true,
            temporal_noise_shaping: true,
            dead_zone: false,
        }
    }

    fn validated(mut self) -> Result<Self, EncodeError> {
        let config = self.config.validate()?;
        let channels = u32::from(config.channels);
        let numerator = u64::from(self.bitrate) * config.frame_length as u64;
        let denominator = u64::from(config.sample_rate) * 8;
        if self.bitrate < 8000 * channels
            || self.bitrate > 512000 * channels
            || numerator / denominator < 16 * u64::from(channels)
            || numerator.div_ceil(denominator) > 768 * u64::from(channels)
        {
            return Err(EncodeError::InvalidBitrate);
        }
        if self.bandwidth_hz == 0 {
            self.bandwidth_hz = (self.bitrate / channels / 4)
                .max(4000)
                .min(config.sample_rate / 2);
        }
        if self.bandwidth_hz > config.sample_rate / 2 {
            return Err(EncodeError::InvalidBandwidth);
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError {
    Configuration(ConfigError),
    InvalidBitrate,
    InvalidBandwidth,
    InvalidInput,
    OutputTooSmall,
    BudgetTooSmall,
    InvalidGain,
    Analysis(PsyError),
    Quantize(QuantizeError),
    ScaleFactors(ScaleFactorError),
    Sections(SectionError),
    Channel(ChannelError),
    Transport(TransportError),
}
impl From<ConfigError> for EncodeError {
    fn from(v: ConfigError) -> Self {
        Self::Configuration(v)
    }
}
impl From<PsyError> for EncodeError {
    fn from(v: PsyError) -> Self {
        Self::Analysis(v)
    }
}
impl From<QuantizeError> for EncodeError {
    fn from(v: QuantizeError) -> Self {
        Self::Quantize(v)
    }
}
impl From<ScaleFactorError> for EncodeError {
    fn from(v: ScaleFactorError) -> Self {
        Self::ScaleFactors(v)
    }
}
impl From<SectionError> for EncodeError {
    fn from(v: SectionError) -> Self {
        Self::Sections(v)
    }
}
impl From<ChannelError> for EncodeError {
    fn from(v: ChannelError) -> Self {
        Self::Channel(v)
    }
}
impl From<TransportError> for EncodeError {
    fn from(v: TransportError) -> Self {
        Self::Transport(v)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameInfo {
    pub bytes: usize,
    pub budget_bytes: usize,
    pub quantizer_iterations: u8,
    pub short_channels: u8,
    pub tns_filters: u8,
    pub global_gains: [u8; 2],
}

// Two slots let the controller retain a fitting trial while probing a
// finer gain. The first spectrum doubles as the PCM deinterleave buffer.
struct Candidate {
    quantized: [[i16; 1024]; 2],
    plans: [SectionPlan; 2],
    ics: [IcsInfo; 2],
    gains: [u8; 2],
}

impl Candidate {
    const fn new() -> Self {
        Self {
            quantized: [[0; 1024]; 2],
            plans: [SectionPlan::new(), SectionPlan::new()],
            ics: [IcsInfo::long(0); 2],
            gains: [100; 2],
        }
    }
}

/// Large work buffers are explicitly caller-owned and reusable across streams.
pub struct EncodeScratch {
    pub analysis: [AnalysisResult; 2],
    candidates: [Candidate; 2],
    factors: [ScaleFactors; 2],
    section: SectionScratch,
    scale: ScaleFactorScratch,
}
impl EncodeScratch {
    pub fn new() -> Self {
        Self {
            analysis: [AnalysisResult::default(), AnalysisResult::default()],
            candidates: [Candidate::new(), Candidate::new()],
            factors: [ScaleFactors::new(), ScaleFactors::new()],
            section: SectionScratch::new(),
            scale: ScaleFactorScratch::new(),
        }
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).analysis).write([AnalysisResult::default(), AnalysisResult::default()]);
            for i in 0..2 {
                let candidate = core::ptr::addr_of_mut!((*ptr).candidates[i]);
                core::ptr::addr_of_mut!((*candidate).quantized).write([[0; 1024]; 2]);
                core::ptr::addr_of_mut!((*candidate).plans).write([SectionPlan::new(), SectionPlan::new()]);
                core::ptr::addr_of_mut!((*candidate).ics).write([IcsInfo::long(0); 2]);
                core::ptr::addr_of_mut!((*candidate).gains).write([100; 2]);
            }
            core::ptr::addr_of_mut!((*ptr).factors).write([ScaleFactors::new(), ScaleFactors::new()]);
            core::ptr::addr_of_mut!((*ptr).section).write(SectionScratch::new());
            core::ptr::addr_of_mut!((*ptr).scale).write(ScaleFactorScratch::new());
            slot.assume_init_mut()
        }
    }
}
impl Default for EncodeScratch {
    fn default() -> Self {
        Self::new()
    }
}

// Estimate spectral entropy from the sum of square roots already used
// for scale factors. Model short codes and escape tails separately.
struct Entropy {
    bands: [(i16, u16); 2 * sections::MAX_GROUPED_BANDS],
    count: usize,
}

impl Entropy {
    fn add(&mut self, a: &AnalysisResult, f: &ScaleFactors, scale: &ScaleFactorScratch) {
        const LOG_WIDTH: [u8; 257] = {
            let mut table = [0; 257];
            let mut i = 1u32;
            while i <= 256 {
                let shift = i.ilog2();
                table[i as usize] = (16 * (shift + 2) + ((i << 4) >> shift) - 16) as u8;
                i += 1;
            }
            table
        };
        for b in 0..a.band_count {
            if a.energy_ld[b] <= a.threshold_ld[b] {
                continue;
            }
            let width = a.offsets[b + 1] - a.offsets[b];
            // Layout validation guarantees multiples of four. Undo the
            // six-bit normalization and approximate log2(mean sqrt) in Q4.
            let mean_root = (scale.form_factor_ld[b] >> 21) + 96 - i32::from(LOG_WIDTH[width / 4]);
            let level = ((3 * mean_root) >> 1) - 3 * (f.global_gain - f.values[b]);
            self.bands[self.count] = (level as i16, width as u16);
            self.count += 1;
        }
    }

    fn predict(&self, budget: usize, channels: usize) -> i32 {
        if self.count == 0 {
            return -192;
        }
        // Approximate side information in bits. Only the exact count
        // below may accept a packet, even if the estimate is far off.
        let target = (budget as i32 * 8 - 7 * self.count as i32 - 40 * channels as i32) * 16;
        let mut delta = 0;
        for step in [32, 16, 8, 4, 2, 1] {
            let mut cost = 0;
            for &(level, width) in &self.bands[..self.count] {
                // log2 of the quantized magnitude in Q4. One gain
                // step changes it by -3/16 after the 3/4 power.
                let q = level as i32 - 3 * delta;
                cost += (q + 32).max(2 * q).max(0) * width as i32;
            }
            delta += if cost > target { step } else { -step };
        }
        delta
    }
}

pub struct Encoder {
    settings: EncoderSettings,
    analyzers: [Analyzer; 2],
    byte_remainder: u32,
    previous_delta: i32,
    info: FrameInfo,
}
impl Encoder {
    pub fn new(config: Config, bitrate: u32) -> Result<Self, EncodeError> {
        Self::with_settings(EncoderSettings::new(config, bitrate))
    }
    pub fn with_settings(settings: EncoderSettings) -> Result<Self, EncodeError> {
        let settings = settings.validated()?;
        let config = settings.config;
        let channels = u32::from(config.channels);
        let mono = Config { channels: 1, ..config };
        let mut analyzers = [
            Analyzer::new(mono, settings.bitrate / channels, settings.bandwidth_hz)?,
            Analyzer::new(mono, settings.bitrate / channels, settings.bandwidth_hz)?,
        ];
        for analyzer in &mut analyzers {
            analyzer.set_tns_enabled(settings.temporal_noise_shaping);
        }
        Ok(Self {
            settings,
            analyzers,
            byte_remainder: 0,
            previous_delta: 0,
            info: FrameInfo::default(),
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>, config: Config, bitrate: u32) -> Result<&mut Self, EncodeError> {
        Self::init_in_place_with_settings(slot, EncoderSettings::new(config, bitrate))
    }

    /// Initialize caller-owned storage with explicit encoder settings.
    pub fn init_in_place_with_settings(
        slot: &mut core::mem::MaybeUninit<Self>,
        settings: EncoderSettings,
    ) -> Result<&mut Self, EncodeError> {
        let settings = settings.validated()?;
        let config = settings.config;
        let channels = u32::from(config.channels);
        let mono = Config { channels: 1, ..config };
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).settings).write(settings);
            for index in 0..2 {
                // The destination is MaybeUninit storage, so this creates no reference
                // to an Analyzer until its own constructor initializes every field.
                let analyzer_slot = &mut *core::ptr::addr_of_mut!((*ptr).analyzers[index]).cast::<core::mem::MaybeUninit<Analyzer>>();
                let analyzer = Analyzer::init_in_place(analyzer_slot, mono, settings.bitrate / channels, settings.bandwidth_hz)?;
                analyzer.set_tns_enabled(settings.temporal_noise_shaping);
            }
            core::ptr::addr_of_mut!((*ptr).byte_remainder).write(0);
            core::ptr::addr_of_mut!((*ptr).previous_delta).write(0);
            core::ptr::addr_of_mut!((*ptr).info).write(FrameInfo::default());
            Ok(slot.assume_init_mut())
        }
    }

    pub fn config(&self) -> Config {
        self.settings.config
    }
    pub fn settings(&self) -> EncoderSettings {
        self.settings
    }
    pub fn frame_samples(&self) -> usize {
        self.config().samples_per_frame()
    }
    pub fn last_frame_info(&self) -> FrameInfo {
        self.info
    }
    pub fn reset(&mut self) {
        for analyzer in &mut self.analyzers {
            analyzer.reset()
        }
        self.byte_remainder = 0;
        self.previous_delta = 0;
        self.info = FrameInfo::default();
    }
    pub fn maximum_packet_bytes(&self) -> usize {
        (u64::from(self.settings.bitrate) * self.config().frame_length as u64).div_ceil(u64::from(self.config().sample_rate) * 8) as usize
    }
    pub fn audio_specific_config(&self, output: &mut [u8]) -> Result<usize, EncodeError> {
        Ok(transport::encode_asc(self.config(), output)?)
    }

    /// Encode one frame of signed16 PCM, interleaved when stereo. Input length
    /// and conservative output capacity are checked before analysis advances.
    /// A later internal coding error requires reset before reusing the stream.
    pub fn encode(&mut self, pcm: &[i16], output: &mut [u8], scratch: &mut EncodeScratch) -> Result<usize, EncodeError> {
        let config = self.config();
        let channels = config.channels as usize;
        let n = config.frame_length;
        if pcm.len() != self.frame_samples() {
            return Err(EncodeError::InvalidInput);
        }
        if output.len() < self.maximum_packet_bytes() {
            return Err(EncodeError::OutputTooSmall);
        }
        let numerator = u64::from(self.settings.bitrate) * n as u64 + u64::from(self.byte_remainder);
        let denominator = u64::from(config.sample_rate) * 8;
        let budget = (numerator / denominator) as usize;
        // For small payloads section boundaries and headers dominate.
        // Keep the wider search there, including its non-monotone tail.
        let small = budget < 64 * channels;
        let mut entropy = Entropy {
            bands: [(0, 0); 2 * sections::MAX_GROUPED_BANDS],
            count: 0,
        };
        let mut min_delta = i32::MIN;
        for ch in 0..channels {
            let input = if channels == 1 {
                pcm
            } else {
                let input = &mut scratch.candidates[0].quantized[ch][..n];
                for (out, pair) in input.iter_mut().zip(pcm.as_chunks::<2>().0) {
                    *out = pair[ch];
                }
                input
            };
            self.analyzers[ch].analyze(input, &mut scratch.analysis[ch])?;
        }
        let mut options = ElementOptions::default();
        if config.profile == Profile::Eld && channels == 2 && correlated_stereo(&mut scratch.analysis, n) {
            options.ms = channel_writer::MsMask::All;
        }
        for ch in 0..channels {
            let analysis = &mut scratch.analysis[ch];
            let layout = BandLayout {
                offsets: &analysis.offsets[..=analysis.band_count],
                bands_per_group: analysis.bands_per_group,
                max_sfb_per_group: analysis.ics.max_sfb as usize,
                short: analysis.ics.short(),
            };
            scalefactors::estimate_inner::<false>(
                &mut analysis.spectrum[..n],
                layout,
                &analysis.energy_ld,
                &analysis.threshold_ld,
                scalefactors::QuantizerOptions {
                    refine: self.settings.refine_quantizer,
                    dead_zone: self.settings.dead_zone,
                },
                &mut scratch.factors[ch],
                &mut scratch.scale,
            )?;
            // The masking decision is immutable for all trials. Every
            // successful pass overwrites every audible coefficient.
            for slot in &mut scratch.candidates {
                slot.quantized[ch][..n].fill(0);
            }
            let factors = &scratch.factors[ch];
            let maximum = factors.values[..analysis.band_count]
                .iter()
                .copied()
                .max()
                .unwrap_or(0);
            min_delta = min_delta.max(maximum - factors.global_gain - 256);
            if !small {
                entropy.add(analysis, &scratch.factors[ch], &scratch.scale);
            }
        }
        let mut iterations = 0u8;
        // Queries depend only on this frame's immutable analysis and factors.
        // A fitting gain replaces the current best only when finer. This
        // also handles a cache hit in the non-monotone neighborhood.
        let mut best = i32::MAX;
        let mut slot = 0;
        let mut cache = [(0i32, 0usize); 32];
        let mut cached = 0usize;
        let mut cost = |delta: i32, work: &mut EncodeScratch| -> Result<usize, EncodeError> {
            iterations = iterations.saturating_add(1);
            if delta < min_delta {
                return Ok(usize::MAX);
            }
            if let Some(&(_, bits)) = cache[..cached].iter().find(|&&(key, _)| key == delta) {
                return Ok(bits);
            }
            let bits = match prepare_candidate(config, self.settings.dead_zone, delta, work, budget, slot, options) {
                Err(EncodeError::Quantize(QuantizeError::QuantizerOverflow)) | Err(EncodeError::InvalidGain) => Ok(usize::MAX),
                other => other,
            }?;
            if bits <= budget && delta < best {
                best = delta;
                slot ^= 1;
            }
            if cached < cache.len() {
                cache[cached] = (delta, bits);
                cached += 1;
            }
            Ok(bits)
        };
        let initial = if small {
            self.previous_delta.clamp(-128, 128)
        } else {
            entropy.predict(budget, channels)
        };
        let initial_cost = cost(initial, scratch)?;
        let (mut bad, mut good);
        if initial_cost > budget {
            bad = initial;
            let mut step = if small { 4 } else { 1 };
            loop {
                let next = (initial + step).min(192);
                if cost(next, scratch)? <= budget {
                    good = next;
                    break;
                }
                bad = next;
                if next == 192 {
                    return Err(EncodeError::BudgetTooSmall);
                }
                step *= 2;
            }
        } else {
            good = initial;
            let mut step = if small { 4 } else { 1 };
            loop {
                let next = (initial - step).max(-192);
                if cost(next, scratch)? > budget {
                    bad = next;
                    break;
                }
                good = next;
                if next == -192 {
                    bad = next - 1;
                    break;
                }
                step *= 2;
            }
        }
        while good - bad > 1 {
            let middle = bad + (good - bad) / 2;
            if cost(middle, scratch)? <= budget {
                good = middle
            } else {
                bad = middle
            }
        }
        if small {
            for trial in ((good - 4).max(-192)..good).rev() {
                if cost(trial, scratch)? <= budget {
                    good = trial
                }
            }
        }
        let expected = cost(good, scratch)?;
        debug_assert_eq!(good, best);
        let winner = &scratch.candidates[slot ^ 1];
        if expected > budget {
            return Err(EncodeError::BudgetTooSmall);
        }
        let data = channels_for(config, scratch, winner);
        // The freshly prepared plan already supplied the exact byte count.
        // The caller provided maximum_packet_bytes(), and expected <= budget.
        let mut writer = crate::bitwriter::PacketWriter::new(output);
        channel_writer::write_access_unit(&mut writer, config.profile, &data[..channels], options)?;
        let bytes = writer.finish().map_err(ChannelError::from)?;
        debug_assert_eq!(bytes, expected);
        self.byte_remainder = (numerator % denominator) as u32;
        self.previous_delta = good;
        self.info = FrameInfo {
            bytes,
            budget_bytes: budget,
            quantizer_iterations: iterations,
            short_channels: data[..channels].iter().filter(|v| v.ics.short()).count() as u8,
            tns_filters: data[..channels]
                .iter()
                .filter_map(|v| v.tns)
                .flat_map(|v| v.windows.iter())
                .map(|v| v.filter_count)
                .sum(),
            global_gains: winner.gains,
        };
        // Mono leaves the unused gain unchanged when scratch is reused.
        // Both slots must carry the last selected stereo gain.
        scratch.candidates[slot].gains[1] = self.info.global_gains[1];
        Ok(bytes)
    }
}

// ELD uses one common long window. Compare mid and side at a common
// exponent after TNS. The decoder reconstructs L/R before inverse TNS.
fn correlated_stereo([left, right]: &mut [AnalysisResult; 2], n: usize) -> bool {
    // ELD frames have at most 512 lines. Dropping 12 low bits keeps
    // both L1 norms and the 3:1 comparison within u32 even at full scale.
    let common = left.mdct_scale.max(right.mdct_scale);
    let ls = (common - left.mdct_scale).min(30);
    let rs = (common - right.mdct_scale).min(30);
    let mut mid = 0u32;
    let mut side = 0u32;
    for (&l, &r) in left.spectrum[..n].iter().zip(&right.spectrum[..n]) {
        let l = (l >> ls) >> 12;
        let r = (r >> rs) >> 12;
        mid += (l + r).unsigned_abs();
        side += (l - r).unsigned_abs();
    }
    if mid.max(side) <= 3 * mid.min(side) {
        return false;
    }
    let bands = left.ics.max_sfb.max(right.ics.max_sfb);
    left.ics.max_sfb = bands;
    right.ics.max_sfb = bands;
    for b in 0..bands as usize {
        let lines = left.offsets[b]..left.offsets[b + 1];
        let l = &mut left.spectrum[lines.clone()];
        let r = &mut right.spectrum[lines];
        let mut energy = [0i32; 2];
        for (x, y) in l.iter_mut().zip(r) {
            let a = *x >> (ls + 1);
            let b = *y >> (rs + 1);
            *x = a + b;
            *y = a - b;
            energy[0] = energy[0].saturating_add(crate::fixed::f_mult_div2(*x, *x));
            energy[1] = energy[1].saturating_add(crate::fixed::f_mult_div2(*y, *y));
        }
        // Both components must respect the quieter masking threshold.
        // Energy scales twice as fast as amplitude in the Q25 log domain.
        let threshold = left.threshold_ld[b]
            .saturating_sub(ls << 26)
            .min(right.threshold_ld[b].saturating_sub(rs << 26));
        left.threshold_ld[b] = threshold;
        right.threshold_ld[b] = threshold;
        left.energy_ld[b] = crate::math::calc_ld_data(energy[0].saturating_mul(2));
        right.energy_ld[b] = crate::math::calc_ld_data(energy[1].saturating_mul(2));
    }
    left.mdct_scale = common;
    right.mdct_scale = common;
    true
}

fn prepare_candidate(
    config: Config,
    dead_zone: bool,
    delta: i32,
    scratch: &mut EncodeScratch,
    budget: usize,
    slot: usize,
    options: ElementOptions<'_>,
) -> Result<usize, EncodeError> {
    let candidate = &mut scratch.candidates[slot];
    let channels = config.channels as usize;
    let n = config.frame_length;
    let mut max_sfb = [0usize; 2];
    let mut remaining = budget * 8;
    for (ch, highest_band) in max_sfb[..channels].iter_mut().enumerate() {
        let analysis = &scratch.analysis[ch];
        let factors = &scratch.factors[ch];
        let gain = factors.global_gain + delta;
        // Gains above this bound can only erase the spectrum. Explicit silence
        // avoids an artificial integer-shift bound during rate bracketing.
        if gain > 255 {
            candidate.quantized[ch][..n].fill(0)
        } else {
            // The scale-factor pass validated this layout and zeroed all
            // masked bands. Only quantize audible bands. Scan each group
            // backwards until its highest nonzero band is known.
            let output = &mut candidate.quantized[ch][..n];
            let width = analysis.bands_per_group;
            for start in (0..analysis.band_count).step_by(width) {
                for local in (0..usize::from(analysis.ics.max_sfb)).rev() {
                    let band = start + local;
                    if analysis.energy_ld[band] <= analysis.threshold_ld[band] {
                        continue;
                    }
                    let lines = analysis.offsets[band]..analysis.offsets[band + 1];
                    let quantized = &mut output[lines.clone()];
                    quantize::quantize_lines(gain - factors.values[band], &analysis.spectrum[lines], quantized, dead_zone)?;
                    if local >= *highest_band && quantized.iter().any(|&v| v != 0) {
                        *highest_band = local + 1;
                    }
                }
            }
        }
    }
    // ELD can share the section width even when only one channel is active.
    let active = max_sfb.map(|count| count != 0);
    if config.profile == Profile::Eld && channels == 2 {
        let common = max_sfb[0].max(max_sfb[1]);
        max_sfb = [common; 2];
    }
    for ch in 0..channels {
        let analysis = &scratch.analysis[ch];
        let factors = &scratch.factors[ch];
        let layout = BandLayout {
            offsets: &analysis.offsets[..=analysis.band_count],
            bands_per_group: analysis.bands_per_group,
            max_sfb_per_group: max_sfb[ch],
            short: analysis.ics.short(),
        };
        if !sections::select_with_budget(
            &candidate.quantized[ch][..n],
            layout,
            None,
            &mut candidate.plans[ch],
            &mut scratch.section,
            remaining,
        )? {
            return Ok(usize::MAX);
        }
        let used = candidate.plans[ch].huffman_bits + candidate.plans[ch].side_bits;
        if used > remaining {
            return Ok(usize::MAX);
        }
        remaining -= used;
        let first = candidate.plans[ch].first_scalefactor_band;
        let encoded = factors.global_gain + delta - factors.values[first] + 160 + 4 * analysis.mdct_scale;
        candidate.gains[ch] = if active[ch] {
            u8::try_from(encoded).map_err(|_| EncodeError::InvalidGain)?
        } else {
            100
        };
        candidate.ics[ch] = IcsInfo {
            max_sfb: max_sfb[ch] as u8,
            ..analysis.ics
        };
    }
    let data = channels_for(config, scratch, &scratch.candidates[slot]);
    Ok(channel_writer::candidate_access_unit_bytes(
        config.profile,
        &data[..channels],
        options,
    )?)
}

fn channels_for<'a>(config: Config, scratch: &'a EncodeScratch, candidate: &'a Candidate) -> [ChannelData<'a>; 2] {
    core::array::from_fn(|ch| {
        let a = &scratch.analysis[ch];
        let mut data = ChannelData::new(
            candidate.gains[ch],
            candidate.ics[ch],
            &candidate.plans[ch],
            &scratch.factors[ch].values,
            &candidate.quantized[ch][..config.frame_length],
            &a.offsets[..=a.band_count],
        );
        if candidate.ics[ch].max_sfb != 0 && a.tns.windows.iter().any(|v| v.filter_count != 0) {
            data.tns = Some(&a.tns)
        }
        data
    })
}
