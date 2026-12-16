//! Fixed-point AAC analysis, attack detection, band energies and masking.

use crate::channel_writer::{IcsInfo, TnsData};
use crate::sections::BandLayout;
use crate::{
    config::{Config, Profile},
    fixed::*,
    math, tns_encoder,
    transform::{self, WindowSequence as Seq, WindowShape as Shape},
};

pub const MAX_BANDS: usize = 120;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PsyError {
    InvalidConfiguration,
    InvalidInput,
    Transform(transform::TransformError),
    Tns(tns_encoder::TnsError),
}
impl From<transform::TransformError> for PsyError {
    fn from(v: transform::TransformError) -> Self {
        Self::Transform(v)
    }
}
impl From<tns_encoder::TnsError> for PsyError {
    fn from(v: tns_encoder::TnsError) -> Self {
        Self::Tns(v)
    }
}

/// Caller-owned quantizer input. Only `spectrum[..frame_length]` and band arrays
/// through `band_count` are active. Short spectra are already grouped.
pub struct AnalysisResult {
    pub spectrum: [i32; 1024],
    pub mdct_scale: i32,
    pub ics: IcsInfo,
    pub offsets: [usize; MAX_BANDS + 1],
    pub band_count: usize,
    pub bands_per_group: usize,
    pub group_lengths: [u8; 8],
    pub group_count: usize,
    pub energy: [i32; MAX_BANDS],
    pub threshold: [i32; MAX_BANDS],
    pub energy_ld: [i32; MAX_BANDS],
    pub threshold_ld: [i32; MAX_BANDS],
    pub min_snr_ld: [i32; MAX_BANDS],
    pub tns: TnsData,
}
impl Default for AnalysisResult {
    fn default() -> Self {
        Self {
            spectrum: [0; 1024],
            mdct_scale: 0,
            ics: IcsInfo::long(0),
            offsets: [0; 121],
            band_count: 0,
            bands_per_group: 0,
            group_lengths: [0; 8],
            group_count: 0,
            energy: [0; 120],
            threshold: [0; 120],
            energy_ld: [0; 120],
            threshold_ld: [0; 120],
            min_snr_ld: [0; 120],
            tns: TnsData::default(),
        }
    }
}
impl AnalysisResult {
    pub fn layout(&self) -> BandLayout<'_> {
        BandLayout {
            offsets: &self.offsets[..=self.band_count],
            bands_per_group: self.bands_per_group,
            max_sfb_per_group: self.ics.max_sfb as usize,
            short: self.ics.short(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowDecision {
    pub sequence: Seq,
    pub shape: Shape,
    pub group_lengths: [u8; 8],
    pub group_count: usize,
}

/// Original LC high-pass attack detector, including one-frame lookahead and the
/// suggested four-group short-window layout.
#[derive(Clone)]
pub struct BlockSwitch {
    sequence: Seq,
    attack: bool,
    attack_index: usize,
    energy: [i32; 8],
    filtered: [i32; 8],
    accumulated: i32,
    iir: [i32; 2],
    max_window_energy: i32,
}
impl Default for BlockSwitch {
    fn default() -> Self {
        Self::new()
    }
}
impl BlockSwitch {
    pub const fn new() -> Self {
        Self {
            sequence: Seq::Long,
            attack: false,
            attack_index: 0,
            energy: [0; 8],
            filtered: [0; 8],
            accumulated: 0,
            iir: [0; 2],
            max_window_energy: 0,
        }
    }
    pub fn analyze(&mut self, pcm: &[i16]) -> Result<WindowDecision, PsyError> {
        if !matches!(pcm.len(), 960 | 1024) {
            return Err(PsyError::InvalidInput);
        }
        const GROUPS: [[u8; 4]; 8] = [
            [1, 3, 3, 1],
            [1, 1, 3, 3],
            [2, 1, 3, 2],
            [3, 1, 3, 1],
            [3, 1, 1, 3],
            [3, 2, 1, 2],
            [3, 3, 1, 1],
            [3, 3, 1, 1],
        ];
        const NEXT: [[[Seq; 4]; 2]; 2] = [
            [
                [Seq::Long, Seq::Short, Seq::Stop, Seq::Long],
                [Seq::Start, Seq::Short, Seq::Short, Seq::Start],
            ],
            [
                [Seq::Long, Seq::Short, Seq::Short, Seq::Long],
                [Seq::Start, Seq::Short, Seq::Short, Seq::Start],
            ],
        ];
        let old_attack = self.attack;
        let old_index = self.attack_index;
        let old_filtered = self.filtered;
        self.max_window_energy = if old_attack { self.energy[old_index] } else { 0 };
        for (w, input) in pcm.chunks_exact(pcm.len() / 8).enumerate() {
            let (mut raw, mut filtered) = (0u32, 0u32);
            for &sample in input {
                let x = (sample as i32) << 15;
                let t1 = mul_coef_div2(x.wrapping_sub(self.iir[0]), coef(0x609d4952));
                let t2 = mul_coef_div2(self.iir[1], coef(0xbec8b439));
                self.iir = [x, t1.wrapping_sub(t2).wrapping_shl(1)];
                raw = raw.wrapping_add((f_mult_div2(x, x) >> 4) as u32);
                filtered = filtered.wrapping_add((f_mult_div2(self.iir[1], self.iir[1]) >> 4) as u32);
            }
            self.energy[w] = raw.min(i32::MAX as u32) as i32;
            self.filtered[w] = filtered.min(i32::MAX as u32) as i32;
        }
        self.attack = false;
        let mut maximum = 0;
        let mut last = old_filtered[7];
        for i in 0..8 {
            let t = mul_coef_div2(self.accumulated, coef(0x59999980));
            self.accumulated = t
                .wrapping_add(f_mult_div2(0x26666680, last))
                .wrapping_shl(1);
            if mul_coef(self.filtered[i], coef(0x0cccccd0)) > self.accumulated {
                self.attack = true;
                self.attack_index = i;
            }
            last = self.filtered[i];
            maximum = maximum.max(last);
        }
        if maximum < 15625 {
            self.attack = false;
        }
        if !self.attack && old_attack && (old_filtered[7] >> 4) > f_mult(0x50000000, self.filtered[1]) && old_index == 7 {
            self.attack = true;
            self.attack_index = 0;
        }
        self.sequence = NEXT[old_attack as usize][self.attack as usize][self.sequence as usize];
        let mut grouping = [0; 8];
        let count = if self.sequence == Seq::Short {
            grouping[..4].copy_from_slice(&GROUPS[old_index]);
            4
        } else {
            grouping[0] = 1;
            1
        };
        Ok(WindowDecision {
            sequence: self.sequence,
            shape: if matches!(self.sequence, Seq::Long | Seq::Stop) {
                Shape::Kbd
            } else {
                Shape::Sine
            },
            group_lengths: grouping,
            group_count: count,
        })
    }
}

#[derive(Clone)]
struct BandConfig {
    count: usize,
    active: usize,
    offsets: [usize; 52],
    lowpass: usize,
    mask_low: [i32; 51],
    mask_high: [i32; 51],
    pcm_threshold: [i32; 51],
    min_snr: [i32; 51],
    clip_energy: i32,
    tns: tns_encoder::TnsConfig,
}

fn bark_line(lines: usize, line: usize, rate: u32) -> i32 {
    let raw = (line as i32).wrapping_mul(rate as i32);
    let center = match lines {
        1024 => raw << 2,
        128 => raw << 5,
        512 => raw << 3,
        480 => f_mult(raw, 0x44444444) << 4,
        // FDK's original initializer omits the 960/120 raster. Use its same
        // rational fixed-point frequency normalization for those AAC-LC sizes.
        960 => f_mult(raw, 0x44444444) << 3,
        120 => f_mult(raw, 0x44444444) << 6,
        _ => 0,
    };
    let a = math::atan(f_mult(center, 0x45e7b273));
    let b = math::atan(f_mult(center, 0x639d5e4a).wrapping_shl(2));
    f_mult(0x35333333, b).wrapping_add(f_mult(0x1c000000, f_mult(a, a)))
}
fn mask_factor(db: i32) -> i32 {
    let (m, e) = math::power(0x50000000, 4, db.wrapping_neg(), 8);
    let e = e.clamp(-31, 31);
    if e > 0 && m > (i32::MAX >> e) {
        i32::MAX
    } else {
        scale_value(m, e)
    }
}
impl BandConfig {
    fn new(config: Config, short: bool, bitrate: u32, bandwidth: u32) -> Result<Self, PsyError> {
        let source = crate::decoder_tables::band_offsets(config, short).ok_or(PsyError::InvalidConfiguration)?;
        let count = source.len() - 1;
        let mut offsets = [0; 52];
        for (i, &v) in source.iter().enumerate() {
            offsets[i] = v as usize;
        }
        let lines = config.frame_length / if short { 8 } else { 1 };
        let lowpass = (((2 * bandwidth as u64 * lines as u64) / config.sample_rate as u64) as usize).min(lines);
        let active = source[..count]
            .iter()
            .take_while(|&&v| (v as usize) < lowpass)
            .count()
            .max(1);
        let tns = tns_encoder::TnsConfig::new(config, bitrate, short, &offsets[..=count], active)?;
        let mut out = Self {
            count,
            active,
            offsets,
            lowpass,
            mask_low: [0; 51],
            mask_high: [0; 51],
            pcm_threshold: [0; 51],
            min_snr: [0; 51],
            clip_energy: 0x773593ff >> if short { 6 } else { 0 },
            tns,
        };
        let mut bark = [0; 51];
        for i in 0..out.count {
            bark[i] = ((bark_line(lines, out.offsets[i], config.sample_rate) >> 1)
                + (bark_line(lines, out.offsets[i + 1], config.sample_rate) >> 1))
                .min(0x30000000);
            out.pcm_threshold[i] = (out.offsets[i + 1] - out.offsets[i]) as i32 * 0x00547062;
            if i > 0 {
                let d = bark[i] - bark[i - 1];
                out.mask_high[i] = mask_factor(f_mult(0x30000000, d));
                out.mask_low[i - 1] = mask_factor(f_mult(0x60000000, d));
            }
        }
        let (bfac, be) = math::div_norm(
            bark_line(lines, out.offsets[out.active], config.sample_rate).min(0x30000000),
            0x32000000,
        );
        let qbfac = 31 - be;
        let (mut pe, pe_e) = math::div_norm(bitrate as i32, config.sample_rate as i32);
        let mut qpe = 31 - pe_e;
        pe = f_mult(pe, 0x4b851eb8);
        qpe -= 1;
        pe = f_mult(pe, 0x624dd2f2);
        qpe += 5;
        match lines {
            1024 => qpe -= 10,
            128 => qpe -= 7,
            512 => qpe -= 9,
            480 => {
                qpe -= 9;
                pe = f_mult(pe, 0x78000000);
            }
            960 => {
                qpe -= 10;
                pe = f_mult(pe, 0x78000000);
            }
            120 => {
                qpe -= 7;
                pe = f_mult(pe, 0x78000000);
            }
            _ => {}
        }
        if short {
            pe = f_mult(pe, 0x60000000);
            qpe -= 1;
        }
        let (part, div_e) = math::div_norm(pe, bfac);
        let qpart = qpe - qbfac + 31 - div_e;
        for i in 0..out.active {
            let width = bark_line(lines, out.offsets[i + 1], config.sample_rate) - bark_line(lines, out.offsets[i], config.sample_rate);
            let p = f_mult(part, width);
            let (mut p, e) = math::div_norm(p, (out.offsets[i + 1] - out.offsets[i]) as i32);
            let q = qpart + 25 - 31 + 31 - e;
            let (m, e) = math::power2(p, 31 - q);
            p = m;
            let qtmp = 31 - e;
            let mut qsnr = qtmp.min(30);
            p = scale_value(p, qsnr - qtmp);
            let onepoint = if 31 - qsnr > 31 { 0 } else { 0x60000000i32 >> (31 - qsnr) };
            let mut snr = (p >> 1) - onepoint;
            qsnr -= 1;
            let one = if qsnr > 0 { 1i32.wrapping_shl(qsnr as u32) } else { 0 };
            snr = snr.max(one);
            if one == 0 || snr == 0 {
                out.min_snr[i] = math::calc_ld_data(0x003126e9 << 1);
                continue;
            }
            let (m, e) = math::div_norm(one, snr);
            snr = m;
            let qsnr = 31 - e;
            if qsnr > 30 {
                snr >>= (qsnr - 30).min(31);
            }
            snr = snr.clamp(0x003126e9, 0x33333333);
            out.min_snr[i] = math::calc_ld_data(snr << 1);
        }
        Ok(out)
    }
}

/// Per-band normalization before energy accumulation. Inputs must use valid,
/// ascending band boundaries and one output entry per band.
pub fn band_max_scale(spectrum: &[i32], offsets: &[usize], out: &mut [i32]) {
    for (i, band) in offsets.windows(2).enumerate() {
        let maximum = spectrum[band[0]..band[1]]
            .iter()
            .map(|x| x.wrapping_abs())
            .max()
            .unwrap_or(0)
            .max(0);
        out[i] = (crate::fixed::clz(maximum as u32) as i32 - 1).min(30);
    }
}

/// Original FDK energy and Q25 log-energy accumulation; returns the maximum
/// energy at the common `minimum_shift` normalization.
pub fn check_band_energy(
    spectrum: &[i32],
    scales: &[i32],
    offsets: &[usize],
    energy: &mut [i32],
    energy_ld: &mut [i32],
    minimum_shift: i32,
) -> i32 {
    let mut maximum_ld = i32::MIN;
    let mut index = 0;
    for (i, band) in offsets.windows(2).enumerate() {
        let scale = (scales[i] - 4).max(0);
        let mut sum = 0i32;
        for &x in &spectrum[band[0]..band[1]] {
            let x = x.wrapping_shl(scale as u32);
            sum = sum.wrapping_add(f_mult_div2(x, x));
        }
        energy[i] = sum.wrapping_shl(1);
        energy_ld[i] = math::calc_ld_data(energy[i]);
        if energy_ld[i] != i32::MIN {
            energy_ld[i] = energy_ld[i].wrapping_sub(scale * 0x04000000);
        }
        if energy_ld[i] > maximum_ld {
            maximum_ld = energy_ld[i];
            index = i;
        }
    }
    let scale = (scales[index] - 4).max(0);
    scale_value(energy[index], (2 * (minimum_shift - scale)).max(-31))
}

pub fn spreading_max(values: &mut [i32], low: &[i32], high: &[i32]) {
    if values.is_empty() {
        return;
    }
    let mut delay = values[0];
    for i in 1..values.len() {
        delay = values[i].max(f_mult(high[i], delay));
        values[i] = delay;
    }
    delay = *values.last().unwrap();
    for i in (0..values.len() - 1).rev() {
        delay = values[i].max(f_mult(low[i], delay));
        values[i] = delay;
    }
}

fn band_energy_after_tns(
    spectrum: &[i32],
    scales: &[i32],
    offsets: &[usize],
    energy: &mut [i32],
    energy_ld: &mut [i32],
    short: bool,
) -> i32 {
    let mut maximum = 0;
    for (i, band) in offsets.windows(2).enumerate() {
        let leading = scales[i] - if short { 3 } else { 4 };
        let mut sum = 0i32;
        for &x in &spectrum[band[0]..band[1]] {
            let x = scale_value(x, leading);
            sum = sum.wrapping_add(f_mult_div2(x, x));
        }
        if short {
            energy[i] = scale_value_saturating(sum, -(2 * leading - 1).clamp(-31, 31));
        } else {
            energy[i] = sum.wrapping_shl(1);
            let mut ld = math::calc_ld_data(energy[i]);
            let correction = leading * 0x04000000;
            ld = if ld >= (i32::MIN >> 1) + (correction >> 1) {
                ld.wrapping_sub(correction)
            } else {
                i32::MIN
            };
            energy_ld[i] = ld;
            maximum = maximum.max(ld);
        }
    }
    if short {
        return 0;
    }
    let mut shift = 0;
    while maximum > 0 {
        maximum -= 0x04000000;
        shift += 1;
    }
    for i in 0..energy.len() {
        energy[i] = scale_value(energy[i], -(2 * (scales[i] - 4 + shift)).min(31));
        if shift != 0 {
            energy_ld[i] = energy_ld[i].wrapping_sub(shift * 0x04000000);
        }
    }
    shift
}

pub fn pre_echo_control(previous: &mut [i32], enabled: bool, threshold: &mut [i32], scale: i32, previous_scale: &mut i32) {
    if !enabled {
        previous[..threshold.len()].copy_from_slice(threshold);
        *previous_scale = scale;
        return;
    }
    if scale > *previous_scale {
        let shift = (2 * (scale - *previous_scale)).min(31);
        for (old, current) in previous.iter_mut().zip(threshold) {
            let limit = (*old >> shift).wrapping_mul(2);
            let floor = f_mult_sgl(*current, 0x0148);
            *old = *current;
            *current = (*current).min(limit).max(floor);
        }
    } else {
        let shift = (2 * (*previous_scale - scale) + 1).min(31);
        for (old, current) in previous.iter_mut().zip(threshold) {
            let limit = *old;
            let floor = f_mult_sgl(*current, 0x0148);
            *old = *current;
            if (*current >> shift) > limit {
                *current = limit.wrapping_shl(shift as u32);
            }
            *current = (*current).max(floor);
        }
    }
    *previous_scale = scale;
}

#[derive(Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "The analysis filter history lives in caller-owned storage without a heap allocator"
)]
enum FilterBank {
    Lc(transform::LcAnalysis),
    Eld(transform::EldAnalysis),
}

/// One-channel streaming encoder analysis. The outer encoder may deinterleave
/// stereo into two such states; all working storage is fixed-size and owned.
#[derive(Clone)]
pub struct Analyzer {
    config: Config,
    bank: FilterBank,
    long: BandConfig,
    short: Option<BandConfig>,
    block_switch: BlockSwitch,
    lookahead: [i16; 576],
    previous_threshold: [i32; 51],
    previous_scale: i32,
    pre_echo: bool,
    tns_enabled: bool,
    tns_scratch: tns_encoder::TnsScratch,
}
impl Analyzer {
    fn analysis_bands(
        config: Config,
        bitrate_per_channel: u32,
        bandwidth_hz: u32,
    ) -> Result<(BandConfig, Option<BandConfig>, FilterBank), PsyError> {
        config
            .validate()
            .map_err(|_| PsyError::InvalidConfiguration)?;
        if bitrate_per_channel == 0 || bandwidth_hz == 0 || bandwidth_hz > config.sample_rate / 2 {
            return Err(PsyError::InvalidConfiguration);
        }
        let long = BandConfig::new(config, false, bitrate_per_channel, bandwidth_hz)?;
        let short = if config.profile == Profile::Lc {
            Some(BandConfig::new(config, true, bitrate_per_channel, bandwidth_hz)?)
        } else {
            None
        };
        let bank = match config.profile {
            Profile::Lc => FilterBank::Lc(transform::LcAnalysis::new(config.frame_length)?),
            Profile::Eld => FilterBank::Eld(transform::EldAnalysis::new(config.frame_length)?),
        };
        Ok((long, short, bank))
    }

    pub fn new(config: Config, bitrate_per_channel: u32, bandwidth_hz: u32) -> Result<Self, PsyError> {
        let (long, short, bank) = Self::analysis_bands(config, bitrate_per_channel, bandwidth_hz)?;
        let previous_threshold = long.pcm_threshold;
        Ok(Self {
            config,
            bank,
            long,
            short,
            block_switch: BlockSwitch::new(),
            lookahead: [0; 576],
            previous_threshold,
            previous_scale: 8,
            pre_echo: true,
            tns_enabled: false,
            tns_scratch: tns_encoder::TnsScratch::new(),
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(
        slot: &mut core::mem::MaybeUninit<Self>,
        config: Config,
        bitrate_per_channel: u32,
        bandwidth_hz: u32,
    ) -> Result<&mut Self, PsyError> {
        let (long, short, bank) = Self::analysis_bands(config, bitrate_per_channel, bandwidth_hz)?;
        let previous_threshold = long.pcm_threshold;

        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).config).write(config);
            core::ptr::addr_of_mut!((*ptr).bank).write(bank);
            core::ptr::addr_of_mut!((*ptr).long).write(long);
            core::ptr::addr_of_mut!((*ptr).short).write(short);
            core::ptr::addr_of_mut!((*ptr).block_switch).write(BlockSwitch::new());
            core::ptr::addr_of_mut!((*ptr).lookahead).write([0; 576]);
            core::ptr::addr_of_mut!((*ptr).previous_threshold).write(previous_threshold);
            core::ptr::addr_of_mut!((*ptr).previous_scale).write(8);
            core::ptr::addr_of_mut!((*ptr).pre_echo).write(true);
            core::ptr::addr_of_mut!((*ptr).tns_enabled).write(false);
            core::ptr::addr_of_mut!((*ptr).tns_scratch).write(tns_encoder::TnsScratch::new());
            Ok(slot.assume_init_mut())
        }
    }

    pub fn config(&self) -> Config {
        self.config
    }
    /// Enable the original fixed-point TNS detector and FIR stage. The default
    /// remains disabled so callers may choose their encoder tool configuration.
    pub fn set_tns_enabled(&mut self, enabled: bool) {
        self.tns_enabled = enabled;
    }
    pub fn reset(&mut self) {
        match &mut self.bank {
            FilterBank::Lc(b) => b.reset(),
            FilterBank::Eld(b) => b.reset(),
        }
        self.block_switch = BlockSwitch::new();
        self.lookahead.fill(0);
        self.previous_threshold = self.long.pcm_threshold;
        self.previous_scale = 8;
        self.pre_echo = true;
    }
    pub fn analyze(&mut self, pcm: &[i16], out: &mut AnalysisResult) -> Result<(), PsyError> {
        let n = self.config.frame_length;
        if pcm.len() != n {
            return Err(PsyError::InvalidInput);
        }
        let decision = match &mut self.bank {
            FilterBank::Lc(bank) => {
                let d = self.block_switch.analyze(pcm)?;
                let delay = 9 * n / 16;
                let mut delayed = [0i16; 1024];
                delayed[..delay].copy_from_slice(&self.lookahead[..delay]);
                delayed[delay..n].copy_from_slice(&pcm[..n - delay]);
                self.lookahead[..delay].copy_from_slice(&pcm[n - delay..]);
                out.mdct_scale = bank.analyze(&delayed[..n], d.sequence, d.shape, &mut out.spectrum)?;
                d
            }
            FilterBank::Eld(bank) => {
                out.mdct_scale = bank.analyze(pcm, &mut out.spectrum)?;
                WindowDecision {
                    sequence: Seq::Long,
                    shape: Shape::Sine,
                    group_lengths: [1, 0, 0, 0, 0, 0, 0, 0],
                    group_count: 1,
                }
            }
        };
        let short = decision.sequence == Seq::Short;
        let cfg = if short { self.short.as_ref().unwrap() } else { &self.long };
        let windows = if short { 8 } else { 1 };
        let length = n / windows;
        let bands = cfg.count;
        let active = cfg.active;
        let mut scales = [0i32; 120];
        let mut zero = true;
        out.energy.fill(0);
        out.energy_ld.fill(i32::MIN);
        out.threshold.fill(0);
        out.min_snr_ld.fill(0);
        out.threshold_ld.fill(i32::MIN);
        out.offsets.fill(0);
        out.tns = TnsData::default();
        for w in 0..windows {
            let spec = &mut out.spectrum[w * length..(w + 1) * length];
            spec[cfg.lowpass..].fill(0);
            if self.config.profile == Profile::Eld && cfg.lowpass >= 6 {
                for (i, &gain) in [1840644096, 1533870080, 1227096064, 920322048, 613548032, 306774016]
                    .iter()
                    .enumerate()
                {
                    spec[cfg.lowpass - 6 + i] = f_mult(spec[cfg.lowpass - 6 + i], gain);
                }
            }
            zero &= spec[..cfg.lowpass].iter().all(|&x| x == 0);
        }
        if zero {
            out.mdct_scale = 0;
        } else {
            let mut minimum = 31;
            for w in 0..windows {
                let start = w * bands;
                band_max_scale(
                    &out.spectrum[w * length..(w + 1) * length],
                    &cfg.offsets[..=active],
                    &mut scales[start..start + active],
                );
                minimum = minimum.min(*scales[start..start + active].iter().min().unwrap());
            }
            let mut maximum = 0;
            for w in 0..windows {
                let start = w * bands;
                maximum = maximum.max(check_band_energy(
                    &out.spectrum[w * length..(w + 1) * length],
                    &scales[start..start + active],
                    &cfg.offsets[..=active],
                    &mut out.energy[start..start + active],
                    &mut out.energy_ld[start..start + active],
                    minimum - 4,
                ));
            }
            let mut energy_shift = if maximum != 0 {
                (count_leading_bits(maximum) >> 1) + minimum - 4
            } else {
                31
            };
            if short {
                energy_shift -= 1;
            }
            let shift = minimum.min(energy_shift).min(out.mdct_scale + 3).max(0);
            for w in 0..windows {
                for band in 0..active {
                    let i = w * bands + band;
                    let scale = (2 * ((scales[i] - 4).max(0) - shift)).min(31);
                    out.energy[i] = scale_value(out.energy[i], -scale);
                    out.threshold[i] = f_mult(out.energy[i], 0x02940a10);
                    out.energy_ld[i] = out.energy_ld[i].wrapping_add(shift * 0x04000000);
                    scales[i] -= shift;
                }
                if shift != 0 {
                    for x in &mut out.spectrum[w * length..w * length + cfg.lowpass] {
                        *x = x.wrapping_shl(shift as u32);
                    }
                }
            }
            out.mdct_scale -= shift;
        }
        if self.tns_enabled {
            let result = tns_encoder::process(&cfg.tns, &mut out.spectrum[..n], &mut self.tns_scratch)?;
            out.tns = result.data;
            if result.spectrum_shift != 0 {
                out.mdct_scale += result.spectrum_shift;
                for t in &mut out.threshold[..active] {
                    *t >>= 2 * result.spectrum_shift;
                }
            }
            for w in 0..windows {
                if result.active[w] {
                    let start = w * bands;
                    let spec = &out.spectrum[w * length..(w + 1) * length];
                    band_max_scale(spec, &cfg.offsets[..=active], &mut scales[start..start + active]);
                    let shift = band_energy_after_tns(
                        spec,
                        &scales[start..start + active],
                        &cfg.offsets[..=active],
                        &mut out.energy[start..start + active],
                        &mut out.energy_ld[start..start + active],
                        short,
                    );
                    if shift != 0 {
                        for x in &mut out.spectrum[..cfg.lowpass] {
                            *x >>= shift;
                        }
                        for t in &mut out.threshold[..active] {
                            *t >>= 2 * shift;
                        }
                        out.mdct_scale += shift;
                    }
                }
            }
        }
        let clip_shift = 2 * out.mdct_scale - 4;
        let headroom = if short { 6 } else { 0 };
        let clip = if clip_shift >= 0 {
            cfg.clip_energy >> clip_shift.min(31)
        } else if clip_shift >= -headroom {
            cfg.clip_energy.wrapping_shl(-clip_shift as u32)
        } else {
            i32::MAX
        };
        let mut energy_shift = 2 * out.mdct_scale;
        for w in 0..windows {
            let threshold = &mut out.threshold[w * bands..w * bands + active];
            for x in threshold.iter_mut() {
                *x = (*x).min(clip);
            }
            spreading_max(threshold, &cfg.mask_low, &cfg.mask_high);
            // The upstream loop advances energyShift for each short window;
            // preserve that operation order for reference compatibility.
            energy_shift += 16;
            if energy_shift >= 0 {
                energy_shift = energy_shift.min(31);
                for (i, x) in threshold.iter_mut().enumerate() {
                    *x = (*x >> 4).max(cfg.pcm_threshold[i] >> energy_shift);
                }
            } else {
                energy_shift = (-energy_shift).min(31);
                for (i, x) in threshold.iter_mut().enumerate() {
                    *x = (*x >> 4).max(cfg.pcm_threshold[i].wrapping_shl(energy_shift as u32));
                }
            }
            if decision.sequence == Seq::Stop {
                self.previous_threshold[..active].fill(i32::MAX);
                self.previous_scale = 0;
                self.pre_echo = false;
            }
            pre_echo_control(
                &mut self.previous_threshold[..active],
                self.pre_echo,
                threshold,
                out.mdct_scale,
                &mut self.previous_scale,
            );
            self.pre_echo = true;
            if decision.sequence == Seq::Start {
                self.previous_threshold[..active].fill(i32::MAX);
                self.previous_scale = 0;
                self.pre_echo = false;
            }
        }
        let mut max_sfb = if short { 1 } else { 5.min(active) };
        for w in 0..windows {
            for band in (max_sfb..active).rev() {
                if out.spectrum[w * length + cfg.offsets[band]..w * length + cfg.offsets[band + 1]]
                    .iter()
                    .any(|&v| v != 0)
                {
                    max_sfb = band + 1;
                    break;
                }
            }
        }
        out.group_count = decision.group_count;
        out.group_lengths = decision.group_lengths;
        out.bands_per_group = bands;
        out.band_count = bands * decision.group_count;
        let mut grouping_mask = 0;
        if !short {
            // Long windows already have one group in spectral order.
            out.offsets[..=bands].copy_from_slice(&cfg.offsets[..=bands]);
            out.min_snr_ld[..bands].copy_from_slice(&cfg.min_snr[..bands]);
            for (dst, &t) in out.threshold_ld[..bands].iter_mut().zip(&out.threshold) {
                *dst = math::calc_ld_data(t).max(-1107296256);
            }
        } else {
            let mut window_index = 0;
            let mut sample_offset = 0;
            let mut grouped = [0i32; 1024];
            for group in 0..decision.group_count {
                let group_len = decision.group_lengths[group] as usize;
                for i in 1..group_len {
                    grouping_mask |= 1 << (7 - window_index - i);
                }
                for band in 0..bands {
                    let dest = group * bands + band;
                    out.offsets[dest] = sample_offset + cfg.offsets[band] * group_len;
                    out.min_snr_ld[dest] = cfg.min_snr[band];
                    let mut e = 0i32;
                    let mut t = 0i32;
                    let width = cfg.offsets[band + 1] - cfg.offsets[band];
                    for j in 0..group_len {
                        e = e.saturating_add(out.energy[(window_index + j) * bands + band]);
                        t = t.saturating_add(out.threshold[(window_index + j) * bands + band]);
                        let start = (window_index + j) * length + cfg.offsets[band];
                        let dst = out.offsets[dest] + j * width;
                        grouped[dst..dst + width].copy_from_slice(&out.spectrum[start..start + width]);
                    }
                    out.energy[dest] = e;
                    out.threshold[dest] = t;
                    out.energy_ld[dest] = math::calc_ld_data(e);
                    out.threshold_ld[dest] = math::calc_ld_data(out.threshold[dest]).max(-1107296256);
                }
                sample_offset += group_len * length;
                window_index += group_len;
            }
            out.offsets[out.band_count] = n;
            out.spectrum[..n].copy_from_slice(&grouped[..n]);
        }
        out.ics = IcsInfo {
            window_sequence: decision.sequence as u8,
            window_shape: decision.shape as u8,
            grouping_mask,
            max_sfb: max_sfb as u8,
        };
        Ok(())
    }
}
