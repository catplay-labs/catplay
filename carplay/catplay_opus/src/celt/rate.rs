//! Standard-mode CELT bit allocation; all array storage is fixed and local.
use crate::celt::entropy::{Coder, EntropyError};
use crate::celt::tables::{BAND_ALLOCATION, CACHE_BITS, CACHE_CAPS, CACHE_INDEX, EBANDS, LOG_N};

pub const BANDS: usize = 21;
pub const BITRES: i32 = 3;
const MAX_FINE_BITS: i32 = 8;
const LOG2_FRAC: [i32; 24] = [
    0, 8, 13, 16, 19, 21, 23, 24, 26, 27, 28, 29, 30, 31, 32, 32, 33, 34, 34, 35, 36, 36, 37, 37,
];

pub fn init_caps(lm: u8, channels: u8) -> Result<[i32; BANDS], EntropyError> {
    if lm > 3 || !(1..=2).contains(&channels) {
        return Err(EntropyError::InvalidConfiguration);
    }
    let c = channels as usize;
    let mut caps = [0; BANDS];
    for (i, cap) in caps.iter_mut().enumerate() {
        let n = ((EBANDS[i + 1] - EBANDS[i]) as i32) << lm;
        *cap = ((CACHE_CAPS[BANDS * (2 * lm as usize + c - 1) + i] as i32 + 64) * channels as i32 * n) >> 2;
    }
    Ok(caps)
}

/// Expand a standard Opus pulse index returned by [`bits_to_pulses`].
pub fn get_pulses(index: usize) -> usize {
    if index < 8 {
        index
    } else {
        (8 + (index & 7)) << ((index >> 3) - 1)
    }
}

/// Select the pulse index closest to the budget in eighths of a bit.
/// A nonpositive budget selects zero pulses for any supported band and LM.
pub fn bits_to_pulses(band: usize, lm: i32, bits: i32) -> Result<usize, EntropyError> {
    let cache = pulse_cache(band, lm)?;
    if bits <= 0 {
        return Ok(0);
    }
    let (mut lo, mut hi) = (0, cache[0] as usize);
    let bits = bits - 1;
    for _ in 0..6 {
        let mid = (lo + hi + 1) >> 1;
        if cache[mid] as i32 >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Ok(if bits - (if lo == 0 { -1 } else { cache[lo] as i32 }) <= cache[hi] as i32 - bits {
        lo
    } else {
        hi
    })
}
pub fn pulses_to_bits(band: usize, lm: i32, index: usize) -> Result<i32, EntropyError> {
    let cache = pulse_cache(band, lm)?;
    if index > cache[0] as usize {
        return Err(EntropyError::InvalidConfiguration);
    }
    Ok(if index == 0 { 0 } else { cache[index] as i32 + 1 })
}
pub(crate) fn pulse_cache(band: usize, lm: i32) -> Result<&'static [u8], EntropyError> {
    if band >= BANDS || !(-1..=3).contains(&lm) {
        return Err(EntropyError::InvalidConfiguration);
    }
    let offset = CACHE_INDEX[(lm + 1) as usize * BANDS + band];
    if offset < 0 {
        return Err(EntropyError::InvalidConfiguration);
    }
    Ok(&CACHE_BITS[offset as usize..])
}

#[derive(Clone, Copy, Debug)]
pub struct AllocationConfig {
    pub start: usize,
    pub end: usize,
    pub channels: u8,
    pub lm: u8,
    pub trim: u8,
    /// Available bits in units of 1/8 bit.
    pub total: i32,
    pub previous_bands: usize,
    pub signal_bandwidth: usize,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Allocation {
    /// PVQ budget in units of 1/8 bit, before converting to pulse counts.
    pub bits: [i32; BANDS],
    pub fine_bits: [i32; BANDS],
    pub fine_priority: [i32; BANDS],
    pub balance: i32,
    pub coded_bands: usize,
    pub intensity: usize,
    pub dual_stereo: bool,
}
impl Default for Allocation {
    fn default() -> Self {
        Self {
            bits: [0; BANDS],
            fine_bits: [0; BANDS],
            fine_priority: [0; BANDS],
            balance: 0,
            coded_bands: 0,
            intensity: 0,
            dual_stereo: false,
        }
    }
}

pub fn allocate(
    coder: &mut Coder<'_, '_>,
    cfg: AllocationConfig,
    offsets: &[i32; BANDS],
    caps: &[i32; BANDS],
    output: &mut Allocation,
) -> Result<(), EntropyError> {
    let AllocationConfig {
        start,
        end,
        channels,
        lm,
        trim,
        total,
        previous_bands,
        signal_bandwidth,
    } = cfg;
    if start >= end
        || end > BANDS
        || !(1..=2).contains(&channels)
        || lm > 3
        || trim > 10
        || !(-1_000_000..=1_000_000).contains(&total)
        || offsets.iter().any(|&v| !(0..=1_000_000).contains(&v))
        || caps.iter().any(|&v| !(0..=1_000_000).contains(&v))
        || (coder.is_encoding() && channels == 2 && !(start..=end).contains(&output.intensity))
    {
        return Err(EntropyError::InvalidConfiguration);
    }
    let c = channels as i32;
    let stereo = i32::from(c == 2);
    let lm = lm as i32;
    let mut total = total.max(0);
    let mut skip_start = start;
    let skip_rsv = if total >= 8 { 8 } else { 0 };
    total -= skip_rsv;
    let mut intensity_rsv = 0;
    let mut dual_rsv = 0;
    if c == 2 {
        intensity_rsv = LOG2_FRAC[end - start];
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_rsv = if total >= 8 { 8 } else { 0 };
            total -= dual_rsv;
        }
    }
    let mut bits1 = [0; BANDS];
    let mut bits2 = [0; BANDS];
    let mut thresh = [0; BANDS];
    let mut trim_offset = [0; BANDS];
    for j in start..end {
        let n = (EBANDS[j + 1] - EBANDS[j]) as i32;
        thresh[j] = (c << BITRES).max(((3 * n) << lm << BITRES) >> 4);
        trim_offset[j] = (c * n * (trim as i32 - 5 - lm) * (end - j - 1) as i32 * (1 << (lm + BITRES))) >> 6;
        if n << lm == 1 {
            trim_offset[j] -= c << BITRES;
        }
    }
    let (mut lo, mut hi) = (1i32, 10i32);
    loop {
        let mid = (lo + hi) >> 1;
        let mut done = false;
        let mut sum = 0;
        for j in (start..end).rev() {
            let n = (EBANDS[j + 1] - EBANDS[j]) as i32;
            let mut value = (c * n * (BAND_ALLOCATION[mid as usize * BANDS + j] as i32)) << lm >> 2;
            if value > 0 {
                value = (value + trim_offset[j]).max(0);
            }
            value += offsets[j];
            if value >= thresh[j] || done {
                done = true;
                sum += value.min(caps[j]);
            } else if value >= c << BITRES {
                sum += c << BITRES;
            }
        }
        if sum > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
        if lo > hi {
            break;
        }
    }
    hi = lo;
    lo -= 1;
    for j in start..end {
        let n = (EBANDS[j + 1] - EBANDS[j]) as i32;
        let mut b1 = (c * n * (BAND_ALLOCATION[lo as usize * BANDS + j] as i32)) << lm >> 2;
        let mut b2 = if hi >= 11 {
            caps[j]
        } else {
            (c * n * (BAND_ALLOCATION[hi as usize * BANDS + j] as i32)) << lm >> 2
        };
        if b1 > 0 {
            b1 = (b1 + trim_offset[j]).max(0);
        }
        if b2 > 0 {
            b2 = (b2 + trim_offset[j]).max(0);
        }
        if lo > 0 {
            b1 += offsets[j];
        }
        b2 += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        bits1[j] = b1;
        bits2[j] = (b2 - b1).max(0);
    }
    let floor = c << BITRES;
    lo = 0;
    hi = 64;
    for _ in 0..6 {
        let mid = (lo + hi) >> 1;
        let mut sum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let tmp = bits1[j] + ((mid * bits2[j]) >> 6);
            if tmp >= thresh[j] || done {
                done = true;
                sum += tmp.min(caps[j]);
            } else if tmp >= floor {
                sum += floor;
            }
        }
        if sum > total {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut sum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut tmp = bits1[j] + ((lo * bits2[j]) >> 6);
        if tmp < thresh[j] && !done {
            tmp = if tmp >= floor { floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(caps[j]);
        output.bits[j] = tmp;
        sum += tmp;
    }
    let mut coded = end;
    loop {
        let j = coded - 1;
        if j <= skip_start {
            total += skip_rsv;
            break;
        }
        let width = (EBANDS[coded] - EBANDS[start]) as i32;
        let mut left = total - sum;
        let per_coeff = left / width;
        left -= width * per_coeff;
        let rem = (left - (EBANDS[j] - EBANDS[start]) as i32).max(0);
        let band_width = (EBANDS[coded] - EBANDS[j]) as i32;
        let mut band_bits = output.bits[j] + per_coeff * band_width + rem;
        if band_bits >= thresh[j].max(floor + 8) {
            let depth = if coded > 17 { if j < previous_bands { 7 } else { 9 } } else { 0 };
            let keep = coded <= start + 2 || (band_bits > ((depth * band_width) << lm << BITRES) >> 4 && j <= signal_bandwidth);
            if coder.bit(keep, 1)? {
                break;
            }
            sum += 8;
            band_bits -= 8;
        }
        sum -= output.bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = LOG2_FRAC[j - start];
        }
        sum += intensity_rsv;
        if band_bits >= floor {
            sum += floor;
            output.bits[j] = floor;
        } else {
            output.bits[j] = 0;
        }
        coded -= 1;
    }
    if intensity_rsv > 0 {
        let intensity = output.intensity.min(coded).saturating_sub(start) as u32;
        output.intensity = start + coder.uint(intensity, (coded + 1 - start) as u32)? as usize;
    } else {
        output.intensity = 0;
    }
    if output.intensity <= start {
        total += dual_rsv;
        dual_rsv = 0;
    }
    output.dual_stereo = if dual_rsv > 0 { coder.bit(output.dual_stereo, 1)? } else { false };
    let width = (EBANDS[coded] - EBANDS[start]) as i32;
    let mut left = total - sum;
    let per_coeff = left / width;
    left -= width * per_coeff;
    for j in start..coded {
        output.bits[j] += per_coeff * (EBANDS[j + 1] - EBANDS[j]) as i32;
    }
    for j in start..coded {
        let tmp = left.min((EBANDS[j + 1] - EBANDS[j]) as i32);
        output.bits[j] += tmp;
        left -= tmp;
    }
    let mut balance = 0;
    for j in start..coded {
        let n = ((EBANDS[j + 1] - EBANDS[j]) as i32) << lm;
        let bit = output.bits[j] + balance;
        let mut excess;
        if n > 1 {
            excess = (bit - caps[j]).max(0);
            output.bits[j] = bit - excess;
            let den = c * n + i32::from(c == 2 && n > 2 && !output.dual_stereo && j < output.intensity);
            let nclogn = den * (LOG_N[j] as i32 + (lm << BITRES));
            let mut offset = (nclogn >> 1) - den * 21;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if output.bits[j] + offset < (den * 2) << BITRES {
                offset += nclogn >> 2;
            } else if output.bits[j] + offset < (den * 3) << BITRES {
                offset += nclogn >> 3;
            }
            let fine = (output.bits[j] + offset + (den << (BITRES - 1))).max(0);
            output.fine_bits[j] = (fine / den) >> BITRES;
            if c * output.fine_bits[j] > output.bits[j] >> BITRES {
                output.fine_bits[j] = output.bits[j] >> stereo >> BITRES;
            }
            output.fine_bits[j] = output.fine_bits[j].min(MAX_FINE_BITS);
            output.fine_priority[j] = i32::from(output.fine_bits[j] * (den << BITRES) >= output.bits[j] + offset);
            output.bits[j] -= (c * output.fine_bits[j]) << BITRES;
        } else {
            excess = (bit - (c << BITRES)).max(0);
            output.bits[j] = bit - excess;
            output.fine_bits[j] = 0;
            output.fine_priority[j] = 1;
        }
        if excess > 0 {
            let extra_fine = (excess >> (stereo + BITRES)).min(MAX_FINE_BITS - output.fine_bits[j]);
            output.fine_bits[j] += extra_fine;
            let extra_bits = (extra_fine * c) << BITRES;
            output.fine_priority[j] = i32::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
    }
    output.balance = balance;
    for j in coded..end {
        output.fine_bits[j] = output.bits[j] >> stereo >> BITRES;
        output.bits[j] = 0;
        output.fine_priority[j] = i32::from(output.fine_bits[j] < 1);
    }
    output.coded_bands = coded;
    Ok(())
}
