//! Single-state SILK noise shaping quantization.
use super::{SilkError, math::*, tables::QUANTIZATION_OFFSETS_Q10};

pub(super) trait Observer {
    const ACTIVE: bool;
    fn start(&mut self) -> bool;
    fn block(&mut self, pulses: &[i8; 16]) -> bool;
}
struct NoObserver;
impl Observer for NoObserver {
    const ACTIVE: bool = false;
    fn start(&mut self) -> bool {
        true
    }
    fn block(&mut self, _: &[i8; 16]) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
pub struct Parameters {
    pub fs_khz: usize,
    pub subframes: usize,
    pub signal_type: usize,
    pub quant_offset: usize,
    pub interpolation_q2: u8,
    pub seed: u8,
    pub prediction_q12: [[i16; 16]; 2],
    pub ltp_q14: [i16; 20],
    pub shaping_q13: [[i16; 24]; 4],
    pub harmonic_gain_q14: [i32; 4],
    pub tilt_q14: [i32; 4],
    pub low_frequency_q14: [i32; 4],
    pub gains_q16: [i32; 4],
    pub pitch_lags: [i32; 4],
    pub lambda_q10: i32,
    pub ltp_scale_q14: i32,
    pub shaping_order: usize,
}
impl Default for Parameters {
    fn default() -> Self {
        Self {
            fs_khz: 16,
            subframes: 4,
            signal_type: 1,
            quant_offset: 0,
            interpolation_q2: 4,
            seed: 0,
            prediction_q12: [[0; 16]; 2],
            ltp_q14: [0; 20],
            shaping_q13: [[0; 24]; 4],
            harmonic_gain_q14: [0; 4],
            tilt_q14: [0; 4],
            low_frequency_q14: [0; 4],
            gains_q16: [65536; 4],
            pitch_lags: [0; 4],
            lambda_q10: 1024,
            ltp_scale_q14: 15565,
            shaping_order: 16,
        }
    }
}

/// Initialized temporary storage, reused across frame quantizer trials.
/// It is independent of the persistent NSQ state and its trial snapshots.
pub(super) struct QuantizerWorkspace {
    ltp_q15: [i32; 640],
    ltp: [i16; 320],
}
impl QuantizerWorkspace {
    pub(super) const fn new() -> Self {
        Self {
            ltp_q15: [0; 640],
            ltp: [0; 320],
        }
    }
}

/// The ordinary, non-delayed-decision SILK quantizer, including LPC/LTP,
/// spectral feedback, harmonic shaping, gain changes and excitation dither.
#[derive(Clone)]
pub struct NoiseShapingQuantizer {
    fs_khz: usize,
    xq: [i16; 640],
    ltp_shaping_q14: [i32; 640],
    lpc_q14: [i32; 96],
    ar_q14: [i32; 24],
    lf_ar_q14: i32,
    difference_q14: i32,
    previous_lag: i32,
    previous_gain_q16: i32,
}
impl Default for NoiseShapingQuantizer {
    fn default() -> Self {
        Self::new()
    }
}
impl NoiseShapingQuantizer {
    pub const fn new() -> Self {
        Self {
            fs_khz: 0,
            xq: [0; 640],
            ltp_shaping_q14: [0; 640],
            lpc_q14: [0; 96],
            ar_q14: [0; 24],
            lf_ar_q14: 0,
            difference_q14: 0,
            previous_lag: 0,
            previous_gain_q16: 65536,
        }
    }
    /// Initial fixed encoder state from setup_fs, including its nonzero lag.
    pub(crate) fn for_encoder(fs_khz: usize, previous_lag: i32) -> Self {
        assert!(matches!(fs_khz, 8 | 12 | 16));
        assert!((0..=18 * fs_khz as i32).contains(&previous_lag));
        let mut state = Self::new();
        state.fs_khz = fs_khz;
        state.previous_lag = previous_lag;
        state
    }

    pub fn quantize(&mut self, p: &Parameters, input: &[i16], pulses: &mut [i8], reconstructed: &mut [i16]) -> Result<(), SilkError> {
        let unshaped = Self::is_unshaped(p);
        if unshaped {
            self.quantize_inner::<true>(p, input, pulses, reconstructed)
        } else {
            self.quantize_inner::<false>(p, input, pulses, reconstructed)
        }
    }

    pub(super) fn quantize_with_workspace(
        &mut self,
        p: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
        workspace: &mut QuantizerWorkspace,
    ) -> Result<(), SilkError> {
        if p.fs_khz == 16 && p.subframes == 4 && matches!(p.shaping_order, 12 | 14) {
            self.quantize_workspace_observed::<false, true, NoObserver>(p, input, pulses, None, &mut NoObserver, workspace, true)
        } else if Self::is_unshaped(p) {
            self.quantize_workspace_observed::<true, false, NoObserver>(p, input, pulses, None, &mut NoObserver, workspace, true)
        } else {
            self.quantize_workspace_observed::<false, false, NoObserver>(p, input, pulses, None, &mut NoObserver, workspace, true)
        }
        .map(|_| ())
    }

    // copy_within moves the last 20 ms of xq to the front. The final
    // 10 or 20 ms are the reconstructed frame, including after rollback.
    pub(super) fn reconstructed_frame(&self, len: usize) -> &[i16] {
        let end = self.fs_khz * 20;
        &self.xq[end - len..end]
    }

    fn is_unshaped(p: &Parameters) -> bool {
        p.shaping_q13
            .iter()
            .take(p.subframes)
            .all(|a| a.iter().take(p.shaping_order).all(|&v| v == 0))
            && p.tilt_q14.iter().take(p.subframes).all(|&v| v == 0)
            && p.low_frequency_q14
                .iter()
                .take(p.subframes)
                .all(|&v| v == 0)
            && p.harmonic_gain_q14
                .iter()
                .take(p.subframes)
                .all(|&v| v == 0)
    }

    pub(super) fn quantize_wb_observed<O: Observer>(
        &mut self,
        p: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
        reconstructed: &mut [i16],
        observer: &mut O,
    ) -> Result<bool, SilkError> {
        if p.fs_khz != 16 || p.subframes != 4 || input.len() != 320 {
            return self
                .quantize(p, input, pulses, reconstructed)
                .map(|()| true);
        }
        if Self::is_unshaped(p) {
            self.quantize_inner_observed::<true, O>(p, input, pulses, reconstructed, observer)
        } else {
            self.quantize_inner_observed::<false, O>(p, input, pulses, reconstructed, observer)
        }
    }

    fn quantize_inner<const UNSHAPED: bool>(
        &mut self,
        p: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
        reconstructed: &mut [i16],
    ) -> Result<(), SilkError> {
        self.quantize_inner_observed::<UNSHAPED, NoObserver>(p, input, pulses, reconstructed, &mut NoObserver)
            .map(|_| ())
    }

    fn quantize_inner_observed<const UNSHAPED: bool, O: Observer>(
        &mut self,
        p: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
        reconstructed: &mut [i16],
        observer: &mut O,
    ) -> Result<bool, SilkError> {
        // This legacy entry point already owns a zeroed local workspace.
        let mut workspace = QuantizerWorkspace::new();
        self.quantize_workspace_observed::<UNSHAPED, false, O>(p, input, pulses, Some(reconstructed), observer, &mut workspace, false)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The quantizer borrows independent pulse output, optional PCM, observer and workspace"
    )]
    fn quantize_workspace_observed<const UNSHAPED: bool, const WB: bool, O: Observer>(
        &mut self,
        p: &Parameters,
        input: &[i16],
        pulses: &mut [i8],
        reconstructed: Option<&mut [i16]>,
        observer: &mut O,
        workspace: &mut QuantizerWorkspace,
        reset_prefix: bool,
    ) -> Result<bool, SilkError> {
        if !matches!(p.fs_khz, 8 | 12 | 16) {
            return Err(SilkError::InvalidSampleRate);
        }
        if !matches!(p.subframes, 2 | 4) {
            return Err(SilkError::InvalidDuration);
        }
        if WB {
            assert!(p.fs_khz == 16 && p.subframes == 4 && matches!(p.shaping_order, 12 | 14));
        }
        let sublen = p.fs_khz * 5;
        let len = sublen * p.subframes;
        let memory = p.fs_khz * 20;
        let order = if p.fs_khz == 16 { 16 } else { 10 };
        if input.len() != len || pulses.len() < len || reconstructed.as_ref().is_some_and(|out| out.len() < len) {
            return Err(SilkError::OutputTooSmall);
        }
        if p.signal_type > 2
            || p.quant_offset > 1
            || p.interpolation_q2 > 4
            || p.seed > 3
            || p.shaping_order < 2
            || p.shaping_order > 24
            || !p.shaping_order.is_multiple_of(2)
            || p.lambda_q10 < 0
            || p.lambda_q10 > 32767
            || p.ltp_scale_q14 < 0
            || p.ltp_scale_q14 > 16384
            || p.gains_q16[..p.subframes].iter().any(|&v| v <= 0)
            || p.harmonic_gain_q14[..p.subframes]
                .iter()
                .any(|&v| !(0..=32767).contains(&v))
            // Nonvoiced frames persist only the final lag for the next frame's
            // harmonic feedback. Its three-tap window needs lag < memory;
            // nonpositive lags retain the existing skip behavior.
            || (p.signal_type != 2 && p.pitch_lags[p.subframes - 1] >= memory as i32)
            || (p.signal_type == 2
                && p.pitch_lags[..p.subframes]
                    .iter()
                    .any(|&v| v < (2 * p.fs_khz) as i32 || v > (18 * p.fs_khz) as i32))
        {
            return Err(SilkError::InvalidPacket);
        }
        if O::ACTIVE && !observer.start() {
            return Ok(false);
        }
        if self.fs_khz != p.fs_khz {
            *self = Self::new();
            self.fs_khz = p.fs_khz;
        }
        let offset = i32::from(QUANTIZATION_OFFSETS_Q10[(p.signal_type >> 1) * 2 + p.quant_offset]);
        let interpolated = p.interpolation_q2 != 4;
        let QuantizerWorkspace { ltp_q15, ltp } = workspace;
        // Arbitrary validated lag changes can read any prefix position. The
        // suffix is read only after this trial writes it. Nonvoiced NSQ never
        // reads either temporary LTP array. Rewhitening writes every i16 value
        // subsequently read, all below memory <= 320.
        if reset_prefix && p.signal_type == 2 {
            ltp_q15[..memory].fill(0);
        }
        let mut ltp_index = memory;
        let mut shape_index = memory;
        let mut seed = i32::from(p.seed);
        let mut lag = self.previous_lag;
        // A 20 ms frame replaces the entire previous shaping history.
        // Only the lagged three-tap filter and the previous LF sample can
        // still read that prefix. Bound all future lags, including jumps.
        let lookback = if WB {
            let longest = if p.signal_type == 2 {
                *p.pitch_lags.iter().max().unwrap()
            } else {
                lag.max(0)
            };
            longest as usize + 1
        } else {
            memory
        };
        // Prepend one difference per sample. The last window is the next
        // subframe's AR state; inactive entries must retain their values.
        let mut history = [0i32; 80 + 24];
        for k in 0..p.subframes {
            let a = &p.prediction_q12[(k >> 1) | usize::from(!interpolated)];
            let b = &p.ltp_q14[k * 5..k * 5 + 5];
            let harmonic = (p.harmonic_gain_q14[k] >> 2) | ((p.harmonic_gain_q14[k] >> 1) << 16);
            let mut rewhite = false;
            if p.signal_type == 2 {
                lag = p.pitch_lags[k];
                if (k & (3 - 2 * usize::from(interpolated))) == 0 {
                    let start = memory - lag as usize - order - 2;
                    lpc_analysis_filter(
                        &mut ltp[start..memory],
                        &self.xq[start + k * sublen..memory + k * sublen],
                        &a[..order],
                    );
                    rewhite = true;
                    ltp_index = memory;
                }
            }
            let mut inverse = inverse32_var_q(p.gains_q16[k], 47);
            let inverse_q26 = rshift_round(inverse, 5);
            if rewhite {
                if k == 0 {
                    inverse = smulwb(inverse, p.ltp_scale_q14).wrapping_shl(2);
                }
                for i in ltp_index - lag as usize - 2..ltp_index {
                    ltp_q15[i] = smulwb(inverse, i32::from(ltp[i]));
                }
            }
            if p.gains_q16[k] != self.previous_gain_q16 {
                let ratio = div32_var_q(self.previous_gain_q16, p.gains_q16[k], 16);
                // Keep all samples that survive copy_within at frame end.
                let first = (shape_index - lookback).min(len);
                for v in &mut self.ltp_shaping_q14[first..shape_index] {
                    *v = smulww(ratio, *v);
                }
                if p.signal_type == 2 && !rewhite {
                    for v in &mut ltp_q15[ltp_index - lag as usize - 2..ltp_index] {
                        *v = smulww(ratio, *v);
                    }
                }
                self.lf_ar_q14 = smulww(ratio, self.lf_ar_q14);
                self.difference_q14 = smulww(ratio, self.difference_q14);
                for v in &mut self.lpc_q14[..16] {
                    *v = smulww(ratio, *v);
                }
                for v in &mut self.ar_q14 {
                    *v = smulww(ratio, *v);
                }
                self.previous_gain_q16 = p.gains_q16[k];
            }
            // Zero shaping still contributes the AR rounding bias. Every subframe
            // is longer than the shaping order, so its final AR history consists
            // entirely of the last old-difference values from this subframe.
            let shaping_tail = if UNSHAPED { sublen - p.shaping_order } else { 0 };
            // Validate the write windows once per subframe. Rewhitening
            // can reset the LTP cursor independently of the shaping cursor.
            let shape_start = shape_index;
            let ltp_start = ltp_index;
            shape_index += sublen;
            ltp_index += sublen;
            let xq = &mut self.xq[shape_start..shape_index];
            assert!(sublen <= self.lpc_q14.len() - 16);
            assert!(shape_index <= self.ltp_shaping_q14.len());
            assert!(ltp_index <= ltp_q15.len());
            if !UNSHAPED {
                history[80..].copy_from_slice(&self.ar_q14);
            }
            // On ARMv5TE each pair shares a coefficient load between
            // SMLAWB and SMLAWT. Packing stays outside the sample loop.
            let packed = WB && cfg!(all(target_arch = "arm", target_feature = "v5te"));
            let lpc_taps = if packed { pack::<8>(a) } else { [0; 8] };
            let ar_taps = if packed { pack::<7>(&p.shaping_q13[k]) } else { [0; 7] };
            // Hoist the coefficient shift out of the 80-sample loop.
            // high32(x * (c << 16)) is exactly (x * c) >> 16 for signed i16 c.
            let mut ar_high = [0i32; 14];
            if WB && !packed {
                for (dst, &c) in ar_high.iter_mut().zip(&p.shaping_q13[k]) {
                    *dst = i32::from(c) << 16;
                }
            }
            // Delay and tap count are constant across a subframe. The
            // read windows can overlap the output, so borrow only for
            // the current sample. The longest subframe has 80 samples.
            let ltp_read = if p.signal_type == 2 { ltp_start - lag as usize - 2 } else { 0 };
            let shape_read = if lag > 0 && !UNSHAPED { shape_start - lag as usize - 1 } else { 0 };
            assert!(ltp_read <= ltp_q15.len() - 84);
            assert!(shape_read <= self.ltp_shaping_q14.len() - 82);
            for i in 0..sublen {
                seed = random(seed);
                // C's fixed ten taps plus the optional six taps. One checked
                // history window replaces a dynamic bounds check per tap.
                let lpc_history: &[i32; 16] = self.lpc_q14[i..i + 16].try_into().unwrap();
                let lpc_prediction = if packed {
                    let mut sum = 8;
                    for j in 0..8 {
                        sum = paired_mac(sum, lpc_history[15 - 2 * j], lpc_history[14 - 2 * j], lpc_taps[j]);
                    }
                    sum
                } else {
                    short_prediction(lpc_history, a, order)
                };
                let mut ltp_prediction = 0_i32;
                if p.signal_type == 2 {
                    let delayed = &ltp_q15[ltp_read..][..84];
                    ltp_prediction = 2;
                    for j in 0..5 {
                        ltp_prediction = smlawb(ltp_prediction, delayed[i + 4 - j], i32::from(b[j]));
                    }
                }
                let (ar, lf) = if UNSHAPED {
                    if i >= shaping_tail {
                        self.ar_q14[sublen - 1 - i] = self.difference_q14;
                    }
                    (p.shaping_order as i32, 0)
                } else {
                    let pos = 79 - i;
                    let window: &mut [i32; 24] = (&mut history[pos..pos + 24]).try_into().unwrap();
                    window[0] = self.difference_q14;
                    let mut ar = if packed {
                        let mut sum = (p.shaping_order >> 1) as i32;
                        for j in 0..6 {
                            sum = paired_mac(sum, window[2 * j], window[2 * j + 1], ar_taps[j]);
                        }
                        if p.shaping_order == 14 {
                            sum = paired_mac(sum, window[12], window[13], ar_taps[6]);
                        }
                        sum.wrapping_shl(1)
                    } else if WB {
                        let mut sum = (p.shaping_order >> 1) as i32;
                        for j in 0..12 {
                            sum = sum.wrapping_add(smmul(window[j], ar_high[j]));
                        }
                        if p.shaping_order == 14 {
                            sum = sum.wrapping_add(smmul(window[12], ar_high[12]));
                            sum = sum.wrapping_add(smmul(window[13], ar_high[13]));
                        }
                        sum.wrapping_shl(1)
                    } else {
                        feedback_loop(window, &p.shaping_q13[k], p.shaping_order)
                    };
                    ar = smlawb(ar, self.lf_ar_q14, p.tilt_q14[k]);
                    let low = smulwb(self.ltp_shaping_q14[shape_start - 1..shape_index][i], p.low_frequency_q14[k]);
                    let lf = smlawb(low, self.lf_ar_q14, p.low_frequency_q14[k] >> 16);
                    (ar, lf)
                };
                let mut combined = lpc_prediction
                    .wrapping_shl(2)
                    .wrapping_sub(ar)
                    .wrapping_sub(lf);
                if lag > 0 {
                    let shape = if UNSHAPED {
                        0
                    } else {
                        let delayed = &self.ltp_shaping_q14[shape_read..][..82];
                        let outer = smulwb(delayed[i + 2].saturating_add(delayed[i]), harmonic);
                        smlawb(outer, delayed[i + 1], harmonic >> 16).wrapping_shl(1)
                    };
                    combined = rshift_round(
                        ltp_prediction
                            .wrapping_sub(shape)
                            .wrapping_add(combined.wrapping_shl(1)),
                        3,
                    );
                } else {
                    combined = rshift_round(combined, 2);
                }
                let scaled = smulwb(inverse_q26, i32::from(input[k * sublen + i]));
                let mut residual = scaled.wrapping_sub(combined);
                if seed < 0 {
                    residual = residual.wrapping_neg();
                }
                residual = residual.clamp(-(31 << 10), 30 << 10);
                let q = quantize_level(residual, offset, p.lambda_q10);
                let pulse = rshift_round(q, 10) as i8;
                pulses[k * sublen + i] = pulse;
                let mut excitation = q.wrapping_shl(4);
                if seed < 0 {
                    excitation = excitation.wrapping_neg();
                }
                let lpc_excitation = excitation.wrapping_add(ltp_prediction.wrapping_shl(1));
                let value = lpc_excitation.wrapping_add(lpc_prediction.wrapping_shl(4));
                xq[i] = sat16(rshift_round(smulww(value, p.gains_q16[k] >> 6), 8));
                self.lpc_q14[16 + i] = value;
                self.difference_q14 = value.wrapping_sub(scaled.wrapping_shl(4));
                self.lf_ar_q14 = self.difference_q14.wrapping_sub(ar.wrapping_shl(2));
                self.ltp_shaping_q14[shape_start..shape_index][i] = self.lf_ar_q14.wrapping_sub(lf.wrapping_shl(2));
                ltp_q15[ltp_start..ltp_index][i] = lpc_excitation.wrapping_shl(1);
                seed = seed.wrapping_add(i32::from(pulse));
                if O::ACTIVE && (i & 15) == 15 {
                    let end = k * sublen + i + 1;
                    if !observer.block(pulses[end - 16..end].try_into().unwrap()) {
                        if !UNSHAPED {
                            let pos = 79 - i;
                            self.ar_q14[..p.shaping_order].copy_from_slice(&history[pos..pos + p.shaping_order]);
                        }
                        return Ok(false);
                    }
                }
            }
            if !UNSHAPED {
                self.ar_q14[..p.shaping_order].copy_from_slice(&history[80 - sublen..80 - sublen + p.shaping_order]);
            }
            self.lpc_q14.copy_within(sublen..sublen + 16, 0);
        }
        self.previous_lag = p.pitch_lags[p.subframes - 1];
        if let Some(out) = reconstructed {
            out[..len].copy_from_slice(&self.xq[memory..memory + len]);
        }
        self.xq.copy_within(len..len + memory, 0);
        self.ltp_shaping_q14.copy_within(len..len + memory, 0);
        Ok(true)
    }
}

#[inline]
fn pack<const N: usize>(coefficients: &[i16]) -> [i32; N] {
    core::array::from_fn(|i| i32::from(coefficients[2 * i] as u16) | (i32::from(coefficients[2 * i + 1]) << 16))
}

#[inline(always)]
fn paired_mac(acc: i32, a: i32, b: i32, pair: i32) -> i32 {
    let first = smlawb(acc, a, pair);
    #[cfg(all(target_arch = "arm", target_feature = "v5te"))]
    {
        let result;
        // SAFETY: same EDSP feature contract as smlawb. The top half is
        // signed. The output is distinct from all inputs, Q may be set.
        unsafe {
            core::arch::asm!("smlawt {result}, {b}, {pair}, {first}",
                result = out(reg) result, b = in(reg) b, pair = in(reg) pair,
                first = in(reg) first, options(pure, nomem, nostack));
        }
        result
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
    smlawb(first, b, pair >> 16)
}

#[test]
fn packed_taps_match_separate_signed_products() {
    let taps = [i16::MIN, i16::MAX, -1234, -1, 0, 1, 938, -2167];
    let packed = pack::<4>(&taps);
    let mut sum = i32::MAX;
    for (i, &pair) in packed.iter().enumerate() {
        for a in [i32::MIN, -32769, 0, 93821, i32::MAX] {
            let b = !a;
            let expected = smlawb(smlawb(sum, a, i32::from(taps[2 * i])), b, i32::from(taps[2 * i + 1]));
            sum = paired_mac(sum, a, b, pair);
            assert_eq!(sum, expected);
        }
    }
}

// NSQ.h: keep the reference's accumulator order and 10+6 unrolling.
#[inline(always)]
fn short_prediction(history: &[i32; 16], a: &[i16; 16], order: usize) -> i32 {
    let mut out = (order >> 1) as i32;
    out = smlawb(out, history[15], i32::from(a[0]));
    out = smlawb(out, history[14], i32::from(a[1]));
    out = smlawb(out, history[13], i32::from(a[2]));
    out = smlawb(out, history[12], i32::from(a[3]));
    out = smlawb(out, history[11], i32::from(a[4]));
    out = smlawb(out, history[10], i32::from(a[5]));
    out = smlawb(out, history[9], i32::from(a[6]));
    out = smlawb(out, history[8], i32::from(a[7]));
    out = smlawb(out, history[7], i32::from(a[8]));
    out = smlawb(out, history[6], i32::from(a[9]));
    if order == 16 {
        out = smlawb(out, history[5], i32::from(a[10]));
        out = smlawb(out, history[4], i32::from(a[11]));
        out = smlawb(out, history[3], i32::from(a[12]));
        out = smlawb(out, history[2], i32::from(a[13]));
        out = smlawb(out, history[1], i32::from(a[14]));
        out = smlawb(out, history[0], i32::from(a[15]));
    }
    out
}

// Levels 0 and 1 use 12 and 14 taps. Keep the same accumulation
// order for both, and support every validated order for prepared frames.
#[inline(always)]
fn feedback_loop(window: &[i32; 24], coefficients: &[i16; 24], order: usize) -> i32 {
    let mut out = (order >> 1) as i32;
    if matches!(order, 12 | 14) {
        for j in 0..12 {
            out = smlawb(out, window[j], i32::from(coefficients[j]));
        }
        if order == 14 {
            out = smlawb(out, window[12], i32::from(coefficients[12]));
            out = smlawb(out, window[13], i32::from(coefficients[13]));
        }
    } else {
        for j in 0..order {
            out = smlawb(out, window[j], i32::from(coefficients[j]));
        }
    }
    out.wrapping_shl(1)
}

// This is an inline block in the C per-sample loop, not a call boundary.
#[inline(always)]
fn quantize_level(residual: i32, offset: i32, lambda: i32) -> i32 {
    let relative = residual - offset;
    let mut integer = relative >> 10;
    if lambda > 2048 {
        let bias = lambda / 2 - 512;
        integer = if relative > bias {
            (relative - bias) >> 10
        } else if relative < -bias {
            (relative + bias) >> 10
        } else if relative < 0 {
            -1
        } else {
            0
        };
    }
    // Compare the difference of the two rate-distortion costs. With
    // d = high - low, high wins iff d * (2*r - low - high) exceeds
    // lambda * (abs(high) - abs(low)). Ties stay at the lower level.
    // On either side of zero the common positive d cancels.
    // residual in [-31744, 30720], offset in [32, 240]. Bias only
    // moves the index toward zero, so -32..=29 fits as signed Q10.
    // Doubling a difference fits in 18 signed bits, and the two
    // products in the -1 case are bounded by 944 * 65536.
    let base = i32::from((integer << 10) as i16);
    if integer > 0 {
        let low = base - 80 + offset;
        if (residual - low).wrapping_shl(1) > 1024 + lambda {
            low + 1024
        } else {
            low
        }
    } else if integer == 0 {
        if 2 * relative > 944 + lambda { offset + 944 } else { offset }
    } else if integer == -1 {
        if 944i32.wrapping_mul(2 * relative + 944) > lambda.wrapping_mul(2 * offset - 944) {
            offset
        } else {
            offset - 944
        }
    } else {
        let low = base + 80 + offset;
        if (residual - low).wrapping_shl(1) > 1024 - lambda {
            low + 1024
        } else {
            low
        }
    }
}

#[test]
fn level_matches_reference_costs() {
    // Independent two-candidate search using the original SILK costs.
    fn reference(residual: i32, offset: i32, lambda: i32) -> i32 {
        let x = residual - offset;
        let bias = if lambda > 2048 { lambda / 2 - 512 } else { 0 };
        let bin = if x < 0 { (x + bias).min(-1) } else { (x - bias).max(0) } >> 10;
        let level = |i: i32| offset + (i << 10) - 80 * i.signum();
        let cost = |q: i32| lambda * q.abs() + (residual - q).pow(2);
        let low = level(bin);
        let high = level(bin + 1);
        if cost(high) < cost(low) { high } else { low }
    }
    for offset in QUANTIZATION_OFFSETS_Q10 {
        for lambda in [0, 1, 512, 1024, 2047, 2048, 2049, 2050, 4096, 32766, 32767] {
            for residual in -(31 << 10)..=(30 << 10) {
                let offset = i32::from(offset);
                assert_eq!(quantize_level(residual, offset, lambda), reference(residual, offset, lambda));
            }
        }
    }
}

#[cfg(test)]
mod zero_shaping_regression {
    use super::*;
    use crate::silk::nlsf;
    fn rng(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s
    }
    #[test]
    fn mixed_shaping_preserves_entire_state() {
        let mut seed = 42;
        let mut a = NoiseShapingQuantizer::new();
        let mut b = NoiseShapingQuantizer::new();
        for fs in [8, 12, 16, 8] {
            for subframes in [2, 4] {
                for frame in 0..512 {
                    let order = if fs == 16 { 16 } else { 10 };
                    let mut p = Parameters {
                        fs_khz: fs,
                        subframes,
                        ..Default::default()
                    };
                    p.signal_type = frame % 3;
                    p.quant_offset = frame % 2;
                    p.seed = (frame % 4) as u8;
                    p.interpolation_q2 = if frame % 2 == 0 { 4 } else { 2 };
                    p.shaping_order = 2 + 2 * (frame % 12);
                    p.lambda_q10 = [500, 1024, 1800, 3000][frame % 4];
                    for k in 0..2 {
                        let mut f = [0i16; 16];
                        for (i, v) in f[..order].iter_mut().enumerate() {
                            *v = ((i + 1) * 32768 / (order + 1)) as i16 + (rng(&mut seed) % 300) as i16;
                        }
                        nlsf::to_lpc(&f[..order], &mut p.prediction_q12[k][..order]);
                    }
                    for k in 0..subframes {
                        p.gains_q16[k] = (2_000_000 + rng(&mut seed) % 10_000_000) as i32;
                        p.pitch_lags[k] = if p.signal_type == 2 { (fs * 5 + k) as i32 } else { 0 };
                        p.ltp_q14[k * 5 + 2] = if p.signal_type == 2 { 8192 } else { 0 };
                        match frame % 8 {
                            0..=2 => {}
                            3 => {
                                if k % 2 == 0 {
                                    p.shaping_q13[k][0] = 2000;
                                    p.shaping_q13[k][1] = -1100;
                                    p.tilt_q14[k] = -1100;
                                    p.low_frequency_q14[k] = (400 << 16) | 350;
                                    p.harmonic_gain_q14[k] = 900;
                                }
                            }
                            4 => p.shaping_q13[k][0] = 2000,
                            5 => p.tilt_q14[k] = -1100,
                            6 => p.low_frequency_q14[k] = (400 << 16) | 350,
                            _ => p.harmonic_gain_q14[k] = 900,
                        };
                        if p.shaping_order < 24 {
                            p.shaping_q13[k][p.shaping_order] = 1234;
                        }
                    }
                    let len = fs * 5 * subframes;
                    let mut pcm = [0i16; 320];
                    for (i, v) in pcm[..len].iter_mut().enumerate() {
                        *v = match frame % 7 {
                            0 => 0,
                            1 => i16::MIN,
                            2 => i16::MAX,
                            3 => {
                                if i % 2 == 0 {
                                    i16::MIN
                                } else {
                                    i16::MAX
                                }
                            }
                            _ => (rng(&mut seed) >> 16) as i16,
                        };
                    }
                    let mut pa = [0i8; 320];
                    let mut pb = [0i8; 320];
                    let mut xa = [0i16; 320];
                    let mut xb = [0i16; 320];
                    a.quantize(&p, &pcm[..len], &mut pa, &mut xa).unwrap();
                    b.quantize_inner::<false>(&p, &pcm[..len], &mut pb, &mut xb)
                        .unwrap();
                    assert_eq!(pa, pb, "pulses fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(xa, xb, "pcm fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(a.fs_khz, b.fs_khz, "state fs_khz fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(a.xq, b.xq, "state xq fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(
                        a.ltp_shaping_q14, b.ltp_shaping_q14,
                        "state ltp_shaping_q14 fs{fs} sub{subframes} frame{frame}"
                    );
                    assert_eq!(a.lpc_q14, b.lpc_q14, "state lpc_q14 fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(a.ar_q14, b.ar_q14, "state ar_q14 fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(a.lf_ar_q14, b.lf_ar_q14, "state lf_ar_q14 fs{fs} sub{subframes} frame{frame}");
                    assert_eq!(
                        a.difference_q14, b.difference_q14,
                        "state difference_q14 fs{fs} sub{subframes} frame{frame}"
                    );
                    assert_eq!(
                        a.previous_lag, b.previous_lag,
                        "state previous_lag fs{fs} sub{subframes} frame{frame}"
                    );
                    assert_eq!(
                        a.previous_gain_q16, b.previous_gain_q16,
                        "state previous_gain_q16 fs{fs} sub{subframes} frame{frame}"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod observed_exit_regression {
    use super::*;
    struct Stop {
        start: bool,
        blocks: usize,
        limit: usize,
    }
    impl Observer for Stop {
        const ACTIVE: bool = true;
        fn start(&mut self) -> bool {
            self.start
        }
        fn block(&mut self, _: &[i8; 16]) -> bool {
            self.blocks += 1;
            self.blocks < self.limit
        }
    }
    #[test]
    fn observed_prefix_stops_before_finalization_for_every_shaping_order() {
        for order in (2..=24).step_by(2) {
            let mut p = Parameters {
                shaping_order: order,
                ..Parameters::default()
            };
            for k in 0..4 {
                p.shaping_q13[k].fill(100);
                p.tilt_q14[k] = -300;
                p.pitch_lags[k] = 100;
            }
            let mut input = [0; 320];
            for (i, sample) in input.iter_mut().enumerate() {
                *sample = ((i as i32 * 127) % 16000 - 8000) as i16;
            }
            let initial = NoiseShapingQuantizer::for_encoder(16, 100);
            let mut complete = initial.clone();
            let mut full_pulses = [0; 320];
            complete
                .quantize(&p, &input, &mut full_pulses, &mut [0; 320])
                .unwrap();
            for limit in [1, 5, 20] {
                let mut early = initial.clone();
                let mut observer = Stop {
                    start: true,
                    blocks: 0,
                    limit,
                };
                let mut pulses = [127; 320];
                let mut reconstructed = [-30000; 320];
                assert!(
                    !early
                        .quantize_wb_observed(&p, &input, &mut pulses, &mut reconstructed, &mut observer)
                        .unwrap()
                );
                assert_eq!(observer.blocks, limit);
                let end = limit * 16;
                assert_eq!(&pulses[..end], &full_pulses[..end]);
                assert!(pulses[end..].iter().all(|&p| p == 127));
                assert_eq!(reconstructed, [-30000; 320]);
            }
            let mut early = initial.clone();
            let mut observer = Stop {
                start: false,
                blocks: 0,
                limit: 1,
            };
            let mut pulses = [127; 320];
            assert!(
                !early
                    .quantize_wb_observed(&p, &input, &mut pulses, &mut [-30000; 320], &mut observer)
                    .unwrap()
            );
            assert_eq!(pulses, [127; 320]);
            assert_eq!(early.fs_khz, initial.fs_khz);
            assert_eq!(early.xq, initial.xq);
            assert_eq!(early.ltp_shaping_q14, initial.ltp_shaping_q14);
            assert_eq!(early.lpc_q14, initial.lpc_q14);
            assert_eq!(early.ar_q14, initial.ar_q14);
            assert_eq!(early.lf_ar_q14, initial.lf_ar_q14);
            assert_eq!(early.difference_q14, initial.difference_q14);
            assert_eq!(early.previous_lag, initial.previous_lag);
            assert_eq!(early.previous_gain_q16, initial.previous_gain_q16);
        }
    }
}

#[cfg(test)]
mod nonvoiced_lag_validation_regression {
    use super::*;
    fn same_state(a: &NoiseShapingQuantizer, b: &NoiseShapingQuantizer) {
        assert_eq!(a.fs_khz, b.fs_khz);
        assert_eq!(a.xq, b.xq);
        assert_eq!(a.ltp_shaping_q14, b.ltp_shaping_q14);
        assert_eq!(a.lpc_q14, b.lpc_q14);
        assert_eq!(a.ar_q14, b.ar_q14);
        assert_eq!(a.lf_ar_q14, b.lf_ar_q14);
        assert_eq!(a.difference_q14, b.difference_q14);
        assert_eq!(a.previous_lag, b.previous_lag);
        assert_eq!(a.previous_gain_q16, b.previous_gain_q16);
    }
    #[test]
    fn invalid_nonvoiced_last_lag_does_not_poison_shaped_retry() {
        for fs in [8, 12, 16] {
            for subframes in [2, 4] {
                for signal in [0, 1] {
                    for lag in [(20 * fs) as i32, (20 * fs + 1) as i32] {
                        let mut q = NoiseShapingQuantizer::new();
                        let mut fresh = q.clone();
                        let mut p = Parameters {
                            fs_khz: fs,
                            subframes,
                            signal_type: signal,
                            ..Parameters::default()
                        };
                        p.pitch_lags[subframes - 1] = lag;
                        let len = 5 * fs * subframes;
                        let input = [917i16; 320];
                        let mut pulses = [97i8; 320];
                        let mut reconstructed = [919i16; 320];
                        assert_eq!(
                            q.quantize(&p, &input[..len], &mut pulses, &mut reconstructed),
                            Err(SilkError::InvalidPacket)
                        );
                        assert_eq!(pulses, [97; 320]);
                        assert_eq!(reconstructed, [919; 320]);
                        same_state(&q, &fresh);
                        p.pitch_lags[subframes - 1] = 0;
                        for k in 0..subframes {
                            p.shaping_q13[k][0] = 800;
                            p.tilt_q14[k] = -300;
                        }
                        let mut expected_pulses = pulses;
                        let mut expected_pcm = reconstructed;
                        q.quantize(&p, &input[..len], &mut pulses, &mut reconstructed)
                            .unwrap();
                        fresh
                            .quantize(&p, &input[..len], &mut expected_pulses, &mut expected_pcm)
                            .unwrap();
                        assert_eq!(pulses, expected_pulses);
                        assert_eq!(reconstructed, expected_pcm);
                        same_state(&q, &fresh);
                    }
                }
            }
        }
    }
    #[test]
    fn nonpositive_and_largest_safe_nonvoiced_lags_remain_accepted() {
        for fs in [8, 12, 16] {
            for lag in [i32::MIN, -1, 0, (20 * fs - 1) as i32] {
                let mut q = NoiseShapingQuantizer::new();
                let mut p = Parameters {
                    fs_khz: fs,
                    ..Parameters::default()
                };
                p.pitch_lags[3] = lag;
                p.shaping_q13.iter_mut().for_each(|a| a[0] = 800);
                for _ in 0..2 {
                    q.quantize(&p, &[719i16; 320][..20 * fs], &mut [0; 320], &mut [0; 320])
                        .unwrap();
                }
            }
        }
    }
}

#[cfg(test)]
mod workspace_regression {
    use super::*;
    fn same(a: &NoiseShapingQuantizer, b: &NoiseShapingQuantizer) {
        assert_eq!(a.fs_khz, b.fs_khz);
        assert_eq!(a.xq, b.xq);
        assert_eq!(a.ltp_shaping_q14, b.ltp_shaping_q14);
        assert_eq!(a.lpc_q14, b.lpc_q14);
        assert_eq!(a.ar_q14, b.ar_q14);
        assert_eq!(
            (a.lf_ar_q14, a.difference_q14, a.previous_lag, a.previous_gain_q16),
            (b.lf_ar_q14, b.difference_q14, b.previous_lag, b.previous_gain_q16)
        );
    }
    #[test]
    fn wideband_trials_match_full_history_across_lag_and_gain_changes() {
        let mut workspace = QuantizerWorkspace::new();
        let mut wide = NoiseShapingQuantizer::new();
        let mut generic = wide.clone();
        let input = core::array::from_fn::<_, 320, _>(|i| (i * 1973) as i16);
        for shaping_order in [12, 14] {
            for signal_type in [2, 1, 0] {
                for last in [32, 288, 0, 319, i32::MIN] {
                    if signal_type == 2 && !(32..=288).contains(&last) {
                        continue;
                    }
                    let mut p = Parameters {
                        fs_khz: 16,
                        subframes: 4,
                        shaping_order,
                        signal_type,
                        pitch_lags: [32, 288, 32, last],
                        gains_q16: [65536, 400000, 90000, 1200000],
                        harmonic_gain_q14: [7301; 4],
                        low_frequency_q14: [(400 << 16) | 200; 4],
                        ..Parameters::default()
                    };
                    for taps in &mut p.shaping_q13 {
                        for (i, c) in taps.iter_mut().enumerate() {
                            *c = i as i16 * 73 - 400;
                        }
                    }
                    let (mut a, mut b) = ([0; 320], [0; 320]);
                    wide.quantize_with_workspace(&p, &input, &mut a, &mut workspace)
                        .unwrap();
                    generic.quantize(&p, &input, &mut b, &mut [0; 320]).unwrap();
                    assert_eq!(a, b);
                    same(&wide, &generic);
                }
            }
        }
    }

    #[test]
    fn poisoned_reused_workspace_matches_zeroed_local_fallback() {
        let mut reused = NoiseShapingQuantizer::new();
        let mut local = reused.clone();
        let mut workspace = QuantizerWorkspace::new();
        let mut seed = 41u32;
        for fs in [8, 12, 16, 8] {
            for subframes in [2, 4] {
                for frame in 0..96 {
                    let mut p = Parameters {
                        fs_khz: fs,
                        subframes,
                        signal_type: frame % 3,
                        shaping_order: 2 + 2 * (frame % 12),
                        seed: (frame % 4) as u8,
                        interpolation_q2: if frame % 2 == 0 { 4 } else { 2 },
                        ..Parameters::default()
                    };
                    for k in 0..subframes {
                        p.pitch_lags[k] = if p.signal_type == 2 {
                            (if (frame + k) % 2 == 0 { 2 * fs } else { 18 * fs }) as i32
                        } else {
                            [i32::MIN, -1, 0, (20 * fs - 1) as i32][frame % 4]
                        };
                        p.gains_q16[k] = [1 << 16, 1 << 20, 1 << 25][(frame + k) % 3];
                        p.ltp_q14[k * 5 + 2] = 4096;
                        if frame % 2 != 0 {
                            p.shaping_q13[k][0] = 800;
                            p.tilt_q14[k] = -300;
                            p.low_frequency_q14[k] = (400 << 16) | 200;
                            p.harmonic_gain_q14[k] = 1000;
                        }
                    }
                    let len = 5 * fs * subframes;
                    let mut input = [0i16; 320];
                    for x in &mut input[..len] {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        *x = (seed >> 16) as i16;
                    }
                    workspace
                        .ltp_q15
                        .fill(if frame % 2 == 0 { i32::MIN } else { i32::MAX });
                    workspace
                        .ltp
                        .fill(if frame % 2 == 0 { i16::MIN } else { i16::MAX });
                    let (mut a, mut b) = ([91i8; 320], [91i8; 320]);
                    let (mut x, mut y) = ([913i16; 320], [913i16; 320]);
                    reused
                        .quantize_with_workspace(&p, &input[..len], &mut a, &mut workspace)
                        .unwrap();
                    x[..len].copy_from_slice(reused.reconstructed_frame(len));
                    local.quantize(&p, &input[..len], &mut b, &mut y).unwrap();
                    assert_eq!(a, b, "pulses fs{fs} sf{subframes} frame{frame}");
                    assert_eq!(x, y, "PCM fs{fs} sf{subframes} frame{frame}");
                    same(&reused, &local);
                }
            }
        }
    }
    #[test]
    fn observer_exit_matches_local_workspace_and_preserves_start_noop() {
        struct Stop {
            start: bool,
        }
        impl Observer for Stop {
            const ACTIVE: bool = true;
            fn start(&mut self) -> bool {
                self.start
            }
            fn block(&mut self, _: &[i8; 16]) -> bool {
                false
            }
        }
        for start in [false, true] {
            let mut a = NoiseShapingQuantizer::new();
            let mut b = a.clone();
            let mut w = QuantizerWorkspace::new();
            w.ltp_q15.fill(123);
            w.ltp.fill(45);
            let p = Parameters {
                signal_type: 2,
                pitch_lags: [288; 4],
                ..Parameters::default()
            };
            let (mut pa, mut pb) = ([9i8; 320], [9i8; 320]);
            let (mut xa, mut xb) = ([17i16; 320], [17i16; 320]);
            let x = a.quantize_workspace_observed::<true, false, Stop>(
                &p,
                &[931; 320],
                &mut pa,
                Some(&mut xa),
                &mut Stop { start },
                &mut w,
                true,
            );
            let y = b.quantize_inner_observed::<true, Stop>(&p, &[931; 320], &mut pb, &mut xb, &mut Stop { start });
            assert_eq!(x, y);
            assert_eq!(x, Ok(false));
            assert_eq!(pa, pb);
            assert_eq!(xa, xb);
            same(&a, &b);
            if !start {
                assert_eq!(w.ltp_q15, [123; 640]);
                assert_eq!(w.ltp, [45; 320]);
            }
        }
    }

    #[test]
    fn invalid_arguments_leave_caller_workspace_untouched() {
        let mut q = NoiseShapingQuantizer::new();
        let before = q.clone();
        let mut w = QuantizerWorkspace::new();
        w.ltp_q15.fill(123);
        w.ltp.fill(45);
        let mut p = Parameters::default();
        p.pitch_lags[p.subframes - 1] = 320;
        let mut pulses = [9i8; 320];
        assert_eq!(
            q.quantize_with_workspace(&p, &[0; 320], &mut pulses, &mut w),
            Err(SilkError::InvalidPacket)
        );
        assert_eq!(w.ltp_q15, [123; 640]);
        assert_eq!(w.ltp, [45; 320]);
        assert_eq!(pulses, [9; 320]);
        same(&q, &before);
    }
}
