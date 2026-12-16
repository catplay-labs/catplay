//! FDK's initial scale-factor estimator and per-band analysis by synthesis.
//!
//! The compact encoder uses the original gain estimate, quantizer and local
//! distortion search. Inter-band afterburner assimilation and the full FDK
//! perceptual-entropy bit reservoir are separate from this initial profile.

use crate::fixed::f_mult;
use crate::math::{calc_ld_data, sqrt_fixed};
use crate::quantize::{QuantizeError, quantize_band_distortion};
use crate::sections::{BandLayout, MAX_GROUPED_BANDS, SectionError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScaleFactorError {
    InvalidLayout,
    Quantize(QuantizeError),
    Sections(SectionError),
}
impl From<QuantizeError> for ScaleFactorError {
    fn from(value: QuantizeError) -> Self {
        Self::Quantize(value)
    }
}
impl From<SectionError> for ScaleFactorError {
    fn from(value: SectionError) -> Self {
        Self::Sections(value)
    }
}

#[derive(Clone, Debug)]
pub struct ScaleFactors {
    pub global_gain: i32,
    pub values: [i32; MAX_GROUPED_BANDS],
    pub band_count: usize,
}
impl ScaleFactors {
    pub const fn new() -> Self {
        Self {
            global_gain: 0,
            values: [0; MAX_GROUPED_BANDS],
            band_count: 0,
        }
    }
}
impl Default for ScaleFactors {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ScaleFactorScratch {
    pub form_factor_ld: [i32; MAX_GROUPED_BANDS],
    quantized: [i16; 1024],
    trial: [i16; 1024],
}
impl ScaleFactorScratch {
    pub const fn new() -> Self {
        Self {
            form_factor_ld: [0; MAX_GROUPED_BANDS],
            quantized: [0; 1024],
            trial: [0; 1024],
        }
    }
}
impl Default for ScaleFactorScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Sum sqrt(abs(spectrum)) with FDK's six-bit normalization, then take log2.
pub fn form_factors(spectrum: &[i32], layout: BandLayout<'_>, output: &mut [i32]) -> Result<(), ScaleFactorError> {
    layout.validate(spectrum.len())?;
    if output.len() < layout.band_count() {
        return Err(ScaleFactorError::InvalidLayout);
    }
    output[..layout.band_count()].fill(i32::MIN);
    for group in (0..layout.band_count()).step_by(layout.bands_per_group) {
        for band in group..group + layout.max_sfb_per_group {
            output[band] = form_factor_and_peak(&spectrum[layout.offsets[band]..layout.offsets[band + 1]]).0;
        }
    }
    Ok(())
}

#[inline]
fn form_factor_and_peak(lines: &[i32]) -> (i32, i32) {
    let mut peak = 0;
    let mut sum = 0i32;
    for &value in lines {
        let magnitude = value.saturating_abs();
        peak = peak.max(magnitude);
        sum = sum.wrapping_add(sqrt_fixed(magnitude) >> 6);
    }
    (calc_ld_data(sum), peak)
}

/// Refine a gain by testing adjacent quantization steps, exactly as FDK
/// `improveScf`. Returns (chosen gain, distortion, lowest tested gain).
pub fn improve_gain(
    spectrum: &[i32],
    quantized: &mut [i16],
    trial: &mut [i16],
    threshold_ld: i32,
    mut gain: i32,
    minimum_gain: i32,
    dead_zone: bool,
) -> Result<(i32, i32, i32), QuantizeError> {
    if quantized.len() < spectrum.len() || trial.len() < spectrum.len() {
        return Err(QuantizeError::BufferTooSmall);
    }
    const DIST_FACTOR: i32 = -10_802_114;
    let mut distortion = quantize_band_distortion(gain, spectrum, quantized, dead_zone)?;
    let mut best_gain = gain;
    let mut best_distortion = distortion;
    let mut minimum_tested = gain;
    let bound = threshold_ld.wrapping_sub(DIST_FACTOR);
    if distortion > bound {
        let estimated = gain;
        gain += 1;
        distortion = quantize_band_distortion(gain, spectrum, trial, dead_zone)?;
        if distortion < best_distortion {
            best_gain = gain;
            best_distortion = distortion;
            quantized[..spectrum.len()].copy_from_slice(&trial[..spectrum.len()]);
        }
        gain = estimated;
        if best_distortion > bound && gain > minimum_gain {
            gain -= 1;
            distortion = quantize_band_distortion(gain, spectrum, trial, dead_zone)?;
            if distortion < best_distortion {
                best_gain = gain;
                best_distortion = distortion;
                quantized[..spectrum.len()].copy_from_slice(&trial[..spectrum.len()]);
            }
            minimum_tested = gain;
        }
    } else {
        let allowed = distortion.wrapping_sub(DIST_FACTOR).min(threshold_ld);
        gain += 1;
        distortion = quantize_band_distortion(gain, spectrum, trial, dead_zone)?;
        if distortion < allowed {
            minimum_tested = best_gain + 1;
            best_gain = gain;
            best_distortion = distortion;
            quantized[..spectrum.len()].copy_from_slice(&trial[..spectrum.len()]);
        }
    }
    Ok((best_gain, best_distortion, minimum_tested))
}

/// Estimate relative scale factors from masking thresholds. Inaudible bands
/// are zeroed as in FDK. `refine` enables the original local quantization-error
/// search; the encoder's later exact bit-count loop enforces the frame budget.
#[expect(
    clippy::too_many_arguments,
    reason = "Keep the public API for separate borrowed masking, output and scratch buffers"
)]
pub fn estimate(
    spectrum: &mut [i32],
    layout: BandLayout<'_>,
    energy_ld: &[i32],
    threshold_ld: &[i32],
    refine: bool,
    dead_zone: bool,
    output: &mut ScaleFactors,
    scratch: &mut ScaleFactorScratch,
) -> Result<(), ScaleFactorError> {
    estimate_inner::<true>(
        spectrum,
        layout,
        energy_ld,
        threshold_ld,
        QuantizerOptions { refine, dead_zone },
        output,
        scratch,
    )
}

pub(crate) struct QuantizerOptions {
    pub refine: bool,
    pub dead_zone: bool,
}

// Public callers can inspect all form factors. The streaming encoder only
// needs factors for bands above their masking threshold.
pub(crate) fn estimate_inner<const ALL_FACTORS: bool>(
    spectrum: &mut [i32],
    layout: BandLayout<'_>,
    energy_ld: &[i32],
    threshold_ld: &[i32],
    options: QuantizerOptions,
    output: &mut ScaleFactors,
    scratch: &mut ScaleFactorScratch,
) -> Result<(), ScaleFactorError> {
    layout.validate(spectrum.len())?;
    let bands = layout.band_count();
    if energy_ld.len() < bands || threshold_ld.len() < bands || spectrum.len() > 1024 {
        return Err(ScaleFactorError::InvalidLayout);
    }
    scratch.form_factor_ld[..bands].fill(i32::MIN);
    output.values.fill(i32::MIN);
    output.band_count = bands;
    let mut minimum = i32::MAX;
    for group in (0..bands).step_by(layout.bands_per_group) {
        for band in group..group + layout.max_sfb_per_group {
            let masked = energy_ld[band] <= threshold_ld[band];
            if !ALL_FACTORS && masked {
                continue;
            }
            let range = layout.offsets[band]..layout.offsets[band + 1];
            let (factor, max) = form_factor_and_peak(&spectrum[range.clone()]);
            scratch.form_factor_ld[band] = factor;
            if masked {
                continue;
            }
            let energy_part = scratch.form_factor_ld[band].wrapping_add(201_326_592);
            let threshold_part = threshold_ld[band].wrapping_add(92_438_688);
            let mut fraction = f_mult(646_457_024, threshold_part.wrapping_sub(energy_part));
            fraction = fraction.wrapping_add(f_mult(1_843_614_720, fraction >> 3));
            let mut gain = fraction >> 22;
            let bound = calc_ld_data(max).saturating_add(-581_606_912);
            let minimum_gain = (bound >> 23) + 1;
            gain = gain.max(minimum_gain);
            if options.refine {
                gain = improve_gain(
                    &spectrum[range.clone()],
                    &mut scratch.quantized[range.clone()],
                    &mut scratch.trial[range],
                    threshold_ld[band],
                    gain,
                    minimum_gain,
                    options.dead_zone,
                )?
                .0;
            }
            output.values[band] = gain;
            minimum = minimum.min(gain);
        }
    }
    let mut maximum = i32::MIN;
    if minimum != i32::MAX {
        for group in (0..bands).step_by(layout.bands_per_group) {
            for band in group..group + layout.max_sfb_per_group {
                if output.values[band] != i32::MIN {
                    output.values[band] = output.values[band].min(minimum + 60);
                    maximum = maximum.max(output.values[band]);
                }
            }
        }
    }
    output.global_gain = if maximum == i32::MIN { 0 } else { maximum };
    for group in (0..bands).step_by(layout.bands_per_group) {
        for band in group..group + layout.bands_per_group {
            if output.values[band] == i32::MIN {
                output.values[band] = 0;
                spectrum[layout.offsets[band]..layout.offsets[band + 1]].fill(0);
            } else {
                output.values[band] = maximum - output.values[band];
            }
        }
    }
    Ok(())
}
