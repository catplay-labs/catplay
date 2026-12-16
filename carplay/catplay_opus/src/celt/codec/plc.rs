//! Classical fixed-point CELT periodic packet-loss concealment.

use super::{CodecError, CodecScratch, HISTORY, MonoDecoder, OVERLAP, Postfilter, SIGNAL_LIMIT, WINDOW, comb_filter};
use crate::celt::math::{frac_div32, ilog2, sqrt, zlog2};
use crate::celt::mul16_32_q15;
use crate::fixed::{FAST_INT64, mul16_16, mul16_16_p15, mul16_16_q15, mul32_32_q16, mul32_32_q31, pshr32, vshr32};

const ORDER: usize = 24;
const MAX_PERIOD: usize = 1024;
const PITCH_MAX: usize = 720;
const PITCH_MIN: usize = 100;
const MAX_EXCITATION: usize = 2 * PITCH_MAX;

pub(super) struct PlcScratch {
    lowpass: [i16; HISTORY / 2],
    coarse_x: [i16; (HISTORY - PITCH_MAX) / 4],
    coarse_y: [i16; (HISTORY - PITCH_MIN) / 4],
    correlation: [i32; (PITCH_MAX - PITCH_MIN) / 2],
    windowed: [i16; MAX_PERIOD],
    signal: [i16; MAX_EXCITATION + ORDER],
    excitation: [i16; MAX_EXCITATION],
    filtered: [i32; OVERLAP],
    old_overlap: [i32; OVERLAP / 2],
}
impl PlcScratch {
    pub const fn new() -> Self {
        Self {
            lowpass: [0; HISTORY / 2],
            coarse_x: [0; (HISTORY - PITCH_MAX) / 4],
            coarse_y: [0; (HISTORY - PITCH_MIN) / 4],
            correlation: [0; (PITCH_MAX - PITCH_MIN) / 2],
            windowed: [0; MAX_PERIOD],
            signal: [0; MAX_EXCITATION + ORDER],
            excitation: [0; MAX_EXCITATION],
            filtered: [0; OVERLAP],
            old_overlap: [0; OVERLAP / 2],
        }
    }
}

#[inline]
fn round_signal(value: i32) -> i16 {
    pshr32(value, 12).clamp(-32767, 32767) as i16
}
fn maxabs16(x: &[i16]) -> i32 {
    x.iter().map(|&v| (v as i32).abs()).max().unwrap_or(0)
}

fn autocorrelation(input: &[i16], order: usize, window: bool, out: &mut [i32], work: &mut [i16; MAX_PERIOD]) {
    let n = input.len();
    work[..n].copy_from_slice(input);
    if window {
        for i in 0..OVERLAP {
            work[i] = mul16_16_q15(input[i], WINDOW[i]) as i16;
            work[n - 1 - i] = mul16_16_q15(input[n - 1 - i], WINDOW[i]) as i16;
        }
    }
    let scale = ilog2((n + (n >> 4)) as i32) as u32;
    let mut estimate = 1 + ((n as i32) << 7);
    for &x in &work[..n] {
        estimate = estimate.wrapping_add(mul16_16(x, x) >> scale);
    }
    estimate = estimate.wrapping_add(estimate >> 7);
    let shift = ((ilog2(estimate) as i32 - 30 + scale as i32 + 1) / 2).max(0) as u32;
    if shift > 0 {
        for x in &mut work[..n] {
            *x = pshr32(*x as i32, shift) as i16;
        }
    }
    for lag in 0..=order {
        out[lag] = work[..n - lag]
            .iter()
            .zip(&work[lag..n])
            .fold(0i32, |sum, (&a, &b)| sum.wrapping_add(mul16_16(a, b)));
    }
    if shift == 0 {
        out[0] = out[0].wrapping_add(1);
    }
    if out[0] < 268435456 {
        let shift = 28 - ilog2(out[0]) as u32;
        for v in &mut out[..=order] {
            *v = v.wrapping_shl(shift);
        }
    } else if out[0] >= 536870912 {
        let shift = if out[0] >= 1073741824 { 2 } else { 1 };
        for v in &mut out[..=order] {
            *v >>= shift;
        }
    }
}

fn lpc(ac: &[i32], output: &mut [i16]) {
    let order = output.len();
    let mut coefficients = [0i32; ORDER];
    let mut error = ac[0];
    if error != 0 {
        let threshold = mul32_32_q31(2147484, error);
        for i in 0..order {
            let mut residual = if FAST_INT64 {
                (coefficients[..i]
                    .iter()
                    .enumerate()
                    .fold(0i64, |sum, (j, &a)| sum.wrapping_add(a as i64 * ac[i - j] as i64))
                    >> 31) as i32
            } else {
                coefficients[..i]
                    .iter()
                    .enumerate()
                    .fold(0i32, |sum, (j, &a)| sum.wrapping_add(mul32_32_q31(a, ac[i - j])))
            };
            residual = residual.wrapping_add(ac[i + 1] >> 6);
            let reflection = frac_div32(residual.wrapping_shl(6), error).wrapping_neg();
            coefficients[i] = reflection >> 6;
            for j in 0..i.div_ceil(2) {
                let a = coefficients[j];
                let b = coefficients[i - 1 - j];
                coefficients[j] = a.wrapping_add(mul32_32_q31(reflection, b));
                coefficients[i - 1 - j] = b.wrapping_add(mul32_32_q31(reflection, a));
            }
            error = error.wrapping_sub(mul32_32_q31(mul32_32_q31(reflection, reflection), error));
            if error <= threshold {
                break;
            }
        }
    }
    for _ in 0..10 {
        let mut maximum = 0;
        let mut index = 0;
        for (i, &v) in coefficients[..order].iter().enumerate() {
            if v.wrapping_abs() > maximum {
                maximum = v.wrapping_abs();
                index = i;
            }
        }
        maximum = pshr32(maximum, 13);
        if maximum <= 32767 {
            for (dst, &v) in output.iter_mut().zip(&coefficients) {
                *dst = pshr32(v, 13) as i16;
            }
            return;
        }
        maximum = maximum.min(163838);
        let mut chirp = 65470 - ((maximum - 32767) << 14) / ((maximum * (index as i32 + 1)) >> 2);
        let chirp_minus_one = chirp - 65536;
        for value in &mut coefficients[..order - 1] {
            *value = mul32_32_q16(chirp, *value);
            chirp = chirp.wrapping_add(pshr32(chirp.wrapping_mul(chirp_minus_one), 16));
        }
        coefficients[order - 1] = mul32_32_q16(chirp, coefficients[order - 1]);
    }
    output.fill(0);
}

fn lowpass_pitch(input: &[i32], output: &mut [i16; HISTORY / 2], work: &mut [i16; MAX_PERIOD]) {
    let max = input
        .iter()
        .map(|&v| v.wrapping_abs())
        .max()
        .unwrap_or(1)
        .max(1);
    let shift = (ilog2(max) as i32 - 10).max(0) as u32;
    output[0] = ((input[1] >> (shift + 2)) + (input[0] >> (shift + 1))) as i16;
    for i in 1..HISTORY / 2 {
        output[i] = ((input[2 * i - 1] >> (shift + 2)) + (input[2 * i + 1] >> (shift + 2)) + (input[2 * i] >> (shift + 1))) as i16;
    }
    let mut ac = [0i32; 5];
    autocorrelation(output, 4, false, &mut ac, work);
    ac[0] += ac[0] >> 13;
    #[expect(
        clippy::needless_range_loop,
        reason = "A bounded index lets LLVM prove the lag weight cannot overflow"
    )]
    for i in 1..=4 {
        ac[i] -= mul16_32_q15((2 * i * i) as i16, ac[i]);
    }
    let mut coefficients = [0i16; 4];
    lpc(&ac, &mut coefficients);
    let mut bandwidth = 32767i16;
    for value in &mut coefficients {
        bandwidth = mul16_16_q15(29491, bandwidth) as i16;
        *value = mul16_16_q15(*value, bandwidth) as i16;
    }
    let mut filter = [0i16; 5];
    filter[0] = coefficients[0].wrapping_add(3277);
    for i in 1..4 {
        filter[i] = coefficients[i].wrapping_add(mul16_16_q15(26214, coefficients[i - 1]) as i16);
    }
    filter[4] = mul16_16_q15(26214, coefficients[3]) as i16;
    let mut memory = [0i16; 5];
    for value in output {
        let original = *value;
        let sum = filter
            .iter()
            .zip(memory)
            .fold((original as i32) << 12, |sum, (&a, b)| sum.wrapping_add(mul16_16(a, b)));
        memory.copy_within(..4, 1);
        memory[0] = original;
        *value = pshr32(sum, 12) as i16;
    }
}

fn best_pitch(correlation: &[i32], y: &[i16], len: usize, shift: u32, maxcorr: i32) -> [usize; 2] {
    let xshift = ilog2(maxcorr) as i32 - 14;
    let mut energy = y[..len]
        .iter()
        .fold(1i32, |sum, &v| sum.wrapping_add(mul16_16(v, v) >> shift));
    let mut numerator = [-1i16; 2];
    let mut denominator = [0i32; 2];
    let mut best = [0usize, 1];
    for (i, &corr) in correlation.iter().enumerate() {
        if corr > 0 {
            let normalized = vshr32(corr, xshift) as i16;
            let score = mul16_16_q15(normalized, normalized) as i16;
            if mul16_32_q15(score, denominator[1]) > mul16_32_q15(numerator[1], energy) {
                if mul16_32_q15(score, denominator[0]) > mul16_32_q15(numerator[0], energy) {
                    numerator[1] = numerator[0];
                    denominator[1] = denominator[0];
                    best[1] = best[0];
                    numerator[0] = score;
                    denominator[0] = energy;
                    best[0] = i;
                } else {
                    numerator[1] = score;
                    denominator[1] = energy;
                    best[1] = i;
                }
            }
        }
        energy = energy
            .wrapping_add(mul16_16(y[i + len], y[i + len]) >> shift)
            .wrapping_sub(mul16_16(y[i], y[i]) >> shift)
            .max(1);
    }
    best
}

fn pitch_search(signal: &[i32], scratch: &mut PlcScratch) -> usize {
    lowpass_pitch(signal, &mut scratch.lowpass, &mut scratch.windowed);
    let len = HISTORY - PITCH_MAX;
    let max_pitch = PITCH_MAX - PITCH_MIN;
    let x = &scratch.lowpass[PITCH_MAX / 2..];
    let y = &scratch.lowpass;
    for j in 0..scratch.coarse_x.len() {
        scratch.coarse_x[j] = x[2 * j];
    }
    for j in 0..scratch.coarse_y.len() {
        scratch.coarse_y[j] = y[2 * j];
    }
    let max = maxabs16(&scratch.coarse_x)
        .max(maxabs16(&scratch.coarse_y))
        .max(1);
    let mut shift = (ilog2(max) as i32 - 14 + ilog2(len as i32) as i32 / 2).max(0) as u32;
    if shift > 0 {
        for v in &mut scratch.coarse_x {
            *v >>= shift;
        }
        for v in &mut scratch.coarse_y {
            *v >>= shift;
        }
        shift *= 2;
    }
    let maxcorr = crate::dsp::pitch_xcorr(&scratch.coarse_x, &scratch.coarse_y, &mut scratch.correlation[..max_pitch / 4])
        .expect("fixed PLC dimensions");
    let best = best_pitch(&scratch.correlation[..max_pitch / 4], &scratch.coarse_y, len / 4, 0, maxcorr);
    let mut maxcorr = 1;
    for i in 0..max_pitch / 2 {
        scratch.correlation[i] = 0;
        if i.abs_diff(2 * best[0]) > 2 && i.abs_diff(2 * best[1]) > 2 {
            continue;
        }
        let sum = x[..len / 2]
            .iter()
            .zip(&y[i..])
            .fold(0i32, |sum, (&a, &b)| sum.wrapping_add(mul16_16(a, b) >> shift));
        scratch.correlation[i] = sum.max(-1);
        maxcorr = maxcorr.max(sum);
    }
    let best = best_pitch(&scratch.correlation[..max_pitch / 2], y, len / 2, shift + 1, maxcorr);
    let mut offset = 0;
    if best[0] > 0 && best[0] < max_pitch / 2 - 1 {
        let a = scratch.correlation[best[0] - 1];
        let b = scratch.correlation[best[0]];
        let c = scratch.correlation[best[0] + 1];
        if c.wrapping_sub(a) > mul16_32_q15(22938, b.wrapping_sub(a)) {
            offset = 1;
        } else if a.wrapping_sub(c) > mul16_32_q15(22938, b.wrapping_sub(c)) {
            offset = -1;
        }
    }
    (PITCH_MAX as i32 - 2 * best[0] as i32 + offset) as usize
}

fn excitation(signal: &[i16], coefficients: &[i16; ORDER], out: &mut [i16]) {
    for (i, value) in out.iter_mut().enumerate() {
        let mut sum = (signal[ORDER + i] as i32) << 12;
        for j in 0..ORDER {
            sum = sum.wrapping_add(mul16_16(coefficients[j], signal[ORDER + i - j - 1]));
        }
        *value = round_signal(sum);
    }
}

fn synthesize_iir(signal: &mut [i32], coefficients: &[i16; ORDER], mut history: [i16; ORDER]) {
    for sample in signal {
        let mut sum = *sample;
        for j in 0..ORDER {
            sum = sum.wrapping_sub(mul16_16(coefficients[j], history[j]));
        }
        history.copy_within(..ORDER - 1, 1);
        history[0] = round_signal(sum);
        *sample = sum;
    }
}

fn inverse_postfilter(signal: &[i32], start: usize, filter: Postfilter, out: &mut [i32; OVERLAP]) {
    if filter.gain == 0 {
        out.copy_from_slice(&signal[start..start + OVERLAP]);
        return;
    }
    let tapset: [[i16; 3]; 3] = [[10048, 7112, 4248], [15200, 8784, 0], [26208, 3280, 0]];
    let gains = tapset[filter.tapset].map(|g| mul16_16_p15(-filter.gain, g) as i16);
    let period = filter.period.max(15);
    for (i, value) in out.iter_mut().enumerate() {
        let p = start + i;
        *value = signal[p]
            .wrapping_add(mul16_32_q15(gains[0], signal[p - period]))
            .wrapping_add(mul16_32_q15(gains[1], signal[p - period + 1].wrapping_add(signal[p - period - 1])))
            .wrapping_add(mul16_32_q15(gains[2], signal[p - period + 2].wrapping_add(signal[p - period - 2])))
            .wrapping_sub(1)
            .clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
    }
}

pub(super) fn fold_previous(decoder: &mut MonoDecoder, n: usize, scratch: &mut PlcScratch) {
    let start = HISTORY - n;
    inverse_postfilter(&decoder.signal, start, decoder.current_filter, &mut scratch.filtered);
    for i in 0..OVERLAP / 2 {
        decoder.signal[start + i] = mul16_32_q15(WINDOW[i], scratch.filtered[OVERLAP - 1 - i])
            .wrapping_add(mul16_32_q15(WINDOW[OVERLAP - 1 - i], scratch.filtered[i]));
    }
    decoder.prefilter_and_fold = false;
}

impl MonoDecoder {
    pub(super) fn conceal_periodic(
        &mut self,
        lm: u8,
        accumulate: bool,
        pcm: &mut [i16],
        scratch: &mut CodecScratch,
    ) -> Result<usize, CodecError> {
        let n = 120 << lm;
        let scratch = &mut scratch.plc;
        let fresh = !self.last_was_periodic;
        let mut fade = 32767i16;
        if fresh {
            self.last_pitch = pitch_search(&self.signal[..HISTORY], scratch);
        } else if self.plc_duration * 120 >= self.last_pitch {
            fade = 26214;
        }
        let mut period = self.last_pitch;
        let excitation_len = MAX_PERIOD.max(2 * period);
        for (i, dst) in scratch.signal[..excitation_len + ORDER]
            .iter_mut()
            .enumerate()
        {
            *dst = round_signal(self.signal[HISTORY - excitation_len - ORDER + i]);
        }
        if fresh {
            let mut ac = [0i32; ORDER + 1];
            autocorrelation(
                &scratch.signal[ORDER + excitation_len - MAX_PERIOD..ORDER + excitation_len],
                ORDER,
                true,
                &mut ac,
                &mut scratch.windowed,
            );
            ac[0] += ac[0] >> 13;
            #[expect(
                clippy::needless_range_loop,
                reason = "A bounded index lets LLVM prove the lag weight cannot overflow"
            )]
            for i in 1..=ORDER {
                ac[i] -= mul16_32_q15((2 * i * i) as i16, ac[i]);
            }
            lpc(&ac, &mut self.lpc);
            while 4096 + self.lpc.iter().map(|&v| (v as i32).abs()).sum::<i32>() >= 65535 {
                let mut factor = 32767i16;
                for coefficient in &mut self.lpc {
                    factor = mul16_16_q15(32440, factor) as i16;
                    *coefficient = mul16_16_q15(*coefficient, factor) as i16;
                }
            }
        }
        excitation(
            &scratch.signal[..excitation_len + ORDER],
            &self.lpc,
            &mut scratch.excitation[..excitation_len],
        );
        if fresh {
            let shift = (2 * zlog2(maxabs16(&scratch.excitation[excitation_len - 2 * period..excitation_len])) as i32 - 19).max(0) as u32;
            let (mut first, mut second) = (1i32, 1i32);
            for i in 0..period {
                let a = scratch.excitation[excitation_len - period + i];
                let b = scratch.excitation[excitation_len - 2 * period + i];
                first = first.wrapping_add(mul16_16(a, a) >> shift);
                second = second.wrapping_add(mul16_16(b, b) >> shift);
            }
            self.plc_decay = sqrt(frac_div32(first.min(second) >> 1, second)) as i16;
        }
        let decay = self.plc_decay;
        let shift = (2 * zlog2(maxabs16(&scratch.excitation[..excitation_len])) as i32 - 19).max(0) as u32;
        let energy = |samples: &[i16]| {
            samples
                .iter()
                .fold(1i32, |sum, &v| sum.wrapping_add(mul16_16(v, v) >> shift))
        };
        let baseline = energy(&scratch.excitation[excitation_len - period..excitation_len]);
        let mut multiple = 2;
        let max_multiple = excitation_len / period;
        while multiple <= max_multiple {
            let e = energy(&scratch.excitation[excitation_len - multiple * period..excitation_len - (multiple - 1) * period]);
            if e < mul16_32_q15(8192, baseline) || baseline < mul16_32_q15(8192, e) {
                break;
            }
            multiple += 1;
        }
        period *= multiple - 1;
        let last_was_normal = !self.last_was_periodic && !self.last_was_noise;
        if last_was_normal {
            scratch
                .old_overlap
                .copy_from_slice(&self.signal[HISTORY..HISTORY + OVERLAP / 2]);
        }
        self.signal.copy_within(n..HISTORY, 0);
        let offset = excitation_len - period;
        let length = n + OVERLAP;
        let mut attenuation = mul16_16_q15(fade, decay) as i16;
        let shift1 = (2 * zlog2(mul16_16_q15(
            attenuation,
            maxabs16(&scratch.signal[ORDER + offset..ORDER + offset + period]) as i16,
        )) as i32
            - 18)
            .max(0) as u32;
        let mut expected_energy = 0i32;
        let mut phase = 0;
        let start = HISTORY - n;
        for i in 0..length {
            if phase >= period {
                phase -= period;
                attenuation = mul16_16_q15(attenuation, decay) as i16;
            }
            self.signal[start + i] = pshr32(mul16_16(attenuation, scratch.excitation[offset + phase]), 3);
            let value = mul16_16_q15(attenuation, scratch.signal[ORDER + offset + phase]) as i16;
            expected_energy = expected_energy.wrapping_add(mul16_16(value, value) >> shift1);
            phase += 1;
        }
        let history = core::array::from_fn(|i| round_signal(self.signal[start - 1 - i]));
        synthesize_iir(&mut self.signal[start..start + length], &self.lpc, history);
        for value in &mut self.signal[start..start + length] {
            *value = (*value).clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
        }
        let max = self.signal[start..start + length]
            .iter()
            .map(|v| v.wrapping_abs())
            .max()
            .unwrap_or(0);
        let shift2 = (2 * zlog2(round_signal(max) as i32) as i32 - 18).max(0) as u32;
        let shift2 = shift2.max(shift1);
        expected_energy >>= shift2 - shift1;
        let actual_energy = self.signal[start..start + length]
            .iter()
            .fold(0i32, |sum, &v| {
                let v = round_signal(v);
                sum.wrapping_add(mul16_16(v, v) >> shift2)
            });
        if expected_energy <= actual_energy >> 2 {
            self.signal[start..start + length].fill(0);
        } else if expected_energy < actual_energy {
            let ratio = sqrt(frac_div32((expected_energy >> 1) + 1, actual_energy + 1)) as i16;
            for (sample, &weight) in self.signal[start..start + OVERLAP].iter_mut().zip(&WINDOW) {
                let gain = 32767 - mul16_16_q15(weight, 32767 - ratio) as i16;
                *sample = mul16_32_q15(gain, *sample);
            }
            for value in &mut self.signal[start + OVERLAP..start + length] {
                *value = mul16_32_q15(ratio, *value);
            }
        }
        if last_was_normal {
            inverse_postfilter(&self.signal, start, self.previous_filter, &mut scratch.filtered);
            for i in 0..OVERLAP / 2 {
                let w1 = WINDOW[i];
                let w2 = WINDOW[OVERLAP - 1 - i];
                let x2 = scratch.old_overlap[i];
                let x1 = mul16_32_q15(w2, scratch.filtered[OVERLAP - 1 - i]).wrapping_sub(mul16_32_q15(w1, scratch.filtered[i]));
                self.signal[start + i] = mul16_32_q15(w2, x2)
                    .wrapping_sub(mul16_32_q15(w1, x1))
                    .clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
                self.signal[start + OVERLAP - 1 - i] = mul16_32_q15(w1, x2)
                    .wrapping_add(mul16_32_q15(w2, x1))
                    .clamp(-SIGNAL_LIMIT, SIGNAL_LIMIT);
            }
            comb_filter(&mut self.signal, start, OVERLAP, self.previous_filter, self.previous_filter);
        }
        self.prefilter_and_fold = true;
        self.loss_duration = (self.loss_duration + (1usize << lm)).min(10000);
        self.plc_duration = (self.plc_duration + (1usize << lm)).min(10000);
        self.last_was_noise = false;
        self.last_was_periodic = true;
        self.deemphasize(n, accumulate, pcm);
        Ok(n / self.downsample)
    }
}
