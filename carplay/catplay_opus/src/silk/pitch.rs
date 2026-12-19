//! Fixed-point staged SILK pitch estimator, operating on the LPC residual.
use super::{math::*, tables::*};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PitchError {
    InvalidConfiguration,
    InvalidFrameLength,
}

/// Inputs corresponding to the reference pitch-analysis call, after LPC filtering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Config {
    pub fs_khz: u32,
    pub subframes: u8,
    /// Pitch-search complexity (0..=2), not the outer Opus complexity (0..=10).
    pub complexity: u8,
    pub threshold1_q16: i32,
    pub threshold2_q13: i32,
    pub previous_lag: i32,
    pub correlation_q15: i32,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pitch {
    pub voiced: bool,
    /// Unused entries for 10 ms frames are zero.
    pub lags: [i32; 4],
    pub lag_index: i16,
    pub contour_index: u8,
    pub correlation_q15: i32,
}
impl Pitch {
    const UNVOICED: Self = Self {
        voiced: false,
        lags: [0; 4],
        lag_index: 0,
        contour_index: 0,
        correlation_q15: 0,
    };
}

/// Caller-owned work buffers. No persistent history is stored here.
pub struct Scratch {
    scaled: [i16; 640],
    down8: [i16; 320],
    down4: [i16; 160],
    resample: [i32; 484],
    correlations: [i16; 528],
    stage3_correlation: [[[i32; 5]; 34]; 4],
    stage3_energy: [[[i32; 5]; 34]; 4],
}
impl Scratch {
    pub const fn new() -> Self {
        Self {
            scaled: [0; 640],
            down8: [0; 320],
            down4: [0; 160],
            resample: [0; 484],
            correlations: [0; 528],
            stage3_correlation: [[[0; 5]; 34]; 4],
            stage3_energy: [[[0; 5]; 34]; 4],
        }
    }
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Estimate pitch from 20 ms of history followed by 10/20 ms of residual.
/// Invalid configuration and input length are rejected before touching scratch.
pub fn estimate(input: &[i16], c: Config, s: &mut Scratch) -> Result<Pitch, PitchError> {
    if !matches!(c.fs_khz, 8 | 12 | 16)
        || !matches!(c.subframes, 2 | 4)
        || c.complexity > 2
        || !(0..=65536).contains(&c.threshold1_q16)
        || !(0..=8192).contains(&c.threshold2_q13)
        || !(0..=18 * c.fs_khz as i32).contains(&c.previous_lag)
        || !(0..=32768).contains(&c.correlation_q15)
    {
        return Err(PitchError::InvalidConfiguration);
    }
    let fs = c.fs_khz as usize;
    let sub = c.subframes as usize;
    let complexity = c.complexity as usize;
    let n = (20 + sub * 5) * fs;
    if input.len() != n {
        return Err(PitchError::InvalidFrameLength);
    }
    let (energy, shift) = sum_sqr_shift(input);
    let scale = shift as i32 + 3 - energy.leading_zeros() as i32;
    let frame = if scale > 0 {
        let scale = ((scale + 1) >> 1) as u32;
        for (out, &x) in s.scaled[..n].iter_mut().zip(input) {
            *out = x >> scale;
        }
        &s.scaled[..n]
    } else {
        input
    };
    let n8 = (20 + sub * 5) * 8;
    let n4 = (20 + sub * 5) * 4;
    let frame8 = match fs {
        16 => {
            down2(frame, &mut s.down8[..n8]);
            &s.down8[..n8]
        }
        12 => {
            down2_3(frame, &mut s.down8[..n8], &mut s.resample);
            &s.down8[..n8]
        }
        _ => frame,
    };
    down2(frame8, &mut s.down4[..n4]);
    for i in (1..n4).rev() {
        s.down4[i] = s.down4[i].saturating_add(s.down4[i - 1]);
    }
    let four = &s.down4[..n4];
    let corr = &mut s.correlations;
    corr[..sub / 2 * 65].fill(0);
    for k in 0..sub / 2 {
        let target = 80 + k * 40;
        let mut basis = target - 8;
        let mut xcorr = [0_i32; 65];
        crate::dsp::pitch_xcorr(&four[target..target + 40], &four[target - 72..target + 32], &mut xcorr).expect("stage1 correlation span");
        let mut normalizer = dot(four, target, target, 40)
            .wrapping_add(dot(four, basis, basis, 40))
            .wrapping_add(40 * 4000);
        corr[k * 65] = div32_var_q(xcorr[64], normalizer, 14) as i16;
        for d in 9..=72 {
            basis -= 1;
            normalizer = normalizer.wrapping_add(square(four[basis]) - square(four[basis + 40]));
            corr[k * 65 + d - 8] = div32_var_q(xcorr[72 - d], normalizer, 14) as i16;
        }
    }
    for lag in (8..=72).rev() {
        let v = if sub == 4 {
            i32::from(corr[lag - 8]) + i32::from(corr[65 + lag - 8])
        } else {
            i32::from(corr[lag - 8]) << 1
        };
        corr[lag - 8] = smlawb(v, v, -(lag as i32) << 4) as i16;
    }
    let mut search = [0_i32; 24];
    let count = 4 + 2 * complexity;
    top_k(&mut corr[..65], &mut search[..count]);
    let maximum = i32::from(corr[0]);
    if maximum < 3277 {
        return Ok(Pitch::UNVOICED);
    }
    let threshold = smulwb(c.threshold1_q16, maximum);
    let mut count = 0;
    for i in 0..4 + 2 * complexity {
        if i32::from(corr[i]) <= threshold {
            break;
        }
        search[i] = (search[i] + 8) << 1;
        count += 1;
    }
    let mut computed = [0_i16; 134];
    for &d in &search[..count] {
        computed[d as usize - 13] = 1;
    }
    for i in (16..147).rev() {
        computed[i - 13] += computed[i - 1 - 13] + computed[i - 2 - 13];
    }
    count = 0;
    for i in 16..=143 {
        if computed[i + 1 - 13] > 0 {
            search[count] = i as i32;
            count += 1;
        }
    }
    for i in (16..147).rev() {
        computed[i - 13] += computed[i - 1 - 13] + computed[i - 2 - 13] + computed[i - 3 - 13];
    }
    let mut computed_count = 0;
    for i in 16..147 {
        if computed[i - 13] > 0 {
            computed[computed_count] = (i - 2) as i16;
            computed_count += 1;
        }
    }
    corr[..sub * 132].fill(0);
    for k in 0..sub {
        let target = 160 + k * 40;
        let energy_target = dot(frame8, target, target, 40).wrapping_add(1);
        for &d in &computed[..computed_count] {
            let basis = target - d as usize;
            let cross = dot(frame8, target, basis, 40);
            corr[k * 132 + d as usize - 14] = if cross > 0 {
                div32_var_q(cross, energy_target.wrapping_add(dot(frame8, basis, basis, 40)), 14) as i16
            } else {
                0
            };
        }
    }
    let previous = match fs {
        12 => c.previous_lag * 2 / 3,
        16 => c.previous_lag >> 1,
        _ => c.previous_lag,
    };
    let previous_log = if previous > 0 { lin2log(previous) } else { 0 };
    let (book, size, book_count) = if sub == 4 {
        (&CB_LAGS_STAGE2[..], 11, if fs == 8 && complexity > 0 { 11 } else { 3 })
    } else {
        (&CB_LAGS_STAGE2_10_MS[..], 3, 3)
    };
    let mut best_corr = i32::MIN;
    let mut best_biased = i32::MIN;
    let mut best_book = 0;
    let mut lag = -1_i32;
    for &d in &search[..count] {
        let mut best_new = i32::MIN;
        let mut new_book = 0;
        for j in 0..book_count {
            let mut cc = 0_i32;
            for k in 0..sub {
                let sub_lag = d + i32::from(book[k * size + j]);
                cc += i32::from(corr[k * 132 + (sub_lag - 14) as usize]);
            }
            if cc > best_new {
                best_new = cc;
                new_book = j;
            }
        }
        let lag_log = lin2log(d);
        let mut biased = best_new - ((sub as i32 * 1638 * lag_log) >> 7);
        if previous > 0 {
            let delta = lag_log - previous_log;
            let delta_squared = (delta * delta) >> 7;
            // SMULBB uses signed low halves, including the Q15 boundary 32768.
            let prev_bias = (sub as i32 * 1638 * i32::from(c.correlation_q15 as i16)) >> 15;
            biased -= prev_bias * delta_squared / (delta_squared + 64);
        }
        if biased > best_biased && best_new > sub as i32 * c.threshold2_q13 && i32::from(CB_LAGS_STAGE2[new_book]) <= 16 {
            best_biased = biased;
            best_corr = best_new;
            lag = d;
            best_book = new_book;
        }
    }
    if lag < 0 {
        return Ok(Pitch::UNVOICED);
    }
    let mut result = Pitch {
        voiced: true,
        correlation_q15: (best_corr / sub as i32) << 2,
        ..Pitch::UNVOICED
    };
    if fs == 8 {
        for k in 0..sub {
            result.lags[k] = (lag + i32::from(book[k * size + best_book])).clamp(16, 144);
        }
        result.lag_index = (lag - 16) as i16;
        result.contour_index = best_book as u8;
        return Ok(result);
    }
    lag = if fs == 12 { (lag * 3) >> 1 } else { lag << 1 };
    let minimum = (2 * fs) as i32;
    let maximum = (18 * fs - 1) as i32;
    lag = lag.clamp(minimum, maximum);
    let start = (lag - 2).max(minimum);
    let end = (lag + 2).min(maximum);
    let (book, size, book_count, ranges) = if sub == 4 {
        (
            &CB_LAGS_STAGE3[..],
            34,
            NB_CBK_SEARCHS_STAGE3[complexity] as usize,
            &LAG_RANGE_STAGE3[complexity * 8..complexity * 8 + 8],
        )
    } else {
        (&CB_LAGS_STAGE3_10_MS[..], 12, 12, &LAG_RANGE_STAGE3_10_MS[..])
    };
    stage3(
        frame,
        start as usize,
        fs * 5,
        sub,
        book,
        size,
        book_count,
        ranges,
        &mut s.stage3_correlation,
        &mut s.stage3_energy,
    );
    let target = 20 * fs;
    let energy_target = dot(frame, target, target, sub * fs * 5).wrapping_add(1);
    let bias = 1638 / lag;
    let mut best = i32::MIN;
    let mut lag_new = lag;
    let mut book_new = 0;
    for d in start..=end {
        let offset = (d - start) as usize;
        for (j, &lag_offset) in CB_LAGS_STAGE3[..book_count].iter().enumerate() {
            let mut cross = 0_i32;
            let mut energy = energy_target;
            for k in 0..sub {
                cross = cross.wrapping_add(s.stage3_correlation[k][j][offset]);
                energy = energy.wrapping_add(s.stage3_energy[k][j][offset]);
            }
            let score = if cross > 0 {
                smulwb(div32_var_q(cross, energy, 14), 32767 - bias * j as i32)
            } else {
                0
            };
            if score > best && d + i32::from(lag_offset) <= maximum {
                best = score;
                lag_new = d;
                book_new = j;
            }
        }
    }
    for k in 0..sub {
        result.lags[k] = (lag_new + i32::from(book[k * size + book_new])).clamp(minimum, 18 * fs as i32);
    }
    result.lag_index = (lag_new - minimum) as i16;
    result.contour_index = book_new as u8;
    Ok(result)
}

fn square(x: i16) -> i32 {
    i32::from(x) * i32::from(x)
}
fn dot(frame: &[i16], a: usize, b: usize, n: usize) -> i32 {
    crate::dsp::inner_prod(&frame[a..a + n], &frame[b..b + n]).expect("validated pitch span")
}

fn top_k(values: &mut [i16], indices: &mut [i32]) {
    let k = indices.len();
    for (i, x) in indices.iter_mut().enumerate() {
        *x = i as i32;
    }
    for i in 1..k {
        let value = values[i];
        let mut j = i;
        while j > 0 && value > values[j - 1] {
            values[j] = values[j - 1];
            indices[j] = indices[j - 1];
            j -= 1;
        }
        values[j] = value;
        indices[j] = i as i32;
    }
    for i in k..values.len() {
        let value = values[i];
        if value > values[k - 1] {
            let mut j = k - 1;
            while j > 0 && value > values[j - 1] {
                values[j] = values[j - 1];
                indices[j] = indices[j - 1];
                j -= 1;
            }
            values[j] = value;
            indices[j] = i as i32;
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "Stage three writes separate correlation and energy tables")]
fn stage3(
    frame: &[i16],
    start: usize,
    sf: usize,
    sub: usize,
    book: &[i8],
    size: usize,
    count: usize,
    ranges: &[i8],
    correlations: &mut [[[i32; 5]; 34]; 4],
    energies: &mut [[[i32; 5]; 34]; 4],
) {
    for k in 0..sub {
        let target = sf * (4 + k);
        let low = i32::from(ranges[k * 2]);
        let high = i32::from(ranges[k * 2 + 1]);
        let mut cross = [0_i32; 22];
        let mut energy = [0_i32; 22];
        let mut xcorr = [0_i32; 22];
        let span = (high - low + 1) as usize;
        let base = (target as i32 - start as i32 - high) as usize;
        crate::dsp::pitch_xcorr(&frame[target..target + sf], &frame[base..base + sf + span - 1], &mut xcorr[..span])
            .expect("stage3 correlation span");
        for j in low..=high {
            cross[(j - low) as usize] = xcorr[(high - j) as usize];
        }
        let basis = (target as i32 - start as i32 - low) as usize;
        let mut e = dot(frame, basis, basis, sf);
        energy[0] = e;
        for i in 1..=(high - low) as usize {
            e -= square(frame[basis + sf - i]);
            e = e.saturating_add(square(frame[basis - i]));
            energy[i] = e;
        }
        for i in 0..count {
            let index = (i32::from(book[k * size + i]) - low) as usize;
            correlations[k][i].copy_from_slice(&cross[index..index + 5]);
            energies[k][i].copy_from_slice(&energy[index..index + 5]);
        }
    }
}

fn down2(input: &[i16], output: &mut [i16]) {
    let mut state = [0_i32; 2];
    for (k, pair) in input.as_chunks::<2>().0.iter().enumerate() {
        let v = i32::from(pair[0]) << 10;
        let y = v.wrapping_sub(state[0]);
        let x = smlawb(y, y, 39809 - 65536);
        let mut out = state[0].wrapping_add(x);
        state[0] = v.wrapping_add(x);
        let v = i32::from(pair[1]) << 10;
        let y = v.wrapping_sub(state[1]);
        let x = smulwb(y, 9872);
        out = out.wrapping_add(state[1]).wrapping_add(x);
        state[1] = v.wrapping_add(x);
        output[k] = sat16(rshift_round(out, 11));
    }
}
fn down2_3(input: &[i16], output: &mut [i16], buf: &mut [i32; 484]) {
    // Pitch calls the reference with zeroed six-word state and at most480
    // samples (one complete batch); no resampler state survives the call.
    let mut state = [0_i32; 2];
    buf[..4].fill(0);
    for (i, &sample) in input.iter().enumerate() {
        let value = state[0].wrapping_add(i32::from(sample) << 8);
        buf[4 + i] = value;
        let value = value.wrapping_shl(2);
        state[0] = smlawb(state[1], value, -2797);
        state[1] = smulwb(value, -6507);
    }
    for i in 0..input.len() / 3 {
        let base = i * 3;
        let mut v = smulwb(buf[base], 4697);
        v = smlawb(v, buf[base + 1], 10739);
        v = smlawb(v, buf[base + 2], 8276);
        v = smlawb(v, buf[base + 3], 1567);
        output[2 * i] = sat16(rshift_round(v, 6));
        let mut v = smulwb(buf[base + 1], 1567);
        v = smlawb(v, buf[base + 2], 8276);
        v = smlawb(v, buf[base + 3], 10739);
        v = smlawb(v, buf[base + 4], 4697);
        output[2 * i + 1] = sat16(rshift_round(v, 6));
    }
}
