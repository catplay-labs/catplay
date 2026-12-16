//! CELT Laplace energy coding and exact pulse-vector enumeration.
//! These routines borrow the caller's entropy coder and allocate no memory.

use crate::range::{RangeDecoder, RangeError};
use crate::range_encoder::{EncodeError, RangeEncoder};

mod tables;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntropyError {
    InvalidConfiguration,
    InvalidProbability,
    InvalidVector,
    UnsupportedVector,
    InvalidIndex,
    Decode(RangeError),
    Encode(EncodeError),
}

/// A borrowed coder for syntax shared by the CELT encoder and decoder.
pub enum Coder<'a, 'b> {
    Encode(&'a mut RangeEncoder<'b>),
    Decode(&'a mut RangeDecoder<'b>),
}
impl Coder<'_, '_> {
    pub fn is_encoding(&self) -> bool {
        matches!(self, Self::Encode(_))
    }
    pub fn tell(&self) -> u32 {
        match self {
            Self::Encode(c) => c.tell(),
            Self::Decode(c) => c.tell(),
        }
    }
    pub fn tell_frac(&self) -> u32 {
        match self {
            Self::Encode(c) => c.tell_frac(),
            Self::Decode(c) => c.tell_frac(),
        }
    }
    pub fn bit(&mut self, value: bool, logp: u32) -> Result<bool, EntropyError> {
        Ok(match self {
            Self::Encode(c) => {
                c.bit_logp(value, logp)?;
                value
            }
            Self::Decode(c) => c.bit_logp(logp)?,
        })
    }
    pub fn uint(&mut self, value: u32, total: u32) -> Result<u32, EntropyError> {
        Ok(match self {
            Self::Encode(c) => {
                c.uint(value, total)?;
                value
            }
            Self::Decode(c) => c.uint(total)?,
        })
    }
    pub fn raw(&mut self, value: u32, bits: u32) -> Result<u32, EntropyError> {
        Ok(match self {
            Self::Encode(c) => {
                c.bits(value, bits)?;
                value
            }
            Self::Decode(c) => c.bits(bits)?,
        })
    }
    pub fn icdf(&mut self, value: usize, model: &crate::range::Icdf8<'_>) -> Result<usize, EntropyError> {
        Ok(match self {
            Self::Encode(c) => {
                c.icdf(value, model)?;
                value
            }
            Self::Decode(c) => c.icdf(model)?,
        })
    }
}
impl From<RangeError> for EntropyError {
    fn from(error: RangeError) -> Self {
        Self::Decode(error)
    }
}
impl From<EncodeError> for EntropyError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

fn laplace_frequency(fs: u32, decay: u32) -> Result<u32, EntropyError> {
    // At least 16 positive/negative tail pairs must retain one frequency each.
    if fs == 0 || fs > 32736 || decay > 16384 {
        return Err(EntropyError::InvalidProbability);
    }
    Ok(((32768 - 32 - fs) * (16384 - decay)) >> 15)
}

/// Encode a signed energy delta and return the possibly tail-clipped delta.
pub fn laplace_encode(encoder: &mut RangeEncoder<'_>, value: i32, mut fs: u32, decay: u32) -> Result<i32, EntropyError> {
    let first = laplace_frequency(fs, decay)?;
    let mut result = value;
    let mut low = 0;
    if value != 0 {
        let sign = -i32::from(value < 0);
        let magnitude = value.unsigned_abs();
        low = fs;
        fs = first;
        let mut i = 1u32;
        while fs > 0 && i < magnitude {
            fs *= 2;
            low += fs + 2;
            fs = (fs * decay) >> 15;
            i += 1;
        }
        if fs == 0 {
            let maximum = ((32768 - low) as i32 - sign) >> 1;
            if maximum <= 0 {
                return Err(EntropyError::InvalidProbability);
            }
            let delta = (magnitude - i).min(maximum as u32 - 1);
            low += (2 * delta as i32 + 1 + sign) as u32;
            fs = 1.min(32768 - low);
            result = ((i + delta) as i32 + sign) ^ sign;
        } else {
            fs += 1;
            low += fs & !(sign as u32);
        }
    }
    encoder.encode_bin(low, low + fs, 15)?;
    Ok(result)
}

pub fn laplace_decode(decoder: &mut RangeDecoder<'_>, mut fs: u32, decay: u32) -> Result<i32, EntropyError> {
    let first = laplace_frequency(fs, decay)?;
    let frequency = decoder.decode_bin(15)?;
    let mut value = 0;
    let mut low = 0;
    if frequency >= fs {
        value = 1;
        low = fs;
        fs = first + 1;
        while fs > 1 && frequency >= low + 2 * fs {
            fs *= 2;
            low += fs;
            fs = (((fs - 2) * decay) >> 15) + 1;
            value += 1;
        }
        if fs <= 1 {
            let delta = (frequency - low) >> 1;
            value += delta as i32;
            low += 2 * delta;
        }
        if frequency < low + fs {
            value = -value;
        } else {
            low += fs;
        }
    }
    decoder.update(low, (low + fs).min(32768), 32768)?;
    Ok(value)
}

const ROW_OFFSET: [usize; 15] = [0, 176, 351, 525, 698, 870, 1041, 1131, 1178, 1207, 1226, 1240, 1248, 1254, 1257];
const ROW_LAST: [usize; 15] = [176, 176, 176, 176, 176, 176, 96, 54, 37, 28, 24, 19, 18, 16, 14];

#[inline]
fn u(n: usize, k: usize) -> Option<u32> {
    let row = n.min(k);
    let column = n.max(k);
    if row >= ROW_OFFSET.len() || column > ROW_LAST[row] {
        return None;
    }
    Some(tables::PVQ_U_DATA[ROW_OFFSET[row] + column])
}

/// Number of signed integer vectors with the given dimension and L1 norm.
/// Returns `None` outside the standard Opus table or when the count exceeds u32.
pub fn pulse_count(dimensions: usize, pulses: usize) -> Option<u32> {
    if dimensions < 2 || pulses == 0 || pulses > 128 {
        return None;
    }
    u(dimensions, pulses)?.checked_add(u(dimensions, pulses + 1)?)
}

/// Enumerate a nonzero signed pulse vector using the Opus codeword order.
pub fn pulse_index(vector: &[i32]) -> Result<(u32, u32), EntropyError> {
    let n = vector.len();
    let pulses = vector
        .iter()
        .try_fold(0u32, |sum, &x| sum.checked_add(x.unsigned_abs()))
        .ok_or(EntropyError::InvalidVector)?;
    let total = pulse_count(n, pulses as usize).ok_or(EntropyError::UnsupportedVector)?;
    let mut j = n - 1;
    let mut index = u32::from(vector[j] < 0);
    let mut k = vector[j].unsigned_abs() as usize;
    while j > 0 {
        j -= 1;
        index += u(n - j, k).ok_or(EntropyError::UnsupportedVector)?;
        k += vector[j].unsigned_abs() as usize;
        if vector[j] < 0 {
            index += u(n - j, k + 1).ok_or(EntropyError::UnsupportedVector)?;
        }
    }
    if index >= total {
        return Err(EntropyError::InvalidVector);
    }
    Ok((index, total))
}

/// Recover a pulse vector from its index; returns its sum of squared entries.
pub fn pulse_vector(pulses: usize, index: u32, output: &mut [i32]) -> Result<i32, EntropyError> {
    let total = pulse_count(output.len(), pulses).ok_or(EntropyError::UnsupportedVector)?;
    if index >= total {
        return Err(EntropyError::InvalidIndex);
    }
    Ok(pulse_vector_validated(pulses, index, output))
}

// Both callers validate the codebook; RangeDecoder::uint bounds its result.
fn pulse_vector_validated(mut pulses: usize, mut index: u32, output: &mut [i32]) -> i32 {
    let mut n = output.len();
    let (body, tail) = output.split_at_mut(n - 2);
    // The L1 norm is at most 128, so energy is at most 128 squared.
    // The codebook traversal only decreases n, pulses and the residual index.
    let mut energy = 0i32;
    // The validated initial codeword bounds every subsequent row/column.
    // Use the known n/k ordering directly, as the C CWRS traversal does.
    for sample in body {
        let mut p;
        let sign;
        let old;
        if pulses >= n {
            let row = &tables::PVQ_U_DATA[ROW_OFFSET[n]..];
            p = row[pulses.wrapping_add(1)];
            sign = -i32::from(index >= p);
            index = index.wrapping_sub(p & sign as u32);
            old = pulses;
            let q = row[n];
            if q > index {
                pulses = n;
                loop {
                    pulses = pulses.wrapping_sub(1);
                    p = tables::PVQ_U_DATA[ROW_OFFSET[pulses].wrapping_add(n)];
                    if p <= index {
                        break;
                    }
                }
            } else {
                p = row[pulses];
                while p > index {
                    pulses = pulses.wrapping_sub(1);
                    p = row[pulses];
                }
            }
            index = index.wrapping_sub(p);
            let value = (old.wrapping_sub(pulses) as i32).wrapping_add(sign) ^ sign;
            *sample = value;
            energy = energy.wrapping_add(value.wrapping_mul(value));
        } else {
            p = tables::PVQ_U_DATA[ROW_OFFSET[pulses].wrapping_add(n)];
            let q = tables::PVQ_U_DATA[ROW_OFFSET[pulses.wrapping_add(1)].wrapping_add(n)];
            if p <= index && index < q {
                index = index.wrapping_sub(p);
                *sample = 0;
            } else {
                sign = -i32::from(index >= q);
                index = index.wrapping_sub(q & sign as u32);
                old = pulses;
                loop {
                    pulses = pulses.wrapping_sub(1);
                    p = tables::PVQ_U_DATA[ROW_OFFSET[pulses].wrapping_add(n)];
                    if p <= index {
                        break;
                    }
                }
                index = index.wrapping_sub(p);
                let value = (old.wrapping_sub(pulses) as i32).wrapping_add(sign) ^ sign;
                *sample = value;
                energy = energy.wrapping_add(value.wrapping_mul(value));
            }
        }
        n = n.wrapping_sub(1);
    }
    let p = (2 * pulses + 1) as u32;
    let sign = -i32::from(index >= p);
    index = index.wrapping_sub(p & sign as u32);
    let old = pulses;
    pulses = ((index + 1) >> 1) as usize;
    if pulses != 0 {
        index -= (2 * pulses - 1) as u32;
    }
    let value = (old.wrapping_sub(pulses) as i32).wrapping_add(sign) ^ sign;
    tail[0] = value;
    energy = energy.wrapping_add(value.wrapping_mul(value));
    let sign = -(index as i32);
    let value = (pulses as i32 + sign) ^ sign;
    tail[1] = value;
    energy = energy.wrapping_add(value.wrapping_mul(value));
    energy
}

pub fn encode_pulses(encoder: &mut RangeEncoder<'_>, vector: &[i32]) -> Result<(), EntropyError> {
    let (index, total) = pulse_index(vector)?;
    encoder.uint(index, total)?;
    Ok(())
}

pub fn decode_pulses(decoder: &mut RangeDecoder<'_>, pulses: usize, vector: &mut [i32]) -> Result<i32, EntropyError> {
    let total = pulse_count(vector.len(), pulses).ok_or(EntropyError::UnsupportedVector)?;
    decode_pulses_validated(decoder, pulses, vector, total)
}

// Callers obtain total from pulse_count for this vector and pulse budget.
pub(super) fn decode_pulses_validated(
    decoder: &mut RangeDecoder<'_>,
    pulses: usize,
    vector: &mut [i32],
    total: u32,
) -> Result<i32, EntropyError> {
    let index = decoder.uint(total)?;
    Ok(pulse_vector_validated(pulses, index, vector))
}

#[test]
fn pulse_vectors_round_trip_codebook_edges() {
    let mut output = [0; 176];
    for n in 2..=output.len() {
        for pulses in 1..=128 {
            let Some(total) = pulse_count(n, pulses) else { continue };
            let samples = &mut output[..n];
            for index in [0, 1, total / 2 - 1, total / 2, total - 2, total - 1] {
                let energy = pulse_vector(pulses, index, samples).unwrap();
                assert_eq!(pulse_index(samples), Ok((index, total)));
                assert_eq!(energy, samples.iter().map(|&x| x * x).sum());
            }
            assert_eq!(pulse_vector(pulses, total, samples), Err(EntropyError::InvalidIndex));
        }
    }
}
