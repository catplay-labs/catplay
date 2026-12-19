//! Allocation-free AAC-LC and AAC-ELD channel stream writer.

use crate::bitwriter::{BitCounter, BitError, BitSink, BitWriter};
use crate::config::Profile;
use crate::huffman::{HuffmanError, write_scalefactor_delta, write_spectrum};
use crate::sections::{BandLayout, SectionError, SectionPlan, write_section_data};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChannelError {
    InvalidChannels,
    InvalidIcs,
    InvalidLayout,
    InvalidToolData,
    InvalidScaleFactor,
    Bits(BitError),
    Huffman(HuffmanError),
    Sections(SectionError),
}
impl From<BitError> for ChannelError {
    fn from(value: BitError) -> Self {
        Self::Bits(value)
    }
}
impl From<HuffmanError> for ChannelError {
    fn from(value: HuffmanError) -> Self {
        Self::Huffman(value)
    }
}
impl From<SectionError> for ChannelError {
    fn from(value: SectionError) -> Self {
        Self::Sections(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IcsInfo {
    /// 0: long, 1: long start, 2: eight short, 3: long stop.
    pub window_sequence: u8,
    /// 0: sine, 1: KBD. ELD does not transmit this field.
    pub window_shape: u8,
    /// Seven short-window grouping bits, most significant transition first.
    pub grouping_mask: u8,
    pub max_sfb: u8,
}
impl IcsInfo {
    pub const fn long(max_sfb: u8) -> Self {
        Self {
            window_sequence: 0,
            window_shape: 0,
            grouping_mask: 0,
            max_sfb,
        }
    }
    pub const fn short(self) -> bool {
        self.window_sequence == 2
    }
    fn validate(self, profile: Profile) -> Result<(), ChannelError> {
        if self.window_sequence > 3
            || self.window_shape > 1
            || self.grouping_mask > 127
            || (self.short() && self.max_sfb > 15)
            || (!self.short() && self.max_sfb > 51)
            || (profile == Profile::Eld && self.window_sequence != 0)
        {
            return Err(ChannelError::InvalidIcs);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TnsFilter {
    pub length: u8,
    pub order: u8,
    pub direction: bool,
    /// Signed indices into the standard reflection-coefficient quantizer.
    pub coefficients: [i8; 12],
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TnsWindow {
    pub filter_count: u8,
    /// 3 or 4 bits before optional coefficient compression.
    pub coefficient_resolution: u8,
    pub filters: [TnsFilter; 3],
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TnsData {
    pub windows: [TnsWindow; 8],
}

#[derive(Clone, Copy, Debug)]
pub enum MsMask<'a> {
    None,
    All,
    Selected(&'a [bool]),
}
#[derive(Clone, Copy, Debug)]
pub struct ElementOptions<'a> {
    pub instance_tag: u8,
    /// LC only; ELD stereo always has a common ICS header.
    pub common_window: bool,
    pub ms: MsMask<'a>,
}
impl Default for ElementOptions<'_> {
    fn default() -> Self {
        Self {
            instance_tag: 0,
            common_window: false,
            ms: MsMask::None,
        }
    }
}

/// A quantized, grouped channel, borrowing all large buffers from the caller.
pub struct ChannelData<'a> {
    /// Actual transmitted global_gain byte; transform scaling is already included.
    pub global_gain: u8,
    pub ics: IcsInfo,
    pub sections: &'a SectionPlan,
    /// FDK's internal convention: delta = previous - current, seeded at first_scf.
    pub scale_factors: &'a [i32],
    pub spectrum: &'a [i16],
    pub offsets: &'a [usize],
    pub tns: Option<&'a TnsData>,
    /// Absolute AAC noise energies, after any transform-scale adjustment.
    pub noise_energies: Option<&'a [i32]>,
    pub intensity_positions: Option<&'a [i32]>,
}
impl<'a> ChannelData<'a> {
    pub const fn new(
        global_gain: u8,
        ics: IcsInfo,
        sections: &'a SectionPlan,
        scale_factors: &'a [i32],
        spectrum: &'a [i16],
        offsets: &'a [usize],
    ) -> Self {
        Self {
            global_gain,
            ics,
            sections,
            scale_factors,
            spectrum,
            offsets,
            tns: None,
            noise_energies: None,
            intensity_positions: None,
        }
    }
    fn validate(&self, profile: Profile) -> Result<(), ChannelError> {
        self.ics.validate(profile)?;
        let plan = self.sections;
        let groups = BandLayout {
            offsets: self.offsets,
            bands_per_group: plan.bands_per_group,
            max_sfb_per_group: plan.max_sfb_per_group,
            short: plan.short,
        }
        .validate(self.spectrum.len())?;
        if groups != plan.groups
            || self.offsets.len() != plan.band_count() + 1
            || self.scale_factors.len() < plan.band_count()
            || plan.max_sfb_per_group != usize::from(self.ics.max_sfb)
            || plan.short != self.ics.short()
            || (plan.short && groups != 8 - self.ics.grouping_mask.count_ones() as usize)
            || plan.first_scalefactor_band >= plan.band_count()
        {
            return Err(ChannelError::InvalidLayout);
        }
        let mut section_index = 0;
        for group in 0..groups {
            let mut start = group * plan.bands_per_group;
            let end = start + plan.max_sfb_per_group;
            while start < end {
                let section = plan
                    .sections()
                    .get(section_index)
                    .ok_or(ChannelError::InvalidLayout)?;
                if section.start != start
                    || section.count == 0
                    || section.count > end - start
                    || section.codebook == 12
                    || section.codebook > 15
                {
                    return Err(ChannelError::InvalidLayout);
                }
                if section.codebook == 13
                    && self
                        .noise_energies
                        .is_none_or(|v| v.len() < plan.band_count())
                    || section.codebook >= 14
                        && self
                            .intensity_positions
                            .is_none_or(|v| v.len() < plan.band_count())
                {
                    return Err(ChannelError::InvalidToolData);
                }
                start += section.count;
                section_index += 1;
            }
        }
        if section_index != plan.sections().len() {
            return Err(ChannelError::InvalidLayout);
        }
        if let Some(tns) = self.tns {
            validate_tns(tns, self.ics.short())?;
        }
        Ok(())
    }
}

pub fn write_ics(sink: &mut impl BitSink, profile: Profile, ics: IcsInfo) -> Result<(), ChannelError> {
    ics.validate(profile)?;
    if profile != Profile::Eld {
        sink.bit(false)?;
        sink.write(u32::from(ics.window_sequence), 2)?;
        sink.write(u32::from(ics.window_shape), 1)?;
    }
    if ics.short() {
        sink.write(u32::from(ics.max_sfb), 4)?;
        sink.write(u32::from(ics.grouping_mask), 7)?;
    } else {
        sink.write(u32::from(ics.max_sfb), 6)?;
        if profile != Profile::Eld {
            sink.bit(false)?;
        }
    }
    Ok(())
}

pub fn write_scale_factors(sink: &mut impl BitSink, data: &ChannelData<'_>) -> Result<(), ChannelError> {
    let mut previous = *data
        .scale_factors
        .get(data.sections.first_scalefactor_band)
        .ok_or(ChannelError::InvalidLayout)?;
    let mut previous_noise = i32::from(data.global_gain) - 90;
    let mut previous_intensity = 0i32;
    let mut first_noise = true;
    for section in data.sections.sections() {
        if section.codebook == 0 {
            continue;
        }
        for band in section.start..section.start + section.count {
            let delta = match section.codebook {
                13 => {
                    let value = *data
                        .noise_energies
                        .and_then(|v| v.get(band))
                        .ok_or(ChannelError::InvalidToolData)?;
                    let delta = value
                        .checked_sub(previous_noise)
                        .ok_or(ChannelError::InvalidScaleFactor)?;
                    previous_noise = value;
                    if first_noise {
                        if !(-256..=255).contains(&delta) {
                            return Err(ChannelError::InvalidScaleFactor);
                        }
                        sink.write((delta + 256) as u32, 9)?;
                        first_noise = false;
                        continue;
                    }
                    delta
                }
                14 | 15 => {
                    let value = *data
                        .intensity_positions
                        .and_then(|v| v.get(band))
                        .ok_or(ChannelError::InvalidToolData)?;
                    let delta = value
                        .checked_sub(previous_intensity)
                        .ok_or(ChannelError::InvalidScaleFactor)?;
                    previous_intensity = value;
                    delta
                }
                _ => {
                    let start = *data.offsets.get(band).ok_or(ChannelError::InvalidLayout)?;
                    let end = *data
                        .offsets
                        .get(band + 1)
                        .ok_or(ChannelError::InvalidLayout)?;
                    let values = data
                        .spectrum
                        .get(start..end)
                        .ok_or(ChannelError::InvalidLayout)?;
                    if values.iter().all(|&v| v == 0) {
                        0
                    } else {
                        let value = *data
                            .scale_factors
                            .get(band)
                            .ok_or(ChannelError::InvalidLayout)?;
                        let delta = previous
                            .checked_sub(value)
                            .ok_or(ChannelError::InvalidScaleFactor)?;
                        previous = value;
                        delta
                    }
                }
            };
            write_scalefactor_delta(sink, delta)?;
        }
    }
    Ok(())
}

fn validate_tns(data: &TnsData, short: bool) -> Result<(), ChannelError> {
    for window in &data.windows[..if short { 8 } else { 1 }] {
        if window.filter_count > if short { 1 } else { 3 } || (window.filter_count != 0 && !matches!(window.coefficient_resolution, 3 | 4))
        {
            return Err(ChannelError::InvalidToolData);
        }
        for filter in &window.filters[..usize::from(window.filter_count)] {
            if filter.length > if short { 15 } else { 63 } || filter.order > if short { 7 } else { 12 } {
                return Err(ChannelError::InvalidToolData);
            }
            let bound = 1i8 << (window.coefficient_resolution - 1);
            if filter.coefficients[..usize::from(filter.order)]
                .iter()
                .any(|&v| v < -bound || v >= bound)
            {
                return Err(ChannelError::InvalidToolData);
            }
        }
    }
    Ok(())
}

/// Write presence plus TNS syntax, including FDK's automatic coefficient compression.
pub fn write_tns(sink: &mut impl BitSink, data: Option<&TnsData>, short: bool) -> Result<(), ChannelError> {
    let windows = if short { 8 } else { 1 };
    let Some(data) = data else {
        sink.bit(false)?;
        return Ok(());
    };
    validate_tns(data, short)?;
    let present = data.windows[..windows].iter().any(|w| w.filter_count != 0);
    sink.bit(present)?;
    if !present {
        return Ok(());
    }
    for window in &data.windows[..windows] {
        sink.write(u32::from(window.filter_count), if short { 1 } else { 2 })?;
        if window.filter_count != 0 {
            sink.bit(window.coefficient_resolution == 4)?;
        }
        for filter in &window.filters[..usize::from(window.filter_count)] {
            sink.write(u32::from(filter.length), if short { 4 } else { 6 })?;
            sink.write(u32::from(filter.order), if short { 3 } else { 5 })?;
            if filter.order == 0 {
                continue;
            }
            sink.bit(filter.direction)?;
            let coefficients = &filter.coefficients[..usize::from(filter.order)];
            let compressed_bound = 1i8 << (window.coefficient_resolution - 2);
            let compress = coefficients
                .iter()
                .all(|&v| v >= -compressed_bound && v < compressed_bound);
            sink.bit(compress)?;
            let width = window.coefficient_resolution - u8::from(compress);
            for &coefficient in coefficients {
                sink.write(coefficient as u32, width)?;
            }
        }
    }
    Ok(())
}

fn write_channel<const SPECTRAL: bool>(
    sink: &mut impl BitSink,
    profile: Profile,
    data: &ChannelData<'_>,
    ics: bool,
) -> Result<(), ChannelError> {
    sink.write(u32::from(data.global_gain), 8)?;
    if ics {
        write_ics(sink, profile, data.ics)?;
    }
    write_section_data(sink, data.sections)?;
    write_scale_factors(sink, data)?;
    if profile == Profile::Lc {
        sink.bit(false)?;
    } // pulse_data_present
    write_tns(sink, data.tns, data.ics.short())?;
    if profile == Profile::Lc {
        sink.bit(false)?;
    } // gain_control_data_present
    if !SPECTRAL {
        return Ok(());
    }
    for section in data.sections.sections() {
        if section.codebook >= 13 {
            continue;
        }
        // BandLayout validates four-line boundaries. No tuple crosses
        // a band boundary, and the codebook is constant in this section.
        let start = data.offsets[section.start];
        let end = data.offsets[section.start + section.count];
        write_spectrum(sink, &data.spectrum[start..end], section.codebook)?;
    }
    Ok(())
}

/// Write one SCE/CPE, without the LC END marker or access-unit byte alignment.
fn write_element_inner<const SPECTRAL: bool>(
    sink: &mut impl BitSink,
    profile: Profile,
    channels: &[ChannelData<'_>],
    options: ElementOptions<'_>,
) -> Result<usize, ChannelError> {
    if !(1..=2).contains(&channels.len()) {
        return Err(ChannelError::InvalidChannels);
    }
    if options.instance_tag > 15 {
        return Err(ChannelError::InvalidToolData);
    }
    // Only the private cost pass receives freshly built plans. Public
    // calls and final emission always validate the full channel layout.
    if SPECTRAL || cfg!(debug_assertions) {
        for channel in channels {
            channel.validate(profile)?;
        }
    }
    let stereo = channels.len() == 2;
    let common = stereo && (profile == Profile::Eld || options.common_window);
    if common
        && (channels[0].ics != channels[1].ics
            || channels[0].sections.groups != channels[1].sections.groups
            || channels[0].sections.bands_per_group != channels[1].sections.bands_per_group)
    {
        return Err(ChannelError::InvalidIcs);
    }
    if !common && !matches!(options.ms, MsMask::None) {
        return Err(ChannelError::InvalidToolData);
    }
    if let MsMask::Selected(mask) = options.ms
        && mask.len() < channels[0].sections.band_count()
    {
        return Err(ChannelError::InvalidToolData);
    }
    let start = sink.position();
    if profile == Profile::Lc {
        sink.write(u32::from(stereo), 3)?; // ID_SCE=0, ID_CPE=1
        sink.write(u32::from(options.instance_tag), 4)?;
        if stereo {
            sink.bit(common)?;
        }
    }
    if common {
        write_ics(sink, profile, channels[0].ics)?;
        match options.ms {
            MsMask::None => sink.write(0, 2)?,
            MsMask::All => sink.write(2, 2)?,
            MsMask::Selected(mask) => {
                sink.write(1, 2)?;
                let plan = channels[0].sections;
                for group in 0..plan.groups {
                    for band in 0..plan.max_sfb_per_group {
                        sink.bit(mask[group * plan.bands_per_group + band])?;
                    }
                }
            }
        }
    }
    for channel in channels {
        write_channel::<SPECTRAL>(sink, profile, channel, !common)?;
    }
    Ok(sink.position() - start)
}

pub fn write_element(
    sink: &mut impl BitSink,
    profile: Profile,
    channels: &[ChannelData<'_>],
    options: ElementOptions<'_>,
) -> Result<usize, ChannelError> {
    write_element_inner::<true>(sink, profile, channels, options)
}

/// Count a candidate produced by the encoder's freshly selected section plans.
/// The public writer still validates and counts every spectral coefficient.
/// This internal path must not be used with caller-modified cached plan costs.
pub(crate) fn candidate_access_unit_bytes(
    profile: Profile,
    channels: &[ChannelData<'_>],
    options: ElementOptions<'_>,
) -> Result<usize, ChannelError> {
    let mut count = BitCounter::new();
    write_element_inner::<false>(&mut count, profile, channels, options)?;
    for channel in channels {
        let position = count
            .position()
            .checked_add(channel.sections.huffman_bits)
            .ok_or(ChannelError::Bits(BitError::PositionOverflow))?;
        count = BitCounter::with_position(position);
    }
    if profile == Profile::Lc {
        count.write(7, 3)?;
    }
    count.align(0)?;
    Ok(count.position() / 8)
}

pub fn write_access_unit(
    sink: &mut impl BitSink,
    profile: Profile,
    channels: &[ChannelData<'_>],
    options: ElementOptions<'_>,
) -> Result<usize, ChannelError> {
    let start = sink.position();
    write_element(sink, profile, channels, options)?;
    if profile == Profile::Lc {
        sink.write(7, 3)?;
    }
    sink.align(start)?;
    Ok(sink.position() - start)
}

pub fn access_unit_bytes(profile: Profile, channels: &[ChannelData<'_>], options: ElementOptions<'_>) -> Result<usize, ChannelError> {
    let mut count = BitCounter::new();
    write_access_unit(&mut count, profile, channels, options)?;
    Ok(count.position() / 8)
}

/// Preflight validation and size before modifying the caller's output buffer.
pub fn encode_access_unit(
    profile: Profile,
    channels: &[ChannelData<'_>],
    options: ElementOptions<'_>,
    output: &mut [u8],
) -> Result<usize, ChannelError> {
    let bytes = access_unit_bytes(profile, channels, options)?;
    if bytes > output.len() {
        return Err(ChannelError::Bits(BitError::OutputTooSmall));
    }
    write_access_unit(&mut BitWriter::new(output), profile, channels, options)?;
    Ok(bytes)
}

#[cfg(test)]
mod candidate_count_tests {
    use super::*;
    use crate::sections::{SectionScratch, select_sections};

    #[test]
    fn cached_candidate_cost_matches_writer_for_valid_plans_and_headers() {
        let mut seed = 0x5192_476du32;
        let mut spectrum = [0i16; 192];
        let mut offsets = [0usize; 13];
        for (i, v) in offsets.iter_mut().enumerate() {
            *v = i * 16;
        }
        let factors = [0; 12];
        let mask = [true; 12];
        for maximum in [0, 1, 2, 4, 7, 12, 16, 31, 255, 8191] {
            for v in &mut spectrum {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *v = (seed % (2 * maximum + 1)) as i16 - maximum as i16;
            }
            for (profile, short) in [(Profile::Lc, false), (Profile::Lc, true), (Profile::Eld, false)] {
                let mut plan = SectionPlan::new();
                let mut scratch = SectionScratch::new();
                let (bands, per_group) = if short { (12, 3) } else { (4, 4) };
                let layout = BandLayout {
                    offsets: &offsets[..=bands],
                    bands_per_group: per_group,
                    max_sfb_per_group: per_group,
                    short,
                };
                select_sections(&spectrum, layout, None, &mut plan, &mut scratch).unwrap();
                let ics = if short {
                    IcsInfo {
                        window_sequence: 2,
                        window_shape: 1,
                        grouping_mask: 15,
                        max_sfb: 3,
                    }
                } else {
                    IcsInfo::long(4)
                };
                let mut tns = TnsData::default();
                for w in &mut tns.windows[..if short { 8 } else { 1 }] {
                    w.filter_count = 1;
                    w.coefficient_resolution = 3;
                    w.filters[0].length = 3;
                    w.filters[0].order = 4;
                }
                for with_tns in [false, true] {
                    let mut a = ChannelData::new(100, ics, &plan, &factors, &spectrum, &offsets[..=bands]);
                    let mut b = ChannelData::new(100, ics, &plan, &factors, &spectrum, &offsets[..=bands]);
                    if with_tns {
                        a.tns = Some(&tns);
                        b.tns = Some(&tns);
                    }
                    let data = [a, b];
                    for channels in [1, 2] {
                        for common_window in [false, true] {
                            for ms in [MsMask::None, MsMask::All, MsMask::Selected(&mask)] {
                                let opts = ElementOptions {
                                    instance_tag: 3,
                                    common_window,
                                    ms,
                                };
                                assert_eq!(
                                    candidate_access_unit_bytes(profile, &data[..channels], opts),
                                    access_unit_bytes(profile, &data[..channels], opts)
                                );
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(
            candidate_access_unit_bytes(Profile::Lc, &[], ElementOptions::default()),
            Err(ChannelError::InvalidChannels)
        );
    }
}
