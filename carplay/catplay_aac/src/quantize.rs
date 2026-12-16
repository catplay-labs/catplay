//! Fixed-point AAC spectral quantization and reconstruction error estimation.
//!
//! Tables, rounding and the optional dead-zone bias follow FDK.
//! Buffers belong to the caller; an error may leave a partially written output.

use crate::fixed::{count_leading_bits, f_mult, mul_coef_div2, mul_coefs_div2, scale_value};
use crate::math::calc_ld_data;
use crate::quant_tables::*;

pub const MAX_QUANTIZED_VALUE: i32 = 8191;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantizeError {
    BufferTooSmall,
    InvalidGain,
    InvalidBands,
    QuantizerOverflow,
    ReconstructionOverflow,
}

/// Quantize Q31 MDCT coefficients. `gain` is the internal FDK gain before the
/// bitstream's normalization offset; larger values produce coarser quantization.
pub fn quantize_lines(gain: i32, spectrum: &[i32], quantized: &mut [i16], dead_zone: bool) -> Result<(), QuantizeError> {
    if quantized.len() < spectrum.len() {
        return Err(QuantizeError::BufferTooSmall);
    }
    check_gain(gain)?;
    let quantizer = QUANTIZER[((-gain) & 3) as usize];
    let exponent_base = ((-gain) >> 2) + 3;
    // For exponent < 0 the shift is at least 15. Even the largest
    // table product plus bias yields 19469 + 13284 < 32768. Test
    // the equivalent magnitude bound before normalization. Products
    // are strictly smaller than 2^31, and zero must always be skipped.
    let minimum = 1u32 << (31 - exponent_base).clamp(0, 31);
    // FL2FXCONST_DBL(0.23f), FL2FXCONST_DBL(-0.0946f + 0.5f), then >>16.
    let bias = if dead_zone { 7536 } else { 13284 };
    for (&input, output) in spectrum.iter().zip(quantized.iter_mut()) {
        let value = mul_coef_div2(input, quantizer);
        let magnitude = value.unsigned_abs();
        if magnitude < minimum {
            *output = 0;
            continue;
        }
        let zeros = crate::fixed::clz(magnitude);
        let exponent = exponent_base - zeros as i32;
        // At exponent 19 even the smallest output exceeds 8191.
        // Higher exponents would require a negative shift.
        if exponent >= 19 {
            return Err(QuantizeError::QuantizerOverflow);
        }
        let index = ((magnitude.wrapping_shl(zeros) >> 22) & 511) as usize;
        let mantissa = mul_coefs_div2(MANTISSA_3_4[index], EXPONENT_3_4[(exponent & 3) as usize]);
        // The remaining exponents 0..=18 give shifts 12, 9, 6, 3 or 0.
        let shift = 12 - 3 * (exponent >> 2);
        let quantized_value = (bias + mantissa.wrapping_shr(shift as u32)) >> 15;
        if quantized_value > MAX_QUANTIZED_VALUE {
            return Err(QuantizeError::QuantizerOverflow);
        }
        *output = if value < 0 { -quantized_value } else { quantized_value } as i16;
    }
    Ok(())
}

/// Reconstruct quantized lines using the encoder's FDK inverse-quantization
/// tables. Output has one extra headroom bit: it corresponds to `input >> 1`.
pub fn inverse_quantize_lines(gain: i32, quantized: &[i16], spectrum: &mut [i32]) -> Result<(), QuantizeError> {
    if spectrum.len() < quantized.len() {
        return Err(QuantizeError::BufferTooSmall);
    }
    check_gain(gain)?;
    for (&input, output) in quantized.iter().zip(spectrum.iter_mut()) {
        *output = inverse_line(gain, input)?;
    }
    Ok(())
}

#[inline]
fn inverse_line(gain: i32, input: i16) -> Result<i32, QuantizeError> {
    let v = inverse_magnitude(gain, input)?;
    Ok(if input < 0 { -v } else { v })
}

// Reuse the normalized inverse power for small symbols during gain
// refinement. Only the low two gain bits affect the mantissa.
const SMALL_INVERSE: [[(i32, i32); 32]; 4] = {
    let mut table = [[(0, 0); 32]; 4];
    let mut phase = 0;
    while phase < 4 {
        let mut i = 1u32;
        while i < 32 {
            let norm = i.leading_zeros() - 1;
            let index = ((i << norm) >> 21 & 511) as usize;
            let combined = phase * 14 + (31 - norm) as usize;
            let value = (MANTISSA_4_3[index] as i64 * INVERSE_MANTISSA[combined] as i64) >> 32;
            table[phase][i as usize] = ((value as i32) << 1, INVERSE_EXPONENT[combined] as i32 - 1);
            i += 1;
        }
        phase += 1;
    }
    table
};

#[inline]
fn inverse_magnitude(gain: i32, input: i16) -> Result<i32, QuantizeError> {
    if input == 0 {
        return Ok(0);
    }
    let magnitude = usize::from(input.unsigned_abs());
    let phase = gain as usize & 3;
    let (value, exponent) = if magnitude < 32 {
        SMALL_INVERSE[phase][magnitude]
    } else {
        if magnitude > MAX_QUANTIZED_VALUE as usize {
            return Err(QuantizeError::QuantizerOverflow);
        }
        let normalization = crate::fixed::clz(magnitude as u32) - 1;
        let exponent = 31 - normalization;
        let index = (magnitude << normalization >> 21) & 511;
        let combined = phase * 14 + exponent as usize;
        (
            f_mult(MANTISSA_4_3[index], INVERSE_MANTISSA[combined]),
            INVERSE_EXPONENT[combined] as i32 - 1,
        )
    };
    let shift = -(gain >> 2) - exponent;
    let value = if shift >= 0 {
        value >> shift.min(31)
    } else {
        let left = -shift;
        if left > 31 || (value as i64) << left > i32::MAX as i64 {
            return Err(QuantizeError::ReconstructionOverflow);
        }
        value << left
    };
    Ok(value)
}

#[inline]
fn check_gain(gain: i32) -> Result<(), QuantizeError> {
    if (-256..=255).contains(&gain) {
        Ok(())
    } else {
        Err(QuantizeError::InvalidGain)
    }
}

/// Quantize the active scale-factor bands of each window group. Inactive bands
/// are zeroed, so stale coefficients cannot leak into a later spectral payload.
#[expect(
    clippy::too_many_arguments,
    reason = "Keep the public API for caller-supplied band layouts and quantizer buffers"
)]
pub fn quantize_spectrum(
    spectrum: &[i32],
    quantized: &mut [i16],
    offsets: &[usize],
    bands_per_group: usize,
    max_sfb_per_group: usize,
    global_gain: i32,
    scale_factors: &[i32],
    dead_zone: bool,
) -> Result<(), QuantizeError> {
    if offsets.len() < 2
        || bands_per_group == 0
        || max_sfb_per_group > bands_per_group
        || !(offsets.len() - 1).is_multiple_of(bands_per_group)
        || scale_factors.len() < offsets.len() - 1
        || offsets.windows(2).any(|w| w[0] > w[1])
    {
        return Err(QuantizeError::InvalidBands);
    }
    let end = *offsets.last().unwrap();
    if end > spectrum.len() || end > quantized.len() {
        return Err(QuantizeError::BufferTooSmall);
    }
    quantized[..end].fill(0);
    for group in (0..offsets.len() - 1).step_by(bands_per_group) {
        for band in group..group + max_sfb_per_group {
            let gain = global_gain
                .checked_sub(scale_factors[band])
                .ok_or(QuantizeError::InvalidGain)?;
            let range = offsets[band]..offsets[band + 1];
            quantize_lines(gain, &spectrum[range.clone()], &mut quantized[range], dead_zone)?;
        }
    }
    Ok(())
}

#[inline]
fn squared_error(input: i32, reconstructed: i32) -> i32 {
    let difference = (reconstructed.wrapping_abs() - (input >> 1).wrapping_abs()).wrapping_abs();
    // With at least two spare bits, FDK's normalization and subsequent
    // right shift cancel. The low bit dropped by f_mult is shifted out too.
    if difference < 1 << 29 {
        return ((i64::from(difference) * i64::from(difference)) >> 29) as i32;
    }
    let scale = count_leading_bits(difference);
    let normalized = scale_value(difference, scale);
    let power = f_mult(normalized, normalized);
    scale_value(power, -(2 * (scale - 1)).min(31))
}

/// Quantize one scale-factor band and return log2 distortion in FDK Q25 format.
pub fn quantize_band_distortion(gain: i32, spectrum: &[i32], quantized: &mut [i16], dead_zone: bool) -> Result<i32, QuantizeError> {
    quantize_lines(gain, spectrum, quantized, dead_zone)?;
    let mut distortion = 0i32;
    for (&input, &q) in spectrum.iter().zip(quantized.iter()) {
        distortion = distortion.wrapping_add(squared_error(input, inverse_magnitude(gain, q)?));
    }
    Ok(calc_ld_data(distortion))
}

/// Return reconstructed energy and distortion, both log2 values in Q25.
pub fn band_energy_and_distortion(gain: i32, spectrum: &[i32], quantized: &[i16]) -> Result<(i32, i32), QuantizeError> {
    check_gain(gain)?;
    if quantized.len() < spectrum.len() {
        return Err(QuantizeError::BufferTooSmall);
    }
    let mut energy = 0i32;
    let mut distortion = 0i32;
    for (&input, &q) in spectrum.iter().zip(quantized.iter()) {
        let value = inverse_line(gain, q)?;
        energy = energy.wrapping_add(f_mult(value, value));
        distortion = distortion.wrapping_add(squared_error(input, value));
    }
    Ok((calc_ld_data(energy).wrapping_add(67_108_864), calc_ld_data(distortion)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quantizer_exponent_boundaries() {
        for m in MANTISSA_3_4 {
            for e in EXPONENT_3_4 {
                let product = mul_coefs_div2(m, e);
                assert!(product >= 0 && (product >> 15) + 13284 < 32768);
            }
            assert!((mul_coefs_div2(m, EXPONENT_3_4[3]) + 7536) >> 15 > MAX_QUANTIZED_VALUE);
        }
        for gain in -256..=255 {
            let quantizer = QUANTIZER[((-gain) & 3) as usize];
            let base = ((-gain) >> 2) + 3;
            let minimum = 1u32 << (31 - base).clamp(0, 31);
            for input in [i32::MIN, 0, i32::MAX] {
                assert!(mul_coef_div2(input, quantizer).unsigned_abs() < (1u32 << 31));
            }
            for magnitude in [0, 1, minimum - 1, minimum, minimum + 1, i32::MAX as u32] {
                if magnitude < (1u32 << 31) {
                    assert_eq!(magnitude < minimum, magnitude == 0 || base < magnitude.leading_zeros() as i32);
                }
            }
        }
    }

    #[test]
    fn invalid_arguments_are_bounded() {
        assert_eq!(quantize_lines(i32::MIN, &[1], &mut [0], false), Err(QuantizeError::InvalidGain));
        assert_eq!(
            quantize_lines(-200, &[i32::MAX], &mut [0], false),
            Err(QuantizeError::QuantizerOverflow)
        );
        assert_eq!(
            inverse_quantize_lines(0, &[i16::MIN], &mut [0]),
            Err(QuantizeError::QuantizerOverflow)
        );
        assert_eq!(
            inverse_quantize_lines(255, &[8191], &mut [0]),
            Err(QuantizeError::ReconstructionOverflow)
        );
        let mut output = [7; 8];
        assert_eq!(
            quantize_spectrum(&[0; 8], &mut output, &[0, 9], 1, 1, -40, &[0], false),
            Err(QuantizeError::BufferTooSmall)
        );
        quantize_lines(-40, &[0; 8], &mut output, false).unwrap();
        assert_eq!(output, [0; 8]);
    }
}

#[test]
fn distortion_matches_normalized_square() {
    for exponent in 0..31 {
        for offset in [-1, 0, 1, 13579] {
            let d = (1i32 << exponent) + offset;
            let scale = count_leading_bits(d);
            let normalized = scale_value(d, scale);
            let expected = scale_value(f_mult(normalized, normalized), -(2 * (scale - 1)).min(31));
            assert_eq!(squared_error(0, d), expected);
        }
    }
}
