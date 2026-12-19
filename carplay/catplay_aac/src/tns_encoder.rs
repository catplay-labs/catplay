//! Fixed-point temporal noise shaping analysis and spectral FIR filtering.
//! Configuration, merged autocorrelation, Schur lattice analysis, coefficient
//! quantization, filter merging and optional stereo synchronization follow FDK.

use crate::channel_writer::{TnsData, TnsFilter};
use crate::config::{Config, ConfigError, Profile};
use crate::fixed::*;
use crate::math;

const LONG_WINDOW: [i32; 16] = [
    0x7fffffff, 0x7fb80000, 0x7ee00000, 0x7d780000, 0x7b800000, 0x78f80000, 0x75e00000, 0x72380000, 0x6e000000, 0x69380000, 0x63e00000,
    0x5df80000, 0x57800000, 0x50780000, 0x48e00000, 0x40b80000,
];
const SHORT_WINDOW: [i32; 16] = [
    0x7fffffff, 0x7e000000, 0x78000000, 0x6e000000, 0x60000000, 0x4e000000, 0x38000000, 0x1e000000, 0, 0, 0, 0, 0, 0, 0, 0,
];
const COEFFICIENT3: [i16; 8] = [
    q31_to_q15(0x81f1d201u32 as i32),
    q31_to_q15(0x91261481u32 as i32),
    q31_to_q15(0xadb92301u32 as i32),
    q31_to_q15(0xd438af00u32 as i32),
    0,
    q31_to_q15(0x37898080),
    q31_to_q15(0x64130dff),
    q31_to_q15(0x7cca6fff),
];
const BORDER3: [i16; 8] = [
    q31_to_q15(0x80000001u32 as i32),
    q31_to_q15(0x87b826dfu32 as i32),
    q31_to_q15(0x9df24154u32 as i32),
    q31_to_q15(0xbfffffe5u32 as i32),
    q31_to_q15(0xe9c5e578u32 as i32),
    q31_to_q15(0x1c7b90f0),
    q31_to_q15(0x4fce83a9),
    q31_to_q15(0x7352f2c3),
];
const COEFFICIENT4: [i16; 16] = [
    q31_to_q15(0x808bc881u32 as i32),
    q31_to_q15(0x84e2e581u32 as i32),
    q31_to_q15(0x8d6b4a01u32 as i32),
    q31_to_q15(0x99da9201u32 as i32),
    q31_to_q15(0xa9c45701u32 as i32),
    q31_to_q15(0xbc9dde81u32 as i32),
    q31_to_q15(0xd1c2d500u32 as i32),
    q31_to_q15(0xe87ae540u32 as i32),
    0,
    q31_to_q15(0x1a9cd9c0),
    q31_to_q15(0x340ff240),
    q31_to_q15(0x4b3c8bff),
    q31_to_q15(0x5f1f5e7f),
    q31_to_q15(0x6ed9eb7f),
    q31_to_q15(0x79bc387f),
    q31_to_q15(0x7f4c7e7f),
];
const BORDER4: [i16; 16] = [
    q31_to_q15(0x80000001u32 as i32),
    q31_to_q15(0x822deff0u32 as i32),
    q31_to_q15(0x88a4bfe6u32 as i32),
    q31_to_q15(0x932c159du32 as i32),
    q31_to_q15(0xa16827c2u32 as i32),
    q31_to_q15(0xb2dcde27u32 as i32),
    q31_to_q15(0xc6f20b91u32 as i32),
    q31_to_q15(0xdcf89c64u32 as i32),
    q31_to_q15(0xf4308ce1u32 as i32),
    q31_to_q15(0x0d613054),
    q31_to_q15(0x278dde80),
    q31_to_q15(0x4000001b),
    q31_to_q15(0x55a6127b),
    q31_to_q15(0x678dde8f),
    q31_to_q15(0x74ef0ed7),
    q31_to_q15(0x7d33f0da),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TnsError {
    Config(ConfigError),
    InvalidBands,
    InvalidSpectrum,
    InvalidAnalysis,
}
impl From<ConfigError> for TnsError {
    fn from(value: ConfigError) -> Self {
        Self::Config(value)
    }
}

#[derive(Clone, Debug)]
pub struct TnsConfig {
    enabled: bool,
    low_delay: bool,
    short: bool,
    frame_length: usize,
    bands: usize,
    max_order: usize,
    resolution: u8,
    start_band: [usize; 2],
    start_line: [usize; 2],
    stop_band: usize,
    stop_line: usize,
    limit_order: [usize; 2],
    threshold: [i32; 2],
    split_quarters: bool,
    window: [[i32; 16]; 2],
}
impl TnsConfig {
    /// `offsets` includes every band and the final transform endpoint. `active`
    /// is the number of bands retained by the psychoacoustic low-pass filter.
    pub fn new(config: Config, bitrate_per_channel: u32, short: bool, offsets: &[usize], active: usize) -> Result<Self, TnsError> {
        let config = config.validate()?;
        let windows = if short { 8 } else { 1 };
        let length = config.frame_length / windows;
        if (short && config.profile != Profile::Lc)
            || offsets.len() < 2
            || offsets.len() > 52
            || active >= offsets.len()
            || offsets[0] != 0
            || offsets.last().copied() != Some(length)
            || offsets.windows(2).any(|p| p[1] <= p[0])
        {
            return Err(TnsError::InvalidBands);
        }
        let rate = config.sample_rate as i32;
        let rate_index = config.sampling_frequency_index()? as usize;
        let max_band = if config.profile == Profile::Lc {
            crate::decoder_tables::TNS_MAX[2 * rate_index + short as usize] as usize
        } else {
            match config.sample_rate {
                48000.. => 31,
                44100.. => 32,
                32000.. => 37,
                _ => {
                    if config.frame_length == 480 {
                        30
                    } else {
                        31
                    }
                }
            }
        };
        let stop_band = max_band.min(active);
        let max_order = (if short { 5usize } else { 12 }) - (if bitrate_per_channel < 16000 { 2 } else { 0 });
        let mut result = Self {
            enabled: true,
            low_delay: config.profile == Profile::Eld,
            short,
            frame_length: config.frame_length,
            bands: offsets.len() - 1,
            max_order,
            resolution: if short { 3 } else { 4 },
            start_band: [0; 2],
            start_line: [0; 2],
            stop_band,
            stop_line: offsets[stop_band],
            limit_order: [0; 2],
            threshold: [0; 2],
            split_quarters: config.profile == Profile::Lc,
            window: [[0; 16]; 2],
        };
        if config.profile == Profile::Lc {
            result.threshold = [1437, 1500];
            result.start_band[1] = if short {
                0
            } else if rate < 9391 {
                2
            } else if rate < 18783 {
                4
            } else {
                8
            };
            if result.start_band[1] >= stop_band {
                result.enabled = false;
                return Ok(result);
            }
            result.start_line[1] = offsets[result.start_band[1]];
            let boundary = result.start_line[1] + (result.stop_line - result.start_line[1]) / 4;
            let mut band = stop_band;
            while offsets[band] > boundary {
                band -= 1;
            }
            result.start_band[0] = band;
            result.start_line[0] = offsets[band];
            result.limit_order = [max_order, max_order.saturating_sub(7)];
            result.window = [if short { SHORT_WINDOW } else { LONG_WINDOW }; 2];
        } else {
            if !(16000..=384000).contains(&bitrate_per_channel) {
                result.enabled = false;
                return Ok(result);
            }
            result.threshold = [1437, 1500];
            result.limit_order = [
                12,
                if bitrate_per_channel <= 32000 {
                    12
                } else if bitrate_per_channel <= 60000 {
                    10
                } else {
                    8
                },
            ];
            for (filter, frequency) in [1400, 600].into_iter().enumerate() {
                result.start_band[filter] = frequency_to_band(frequency, rate, offsets);
                result.start_line[filter] = offsets[result.start_band[filter]];
            }
            if result.start_line[0] >= result.stop_line || result.start_line[1] >= result.start_line[0] {
                result.enabled = false;
                return Ok(result);
            }
            gauss_window(&mut result.window[0], max_order + 1, rate, config.frame_length as i32, 0x199999a0);
            gauss_window(
                &mut result.window[1],
                max_order + 1,
                rate,
                config.frame_length as i32,
                if bitrate_per_channel <= 32000 { 0x4ccccd00 } else { 0x40000000 },
            );
        }
        Ok(result)
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn short(&self) -> bool {
        self.short
    }
    pub fn windows(&self) -> usize {
        if self.short { 8 } else { 1 }
    }
    /// First scalefactor band excluded from the TNS analysis.
    pub fn stop_band(&self) -> usize {
        self.stop_band
    }
}

/// Reusable temporary spectrum; no stream history is retained here.
#[derive(Clone)]
pub struct TnsScratch {
    spectrum: [i32; 1024],
}
impl TnsScratch {
    pub const fn new() -> Self {
        Self { spectrum: [0; 1024] }
    }
}
impl Default for TnsScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Detection state kept separately so a stereo pair may synchronize before
/// modifying either spectrum. Quantized coefficients are directly writable.
#[derive(Clone, Debug)]
pub struct TnsAnalysis {
    pub data: TnsData,
    pub prediction_gain: [[i32; 2]; 8],
    pub active_filters: [[bool; 2]; 8],
    pub merged: bool,
}
impl Default for TnsAnalysis {
    fn default() -> Self {
        Self {
            data: TnsData::default(),
            prediction_gain: [[1000; 2]; 8],
            active_filters: [[false; 2]; 8],
            merged: false,
        }
    }
}

pub struct TnsOutcome {
    pub data: TnsData,
    pub active: [bool; 8],
    pub spectrum_shift: i32,
}

/// Detect and apply one channel. The one-bit long-window headroom shift follows
/// FDK; caller updates MDCT scale, thresholds and band energies accordingly.
pub fn process(config: &TnsConfig, spectrum: &mut [i32], scratch: &mut TnsScratch) -> Result<TnsOutcome, TnsError> {
    let mut analysis = TnsAnalysis::default();
    detect(config, spectrum, &mut analysis, scratch)?;
    let active = analysis.active_filters.map(|a| a[0] || a[1]);
    let shift = if !config.short && active[0] { 1 } else { 0 };
    if shift != 0 {
        for value in spectrum.iter_mut() {
            *value >>= shift;
        }
    }
    apply(config, spectrum, &analysis)?;
    Ok(TnsOutcome {
        data: analysis.data,
        active,
        spectrum_shift: shift,
    })
}

/// Analyze ungrouped long or eight-short spectra without changing their values.
/// The normalized MDCT input must not contain `i32::MIN`: squaring that single
/// Q31 endpoint cannot represent a positive energy in the reference arithmetic.
pub fn detect(config: &TnsConfig, spectrum: &[i32], analysis: &mut TnsAnalysis, scratch: &mut TnsScratch) -> Result<(), TnsError> {
    if spectrum.len() != config.frame_length || spectrum.contains(&i32::MIN) {
        return Err(TnsError::InvalidSpectrum);
    }
    *analysis = TnsAnalysis::default();
    let length = config.frame_length / config.windows();
    for w in 0..config.windows() {
        detect_window(config, &spectrum[w * length..(w + 1) * length], analysis, w, scratch);
    }
    Ok(())
}

fn frequency_to_band(frequency: i32, rate: i32, offsets: &[usize]) -> usize {
    let bands = offsets.len() - 1;
    let line = (frequency * offsets[bands] as i32 * 4 / rate + 1) / 2;
    if line >= offsets[bands] as i32 {
        return bands;
    }
    let band = (0..bands)
        .find(|&band| offsets[band + 1] as i32 > line)
        .unwrap_or(bands - 1);
    if line - offsets[band] as i32 > offsets[band + 1] as i32 - line {
        band + 1
    } else {
        band
    }
}
fn normalized_product(mut a: i32, mut b: i32) -> (i32, i32) {
    if a == 0 || b == 0 {
        return (0, 0);
    }
    let left = count_leading_bits(a);
    let right = count_leading_bits(b);
    a = a.wrapping_shl(left as u32);
    b = b.wrapping_shl(right as u32);
    if a == i32::MIN && b == i32::MIN {
        (0x40000000, 1 - left - right)
    } else {
        (f_mult(a, b), -left - right)
    }
}
fn gauss_window(window: &mut [i32; 16], count: usize, rate: i32, length: i32, time: i32) {
    let (div, e1) = math::div_norm(rate, length * 1000);
    let (mut gaussian, e2) = normalized_product(time, f_mult(0x6487fc80, div));
    gaussian = f_mult_div2(gaussian, gaussian).wrapping_neg();
    let exponent = 2 * (e1 + e2 + 3);
    for (i, value) in window[..count].iter_mut().enumerate() {
        let v = i as i32 * 0x08000000 + 0x04000000;
        let (m, e) = math::power(0x56fc5048, 2, f_mult(gaussian, f_mult(v, v)), exponent + 8);
        *value = scale_value_saturating(m, e);
    }
}
fn autocorrelation(spectrum: &[i32], begin: usize, end: usize, lag: usize, shift: u32) -> i32 {
    let mut sum = 0i32;
    let band = &spectrum[begin..end];
    let shift = shift.min(31);
    for (&x, &y) in band.iter().zip(band.iter().skip(lag)) {
        sum = sum.wrapping_add(f_mult(x, y) >> shift);
    }
    sum
}
// Accumulate four adjacent lags together. Reuse three delayed samples
// per step and keep the same per-product rounding and sum order as FDK.
// Zip explicit lag ranges with the output tails. Skipping enumerated
// elements also makes LLVM spill registers in the four-lag loop.
fn band_correlations(band: &[i32], order: usize, shift: u32) -> [i32; 13] {
    let mut result = [0; 13];
    let mut lag = 1;
    // Q31 left shift and the first bit of the normalization cancel
    // except for MIN * MIN, whose high word would wrap on doubling.
    if shift == 0 || band.contains(&i32::MIN) {
        for (k, value) in (1..=order).zip(&mut result[1..]) {
            *value = autocorrelation(band, 0, band.len(), k, shift);
        }
        return result;
    }
    let shift = shift.min(31) - 1;
    while lag + 3 <= order && lag + 3 < band.len() {
        let [mut a, mut b, mut c] = band[lag..].first_chunk::<3>().copied().unwrap();
        let mut sums = [0i32; 4];
        for (&x, &d) in band.iter().zip(&band[lag + 3..]) {
            sums[0] = sums[0].wrapping_add(f_mult_div2(x, a) >> shift);
            sums[1] = sums[1].wrapping_add(f_mult_div2(x, b) >> shift);
            sums[2] = sums[2].wrapping_add(f_mult_div2(x, c) >> shift);
            sums[3] = sums[3].wrapping_add(f_mult_div2(x, d) >> shift);
            (a, b, c) = (b, c, d);
        }
        let [x, y, z] = *band[..band.len() - lag].last_chunk::<3>().unwrap();
        sums[0] = sums[0]
            .wrapping_add(f_mult_div2(x, a) >> shift)
            .wrapping_add(f_mult_div2(y, b) >> shift)
            .wrapping_add(f_mult_div2(z, c) >> shift);
        sums[1] = sums[1]
            .wrapping_add(f_mult_div2(x, b) >> shift)
            .wrapping_add(f_mult_div2(y, c) >> shift);
        sums[2] = sums[2].wrapping_add(f_mult_div2(x, c) >> shift);
        result[lag..lag + 4].copy_from_slice(&sums);
        lag += 4;
    }
    for (k, value) in (lag..=order).zip(&mut result[lag..]) {
        *value = autocorrelation(band, 0, band.len(), k, shift + 1);
    }
    result
}

fn normalization_factor(value: i32, scale: i32, exponent: &mut i32) -> i32 {
    let (a, b) = if scale >= 0 {
        (value, 8 >> scale.min(31))
    } else {
        (value >> (-scale).min(31), 8)
    };
    if a > b {
        let (v, e) = math::inv_sqrt_norm2(value);
        *exponent += 2 * e;
        f_mult(v, v)
    } else {
        *exponent += scale + 28;
        i32::MAX
    }
}
fn merged_autocorrelation(config: &TnsConfig, spectrum: &[i32], lower: &mut [i32; 13], upper: &mut [i32; 13], scratch: &mut TnsScratch) {
    let mut edges = [0usize; 5];
    edges[0] = config.start_line[1];
    edges[4] = config.stop_line;
    if config.split_quarters {
        let length = edges[4] - edges[0];
        for i in 1..4 {
            edges[i] = edges[0] + length * i / 4;
        }
    } else {
        edges[1] = config.start_line[0];
        let length = (edges[4] - edges[1]) / 3;
        edges[2] = edges[1] + length;
        edges[3] = edges[2] + length;
    }
    let mut scaling = [0i32; 4];
    let mut sum_shift = [1u32; 4];
    let mut energies = [0i32; 4];
    for quarter in 0..4 {
        let (begin, end) = (edges[quarter], edges[quarter + 1]);
        let maximum = spectrum[begin..end]
            .iter()
            .map(|x| x.wrapping_abs())
            .max()
            .unwrap_or(0);
        scaling[quarter] = count_leading_bits(maximum);
        let shift = (end - begin).max(2).next_power_of_two().trailing_zeros();
        sum_shift[quarter] = shift;
        // Lag zero needs only the current scaled sample. Accumulate it
        // while producing the normalized input for the remaining lags.
        let mut energy = 0i32;
        for (dst, &src) in scratch.spectrum[begin..end]
            .iter_mut()
            .zip(&spectrum[begin..end])
        {
            let x = src.wrapping_shl(scaling[quarter] as u32);
            *dst = x;
            energy = energy.wrapping_add(f_mult(x, x) >> shift);
        }
        energies[quarter] = energy;
    }
    if energies[0] != 0 {
        let mut exponent = -1;
        let factor = normalization_factor(energies[0], -2 * scaling[0] + sum_shift[0] as i32, &mut exponent);
        lower[0] = scale_value(f_mult(energies[0], factor), exponent);
        let order = if config.low_delay {
            config.max_order
        } else {
            config.max_order.min((config.max_order + 3) / 3)
        };
        let values = band_correlations(&scratch.spectrum[edges[0]..edges[1]], order, sum_shift[0]);
        for lag in 1..=order {
            let window_index = if config.low_delay { lag } else { 3 * lag };
            let value = values[lag];
            lower[lag] = f_mult(scale_value(f_mult(value, factor), exponent), config.window[1][window_index]);
        }
    }
    if energies[1..].iter().any(|&v| v != 0) {
        let mut factors = [0i32; 4];
        let mut exponents = [0i32; 4];
        for q in 1..4 {
            if energies[q] != 0 {
                factors[q] = normalization_factor(energies[q], -2 * scaling[q] + sum_shift[q] as i32, &mut exponents[q]);
                exponents[q] -= 2;
            }
            upper[0] = upper[0].wrapping_add(scale_value(f_mult(energies[q], factors[q]), exponents[q]));
        }
        let correlations: [[i32; 13]; 3] = core::array::from_fn(|i| {
            let q = i + 1;
            if factors[q] == 0 {
                [0; 13]
            } else {
                band_correlations(&scratch.spectrum[edges[q]..edges[q + 1]], config.max_order, sum_shift[q])
            }
        });
        for lag in 1..=config.max_order {
            let mut sum = 0i32;
            for q in 1..4 {
                let value = correlations[q - 1][lag];
                sum = sum.wrapping_add(scale_value(f_mult(value, factors[q]), exponents[q]));
            }
            upper[lag] = f_mult(sum, config.window[0][lag]);
        }
    }
}
fn auto_to_parcor(ac: &mut [i32; 13], output: &mut [i16; 12], order: usize) -> i32 {
    output.fill(0);
    let first = ac[0];
    if first == 0 {
        return 1000;
    }
    let mut work = [0i32; 12];
    work[..order].copy_from_slice(&ac[1..=order]);
    for i in 0..order {
        let sign = work[i] >> 31;
        let numerator = work[i] ^ sign;
        if ac[0] < numerator {
            break;
        }
        let reflection = math::schur_div(numerator, ac[0], 16) ^ !sign;
        output[i] = (reflection >> 16) as i16;
        for j in (0..order - i).rev() {
            let a = f_mult(reflection, ac[j]);
            let b = f_mult(reflection, work[i + j]);
            work[i + j] = work[i + j].wrapping_add(a);
            ac[j] = ac[j].wrapping_add(b);
        }
        if ac[0] == 0 {
            break;
        }
    }
    if ac[0] <= 0 {
        return 0;
    }
    let n = count_leading_bits(first);
    let d = count_leading_bits(ac[0]);
    let fraction = math::schur_div(first.wrapping_shl(n as u32) >> 2, ac[0].wrapping_shl(d as u32) >> 1, 16);
    let (m, e) = normalized_product(fraction, 1000);
    scale_value_saturating(m, e + 1 - n + d)
}
#[expect(
    clippy::needless_range_loop,
    reason = "The bounded index unrolls the filter coefficient search on ARMv5TE and MIPS"
)]
fn quantize_coefficients(parcor: &[i16; 12], filter: &mut TnsFilter, order: usize, resolution: u8) -> i32 {
    let borders = if resolution == 3 { &BORDER3[..] } else { &BORDER4[..] };
    let bias = if resolution == 3 { 4 } else { 8 };
    for i in 0..order {
        let mut index = 0;
        for (j, &border) in borders.iter().enumerate() {
            if parcor[i] > border {
                index = j as i8;
            }
        }
        filter.coefficients[i] = index - bias;
    }
    filter.order = filter.coefficients[..order]
        .iter()
        .rposition(|&x| x != 0)
        .map_or(0, |i| i + 1) as u8;
    filter.coefficients[..filter.order as usize]
        .iter()
        .map(|&x| x as i32 * x as i32)
        .sum()
}
fn detect_window(config: &TnsConfig, spectrum: &[i32], analysis: &mut TnsAnalysis, w: usize, scratch: &mut TnsScratch) {
    analysis.merged = false;
    analysis.data.windows[w].coefficient_resolution = config.resolution;
    if !config.enabled || config.max_order == 0 {
        return;
    }
    let mut lower = [0i32; 13];
    let mut upper = [0i32; 13];
    let mut parcor = [0i16; 12];
    merged_autocorrelation(config, spectrum, &mut lower, &mut upper, scratch);
    let gain = auto_to_parcor(&mut upper, &mut parcor, config.limit_order[0]);
    analysis.prediction_gain[w][0] = gain;
    let data = &mut analysis.data.windows[w];
    let high = &mut data.filters[0];
    let sum = quantize_coefficients(&parcor, high, config.limit_order[0], config.resolution);
    high.length = (config.bands - config.start_band[0]) as u8;
    if gain > config.threshold[0] || sum > (config.limit_order[0] / 2 + 2) as i32 {
        analysis.active_filters[w][0] = true;
        data.filter_count = 1;
        if !config.short {
            let gain = auto_to_parcor(&mut lower, &mut parcor, config.limit_order[1]);
            analysis.prediction_gain[w][1] = gain;
            let low = &mut data.filters[1];
            let sum = quantize_coefficients(&parcor, low, config.limit_order[1], config.resolution);
            low.length = (config.start_band[0] - config.start_band[1]) as u8;
            if (gain > config.threshold[1] && gain < 16000 * config.limit_order[1] as i32)
                || (sum > 9 && sum < 22 * config.limit_order[1] as i32)
            {
                analysis.active_filters[w][1] = true;
                let difference = (0..config.limit_order[1])
                    .map(|i| (data.filters[0].coefficients[i] as i32 - data.filters[1].coefficients[i] as i32).abs())
                    .sum::<i32>();
                if difference < 2 {
                    analysis.merged = true;
                    let high = &mut data.filters[0];
                    high.length = (config.bands - config.start_band[1]) as u8;
                    let mut i = config.limit_order[1];
                    while i < high.order as usize && high.coefficients[i].abs() <= 1 {
                        i += 1;
                    }
                    while i > 0 && high.coefficients[i - 1] == 0 {
                        i -= 1;
                    }
                    if i < high.order as usize {
                        high.order = i as u8;
                    }
                } else {
                    data.filter_count += 1;
                }
            }
        }
    }
}

/// Copy the high filter when both stereo analyses have sufficiently similar
/// quantized reflection coefficients, using the original synchronization rule.
pub fn synchronize(config: &TnsConfig, destination: &mut TnsAnalysis, source: &TnsAnalysis) {
    for w in 0..config.windows() {
        let dest_active = destination.active_filters[w][0];
        let src_active = source.active_filters[w][0];
        if !dest_active && !src_active {
            continue;
        }
        let mut difference = 0;
        let mut compatible = true;
        for i in 0..config.max_order {
            let delta = (destination.data.windows[w].filters[0].coefficients[i] as i32
                - source.data.windows[w].filters[0].coefficients[i] as i32)
                .abs();
            difference += delta;
            if delta > 1 || difference > 2 {
                compatible = false;
                break;
            }
        }
        if compatible {
            if src_active {
                if !dest_active || destination.data.windows[w].filter_count > source.data.windows[w].filter_count {
                    destination.active_filters[w][0] = true;
                    destination.data.windows[w].filter_count = 1;
                }
                destination.merged = source.merged;
                destination.data.windows[w].filters[0] = source.data.windows[w].filters[0];
            } else {
                destination.active_filters[w][0] = false;
                destination.data.windows[w].filter_count = 0;
            }
        }
    }
}
fn parcor_to_lpc(reflection: &[i16; 12], order: usize, output: &mut [i16; 12]) -> i32 {
    if order == 0 {
        return 0;
    }
    let mut work = [0i32; 12];
    work[0] = (reflection[0] as i32) << 10;
    for i in 1..order {
        for j in 0..i / 2 {
            let a = work[j];
            let b = work[i - 1 - j];
            work[j] = work[j].wrapping_add(f_mult_sgl(b, reflection[i]));
            work[i - 1 - j] = work[i - 1 - j].wrapping_add(f_mult_sgl(a, reflection[i]));
        }
        if i & 1 != 0 {
            let j = i / 2;
            work[j] = work[j].wrapping_add(f_mult_sgl(work[j], reflection[i]));
        }
        work[i] = (reflection[i] as i32) << 10;
    }
    let maximum = work[..order]
        .iter()
        .map(|x| x.wrapping_abs())
        .max()
        .unwrap_or(0);
    let shift = count_leading_bits(maximum).min(6);
    for i in 0..order {
        output[i] = (work[i].wrapping_shl(shift as u32) >> 16) as i16;
    }
    6 - shift
}
fn filter_spectrum(spectrum: &mut [i32], coefficients: &[i16; 12], order: usize, exponent: i32) {
    if order == 0 {
        return;
    }
    let mut history = [0i32; 12];
    // Keep the circular coefficient sequence contiguous, as in the original
    // FIR, so its inner loop does not need integer division on small cores.
    let mut repeated = [0i16; 24];
    repeated[..order].copy_from_slice(&coefficients[..order]);
    repeated[order..2 * order].copy_from_slice(&coefficients[..order]);
    let mut index = 0usize;
    let shift = exponent + 1;
    for value in spectrum {
        let original = *value;
        let mut sum = original >> shift;
        let start = order - index;
        for (&sample, &coefficient) in history[..order].iter().zip(&repeated[start..start + order]) {
            sum = sum.wrapping_add(f_mult_div2_sgl(sample, coefficient));
        }
        index = if index == 0 { order - 1 } else { index - 1 };
        history[index] = original;
        *value = sum.wrapping_shl(shift as u32);
    }
}
/// Apply previously detected or synchronized coefficients. The caller must
/// provide the long-window headroom shift before calling this low-level API.
pub fn apply(config: &TnsConfig, spectrum: &mut [i32], analysis: &TnsAnalysis) -> Result<(), TnsError> {
    if spectrum.len() != config.frame_length {
        return Err(TnsError::InvalidSpectrum);
    }
    let length = config.frame_length / config.windows();
    // Validate public analysis metadata before touching the spectrum.
    for w in 0..config.windows() {
        let data = &analysis.data.windows[w];
        if data.filter_count > (if config.short { 1 } else { 2 })
            || (data.filter_count != 0
                && (!config.enabled || !analysis.active_filters[w][0] || data.coefficient_resolution != config.resolution))
            || (analysis.active_filters[w][0] && data.filter_count == 0)
            || (config.short && analysis.merged)
        {
            return Err(TnsError::InvalidAnalysis);
        }
        for filter in &data.filters[..data.filter_count as usize] {
            if filter.order as usize > config.max_order || filter.direction {
                return Err(TnsError::InvalidAnalysis);
            }
            let bound = if config.resolution == 3 { 4 } else { 8 };
            if filter.coefficients[..filter.order as usize]
                .iter()
                .any(|&c| c < -bound || c >= bound)
            {
                return Err(TnsError::InvalidAnalysis);
            }
        }
    }
    for w in 0..config.windows() {
        if !analysis.active_filters[w][0] {
            continue;
        }
        let data = &analysis.data.windows[w];
        let mut begin = if analysis.merged {
            config.start_line[1]
        } else {
            config.start_line[0]
        };
        let mut end = config.stop_line;
        for filter in &data.filters[..data.filter_count as usize] {
            let order = filter.order as usize;
            let mut reflection = [0i16; 12];
            let mut lpc = [0i16; 12];
            for i in 0..order {
                reflection[i] = if config.resolution == 3 {
                    COEFFICIENT3[(filter.coefficients[i] + 4) as usize]
                } else {
                    COEFFICIENT4[(filter.coefficients[i] + 8) as usize]
                };
            }
            let exponent = parcor_to_lpc(&reflection, order, &mut lpc);
            filter_spectrum(&mut spectrum[w * length + begin..w * length + end], &lpc, order, exponent);
            begin = config.start_line[1];
            end = config.start_line[0];
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tns_public_validation_preserves_input_on_invalid_metadata() {
        let config = Config::lc(24000, 1);
        let mut offsets = [0usize; 52];
        let original = crate::decoder_tables::band_offsets(config, false).unwrap();
        for (out, &value) in offsets.iter_mut().zip(original) {
            *out = value as usize;
        }
        let offsets = &offsets[..original.len()];
        let enabled = TnsConfig::new(config, 48000, false, offsets, offsets.len() - 1).unwrap();
        let disabled = TnsConfig::new(config, 48000, false, offsets, 0).unwrap();
        assert!(!disabled.enabled());
        let mut spectrum = [1234i32; 1024];
        let mut analysis = TnsAnalysis::default();
        analysis.active_filters[0][0] = true;
        analysis.data.windows[0].filter_count = 1;
        analysis.data.windows[0].coefficient_resolution = 4;
        analysis.data.windows[0].filters[0].order = 1;
        analysis.data.windows[0].filters[0].coefficients[0] = -1;
        assert_eq!(apply(&disabled, &mut spectrum, &analysis), Err(TnsError::InvalidAnalysis));
        assert_eq!(spectrum, [1234; 1024]);
        analysis.data.windows[0].filters[0].direction = true;
        assert_eq!(apply(&enabled, &mut spectrum, &analysis), Err(TnsError::InvalidAnalysis));
        assert_eq!(spectrum, [1234; 1024]);
        analysis.data.windows[0].filters[0].direction = false;
        analysis.data.windows[0].filters[0].order = 255;
        assert_eq!(apply(&enabled, &mut spectrum, &analysis), Err(TnsError::InvalidAnalysis));
        assert_eq!(spectrum, [1234; 1024]);
        spectrum[0] = i32::MIN;
        assert_eq!(
            detect(&enabled, &spectrum, &mut analysis, &mut TnsScratch::new()),
            Err(TnsError::InvalidSpectrum)
        );
    }
}

#[test]
fn adjacent_lags_preserve_scalar_rounding_and_short_tails() {
    let mut random = 17u32;
    let input: [i32; 128] = core::array::from_fn(|i| {
        random = random.wrapping_mul(1664525).wrapping_add(1013904223);
        if i % 7 == 0 { i32::MIN } else { random as i32 }
    });
    for input in [input, input.map(|v| v.max(i32::MIN + 1))] {
        for len in 0..=input.len() {
            for order in [3, 5, 10, 12] {
                for shift in [1, 4, 10] {
                    let actual = band_correlations(&input[..len], order, shift);
                    for (lag, &value) in actual[..=order].iter().enumerate().skip(1) {
                        assert_eq!(value, autocorrelation(&input, 0, len, lag, shift));
                    }
                }
            }
        }
    }
}
