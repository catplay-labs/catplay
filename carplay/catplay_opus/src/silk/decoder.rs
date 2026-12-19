// Native fixed-point mono SILK decoder.
use super::{
    math::*,
    models,
    nlsf::{self, Codebook},
    resampler::{Resampler, ResamplerScratch},
    tables::*,
};
use crate::range::{PulseRange, RangeDecoder, RangeError, StaticIcdf8};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SilkError {
    InvalidSampleRate,
    InvalidDuration,
    OutputTooSmall,
    InvalidPacket,
    Entropy(RangeError),
}
impl From<RangeError> for SilkError {
    fn from(value: RangeError) -> Self {
        Self::Entropy(value)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Indices {
    pub gains: [i8; 4],
    pub nlsf: [i8; 17],
    pub ltp: [i8; 4],
    pub lag: i16,
    pub contour: usize,
    pub signal: usize,
    pub quant_offset: usize,
    pub interpolation: i32,
    pub per: usize,
    pub ltp_scale: usize,
    pub seed: i32,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct Control {
    pub pitch: [i32; 4],
    pub gains_q16: [i32; 4],
    pub pred_q12: [[i16; 16]; 2],
    pub ltp_q14: [i16; 20],
    pub ltp_scale_q14: i32,
}

/// Stateful mono SILK decoder with caller-supplied output and no heap allocation.
///
/// `decode_payload` handles 10/20/40/60 ms normal SILK payloads at 8, 12 or
/// 16 kHz internally and returns PCM at the configured API rate (24 kHz by
/// default). It skips in-band redundant frames.
/// Loss concealment, comfort noise and in-band FEC recovery preserve the
/// ordinary fixed-point reference path; neural enhancement is outside this API.
#[derive(Clone)]
pub struct Decoder {
    pub(crate) fs_khz: usize,
    pub(crate) subframes: usize,
    pub(crate) prev_gain_q16: i32,
    pub(crate) excitation_q14: [i32; 320],
    pub(crate) lpc_state_q14: [i32; 16],
    pub(crate) output_history: [i16; 480],
    pub(crate) lag_previous: i32,
    pub(crate) gain_index: i8,
    pub(crate) previous_nlsf: [i16; 16],
    pub(crate) first_frame: bool,
    pub(crate) entropy_signal: usize,
    pub(crate) entropy_lag: i16,
    pub(crate) indices: Indices,
    pub(crate) loss_count: usize,
    pub(crate) previous_signal: usize,
    pub(crate) plc: super::concealment::Plc,
    pub(crate) cng: super::concealment::Cng,
    resampler: Option<Resampler>,
    resampler_scratch: ResamplerScratch,
    output_rate: u32,
    previous_sample: i16,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}
impl Decoder {
    pub const fn new() -> Self {
        Self {
            fs_khz: 0,
            subframes: 4,
            prev_gain_q16: 65536,
            excitation_q14: [0; 320],
            lpc_state_q14: [0; 16],
            output_history: [0; 480],
            lag_previous: 100,
            gain_index: 10,
            previous_nlsf: [0; 16],
            first_frame: true,
            entropy_signal: 0,
            entropy_lag: 0,
            indices: Indices {
                gains: [0; 4],
                nlsf: [0; 17],
                ltp: [0; 4],
                lag: 0,
                contour: 0,
                signal: 0,
                quant_offset: 0,
                interpolation: 0,
                per: 0,
                ltp_scale: 0,
                seed: 0,
            },
            loss_count: 0,
            previous_signal: 0,
            plc: super::concealment::Plc::new(),
            cng: super::concealment::Cng::new(),
            resampler: None,
            resampler_scratch: ResamplerScratch::new(),
            output_rate: 24000,
            previous_sample: 0,
        }
    }

    /// Create a decoder with one of SILK's supported external sample rates.
    pub const fn with_sample_rate(rate: u32) -> Result<Self, SilkError> {
        if !matches!(rate, 8000 | 12000 | 16000 | 24000 | 48000) {
            return Err(SilkError::InvalidSampleRate);
        }
        let mut decoder = Self::new();
        decoder.output_rate = rate;
        Ok(decoder)
    }
    pub const fn output_sample_rate(&self) -> u32 {
        self.output_rate
    }
    /// Reset codec state while retaining the configured output sample rate.
    pub fn reset(&mut self) {
        let rate = self.output_rate;
        *self = Self::new();
        self.output_rate = rate;
    }
    pub(crate) fn codebook(&self) -> Codebook {
        if self.fs_khz == 16 { nlsf::WB } else { nlsf::NB_MB }
    }
    pub(crate) fn frame_length(&self) -> usize {
        self.subframes * self.fs_khz * 5
    }

    pub(crate) fn configure(&mut self, sample_rate: u32, subframes: usize) -> Result<(), SilkError> {
        let fs = match sample_rate {
            8000 => 8,
            12000 => 12,
            16000 => 16,
            _ => return Err(SilkError::InvalidSampleRate),
        };
        if subframes != 2 && subframes != 4 {
            return Err(SilkError::InvalidDuration);
        }
        if self.fs_khz != fs {
            self.fs_khz = fs;
            self.resampler = Resampler::new(sample_rate, self.output_rate);
            self.first_frame = true;
            self.lag_previous = 100;
            self.gain_index = 10;
            self.previous_signal = 0;
            self.output_history.fill(0);
            self.lpc_state_q14.fill(0);
        }
        self.subframes = subframes;
        Ok(())
    }

    pub fn decode_payload(
        &mut self,
        range: &mut RangeDecoder<'_>,
        internal_rate: u32,
        duration_ms: u32,
        pcm: &mut [i16],
    ) -> Result<usize, SilkError> {
        self.decode_packet(range, internal_rate, duration_ms, pcm, false)
    }

    /// Recover the previous packet from the current payload's in-band FEC.
    /// A frame without redundant data is replaced by the reference PLC output.
    pub fn decode_fec_payload(
        &mut self,
        range: &mut RangeDecoder<'_>,
        internal_rate: u32,
        duration_ms: u32,
        pcm: &mut [i16],
    ) -> Result<usize, SilkError> {
        self.decode_packet(range, internal_rate, duration_ms, pcm, true)
    }

    /// Conceal a missing packet at the most recently negotiated SILK rate.
    pub fn conceal(&mut self, internal_rate: u32, duration_ms: u32, pcm: &mut [i16]) -> Result<usize, SilkError> {
        let (frames, subframes) = packet_shape(duration_ms)?;
        let total = duration_ms as usize * (self.output_rate as usize / 1000);
        if pcm.len() < total {
            return Err(SilkError::OutputTooSmall);
        }
        self.configure(internal_rate, subframes)?;
        let len = self.frame_length();
        let output_per_frame = len * (self.output_rate as usize / 1000) / self.fs_khz;
        let mut native = [0_i16; 321];
        for frame in 0..frames {
            let mut control = Control::default();
            self.conceal_core(&mut control, &mut native[1..len + 1]);
            self.finish_frame(&control, &mut native[1..len + 1], false);
            self.resample_frame(&mut native, len, &mut pcm[frame * output_per_frame..(frame + 1) * output_per_frame])?;
            // dec_API removes downward gain clamping after an actual lost packet.
            self.gain_index = 10;
        }
        Ok(total)
    }

    fn decode_packet(
        &mut self,
        range: &mut RangeDecoder<'_>,
        internal_rate: u32,
        duration_ms: u32,
        pcm: &mut [i16],
        fec: bool,
    ) -> Result<usize, SilkError> {
        // Opus reserves payloads of zero or one byte for PLC/DTX.
        if range.snapshot().storage <= 1 {
            return self.conceal(internal_rate, duration_ms, pcm);
        }
        let (frames, subframes) = packet_shape(duration_ms)?;
        let output_count = duration_ms as usize * (self.output_rate as usize / 1000);
        if pcm.len() < output_count {
            return Err(SilkError::OutputTooSmall);
        }
        self.configure(internal_rate, subframes)?;
        let mut vad = [false; 3];
        for flag in &mut vad[..frames] {
            *flag = range.bit_logp(1)?;
        }
        let lbrr = range.bit_logp(1)?;
        let mut redundancy = [false; 3];
        if lbrr {
            let flags = if frames == 1 {
                1
            } else {
                symbol(
                    range,
                    if frames == 2 {
                        &models::LBRR_FLAGS_2_ICDF
                    } else {
                        &models::LBRR_FLAGS_3_ICDF
                    },
                )? + 1
            };
            #[expect(
                clippy::needless_range_loop,
                reason = "A bounded flag loop reduces ARMv7 spills after inlining into decode_frame"
            )]
            for i in 0..frames {
                redundancy[i] = flags & (1 << i) != 0;
            }
        }
        let mut pulses = [0_i16; 320];
        if !fec {
            for i in 0..frames {
                if redundancy[i] {
                    self.decode_indices(range, true, i > 0 && redundancy[i - 1])?;
                    decode_pulses(
                        range,
                        &mut pulses,
                        self.indices.signal,
                        self.indices.quant_offset,
                        self.frame_length(),
                    )?;
                }
            }
        }
        let len = self.frame_length();
        let out_per_frame = len * (self.output_rate as usize / 1000) / self.fs_khz;
        let mut native = [0_i16; 321];
        for frame in 0..frames {
            let decoded = !fec || redundancy[frame];
            let control = if decoded {
                let conditional = frame > 0 && (!fec || redundancy[frame - 1]);
                self.decode_indices(range, fec || vad[frame], conditional)?;
                decode_pulses(range, &mut pulses, self.indices.signal, self.indices.quant_offset, len)?;
                let mut c = self.decode_parameters(conditional);
                self.decode_core(&mut c, &pulses[..len], &mut native[1..len + 1]);
                c
            } else {
                let mut c = Control::default();
                self.conceal_core(&mut c, &mut native[1..len + 1]);
                c
            };
            self.finish_frame(&control, &mut native[1..len + 1], decoded);
            self.resample_frame(&mut native, len, &mut pcm[frame * out_per_frame..(frame + 1) * out_per_frame])?;
        }
        if range.has_error() {
            return Err(SilkError::InvalidPacket);
        }
        Ok(output_count)
    }

    fn finish_frame(&mut self, c: &Control, native: &mut [i16], decoded: bool) {
        let len = native.len();
        let memory = 20 * self.fs_khz;
        self.output_history.copy_within(len..memory, 0);
        self.output_history[memory - len..memory].copy_from_slice(native);
        if decoded {
            self.update_plc(c);
            self.loss_count = 0;
            self.previous_signal = self.indices.signal;
            self.first_frame = false;
        }
        self.comfort_noise(c, native);
        self.glue_frames(native);
        self.lag_previous = c.pitch[self.subframes - 1];
    }

    fn resample_frame(&mut self, native: &mut [i16; 321], len: usize, pcm: &mut [i16]) -> Result<(), SilkError> {
        native[0] = self.previous_sample;
        self.previous_sample = native[len];
        self.resampler
            .as_mut()
            .expect("configured resampler")
            .process_with_scratch(&native[..len], pcm, &mut self.resampler_scratch)
            .ok_or(SilkError::InvalidPacket)?;
        Ok(())
    }

    pub(crate) fn decode_indices(&mut self, range: &mut RangeDecoder<'_>, vad: bool, conditional: bool) -> Result<(), SilkError> {
        let mut x = Indices::default();
        let kind = if vad {
            symbol(range, &models::TYPE_OFFSET_VAD_ICDF)? + 2
        } else {
            symbol(range, &models::TYPE_OFFSET_NO_VAD_ICDF)?
        };
        x.signal = kind >> 1;
        x.quant_offset = kind & 1;
        x.gains[0] = if conditional {
            symbol(range, &models::DELTA_GAIN_ICDF)? as i8
        } else {
            (8 * symbol_at(range, &models::GAIN_ICDF, x.signal * 8)? + symbol(range, &models::UNIFORM8_ICDF)?) as i8
        };
        for k in 1..self.subframes {
            x.gains[k] = symbol(range, &models::DELTA_GAIN_ICDF)? as i8;
        }
        let cb = self.codebook();
        x.nlsf[0] = symbol_at(range, cb.cb1_icdf, (x.signal >> 1) * 32)? as i8;
        let mut entropy = [0; 16];
        let mut pred = [0; 16];
        nlsf::unpack(cb, x.nlsf[0] as usize, &mut entropy, &mut pred);
        for (dst, &offset) in x.nlsf[1..=cb.order].iter_mut().zip(&entropy) {
            let mut index = symbol_at(range, cb.residual_icdf, offset)? as i32;
            if index == 0 {
                index -= symbol(range, &models::NLSF_EXT_ICDF)? as i32;
            } else if index == 8 {
                index += symbol(range, &models::NLSF_EXT_ICDF)? as i32;
            }
            *dst = (index - 4) as i8;
        }
        x.interpolation = if self.subframes == 4 {
            symbol(range, &models::NLSF_INTERPOLATION_FACTOR_ICDF)? as i32
        } else {
            4
        };
        if x.signal == 2 {
            let mut absolute = true;
            if conditional && self.entropy_signal == 2 {
                let delta = symbol(range, &models::PITCH_DELTA_ICDF)? as i16;
                if delta > 0 {
                    x.lag = self.entropy_lag + delta - 9;
                    absolute = false;
                }
            }
            if absolute {
                let low: &StaticIcdf8 = match self.fs_khz {
                    8 => &models::UNIFORM4_ICDF,
                    12 => &models::UNIFORM6_ICDF,
                    _ => &models::UNIFORM8_ICDF,
                };
                x.lag = (symbol(range, &models::PITCH_LAG_ICDF)? * (self.fs_khz / 2) + symbol(range, low)?) as i16;
            }
            self.entropy_lag = x.lag;
            let contour: &StaticIcdf8 = match (self.fs_khz, self.subframes) {
                (8, 4) => &models::PITCH_CONTOUR_NB_ICDF,
                (8, 2) => &models::PITCH_CONTOUR_10_MS_NB_ICDF,
                (_, 4) => &models::PITCH_CONTOUR_ICDF,
                _ => &models::PITCH_CONTOUR_10_MS_ICDF,
            };
            x.contour = symbol(range, contour)?;
            x.per = symbol(range, &models::LTP_PER_INDEX_ICDF)?;
            let ltp: &StaticIcdf8 = match x.per {
                0 => &models::LTP_GAIN_ICDF_0,
                1 => &models::LTP_GAIN_ICDF_1,
                _ => &models::LTP_GAIN_ICDF_2,
            };
            for k in 0..self.subframes {
                x.ltp[k] = symbol(range, ltp)? as i8;
            }
            if !conditional {
                x.ltp_scale = symbol(range, &models::LTPSCALE_ICDF)?;
            }
        }
        self.entropy_signal = x.signal;
        x.seed = symbol(range, &models::UNIFORM4_ICDF)? as i32;
        self.indices = x;
        Ok(())
    }

    pub(crate) fn decode_parameters(&mut self, conditional: bool) -> Control {
        let mut c = Control::default();
        for k in 0..self.subframes {
            let mut previous = i32::from(self.gain_index);
            if k == 0 && !conditional {
                previous = i32::from(self.indices.gains[k]).max(previous - 16);
            } else {
                let index = i32::from(self.indices.gains[k]) - 4;
                let threshold = 72 - 64 + previous;
                previous += if index > threshold { 2 * index - threshold } else { index };
            }
            self.gain_index = previous.clamp(0, 63) as i8;
            c.gains_q16[k] = log2lin((smulwb(1907825, i32::from(self.gain_index)) + 2090).min(3967));
        }
        let cb = self.codebook();
        let order = cb.order;
        let mut current_nlsf = [0; 16];
        nlsf::decode(&self.indices.nlsf, cb, &mut current_nlsf);
        nlsf::to_lpc(&current_nlsf[..order], &mut c.pred_q12[1][..order]);
        if self.first_frame {
            self.indices.interpolation = 4;
        }
        if self.indices.interpolation < 4 {
            let mut interpolated = [0; 16];
            for i in 0..order {
                interpolated[i] = (i32::from(self.previous_nlsf[i])
                    + ((self.indices.interpolation * (i32::from(current_nlsf[i]) - i32::from(self.previous_nlsf[i]))) >> 2))
                    as i16;
            }
            nlsf::to_lpc(&interpolated[..order], &mut c.pred_q12[0][..order]);
        } else {
            c.pred_q12[0] = c.pred_q12[1];
        }
        self.previous_nlsf = current_nlsf;
        if self.loss_count > 0 {
            bwexpander(&mut c.pred_q12[0][..order], 63570);
            bwexpander(&mut c.pred_q12[1][..order], 63570);
        }
        if self.indices.signal == 2 {
            let (lags, count): (&[i8], usize) = match (self.fs_khz, self.subframes) {
                (8, 4) => (&CB_LAGS_STAGE2, 11),
                (8, 2) => (&CB_LAGS_STAGE2_10_MS, 3),
                (_, 4) => (&CB_LAGS_STAGE3, 34),
                _ => (&CB_LAGS_STAGE3_10_MS, 12),
            };
            let minimum = 2 * self.fs_khz as i32;
            let maximum = 18 * self.fs_khz as i32;
            let lag = minimum + i32::from(self.indices.lag);
            let vectors: &[i8] = match self.indices.per {
                0 => &LTP_GAIN_VQ_0,
                1 => &LTP_GAIN_VQ_1,
                _ => &LTP_GAIN_VQ_2,
            };
            for k in 0..self.subframes {
                c.pitch[k] = (lag + i32::from(lags[k * count + self.indices.contour])).clamp(minimum, maximum);
                for j in 0..5 {
                    c.ltp_q14[k * 5 + j] = i16::from(vectors[self.indices.ltp[k] as usize * 5 + j]) << 7;
                }
            }
            c.ltp_scale_q14 = i32::from(LTPSCALES_TABLE_Q14[self.indices.ltp_scale]);
        } else {
            self.indices.per = 0;
        }
        c
    }

    #[inline(never)]
    pub(crate) fn decode_core(&mut self, c: &mut Control, pulses: &[i16], out: &mut [i16]) {
        let order = self.codebook().order;
        let sublen = 5 * self.fs_khz;
        let memory = 20 * self.fs_khz;
        let len = self.frame_length();
        let mut ltp_q15 = [0_i32; 640];
        let mut lpc = [0_i32; 96];
        lpc[..16].copy_from_slice(&self.lpc_state_q14);
        let offset = i32::from(QUANTIZATION_OFFSETS_Q10[(self.indices.signal >> 1) * 2 + self.indices.quant_offset]);
        let mut seed = self.indices.seed;
        for (dst, &pulse) in self.excitation_q14[..len].iter_mut().zip(&pulses[..len]) {
            seed = random(seed);
            let mut value = i32::from(pulse) << 14;
            if value > 0 {
                value -= 80 << 4;
            } else if value < 0 {
                value += 80 << 4;
            }
            value += offset << 4;
            if seed < 0 {
                value = value.wrapping_neg();
            }
            *dst = value;
            seed = seed.wrapping_add(i32::from(pulse));
        }
        let mut ltp_index = memory;
        for k in 0..self.subframes {
            let a = &c.pred_q12[k >> 1];
            let mut b = [0_i16; 5];
            b.copy_from_slice(&c.ltp_q14[k * 5..k * 5 + 5]);
            let gain_q10 = c.gains_q16[k] >> 6;
            let gain_adj = if c.gains_q16[k] != self.prev_gain_q16 {
                let ratio = div32_var_q(self.prev_gain_q16, c.gains_q16[k], 16);
                for value in &mut lpc[..16] {
                    *value = smulww(ratio, *value);
                }
                ratio
            } else {
                65536
            };
            self.prev_gain_q16 = c.gains_q16[k];
            let mut signal = self.indices.signal;
            let mut lag = c.pitch[k];
            if self.loss_count > 0 && self.previous_signal == 2 && signal != 2 && k < 2 {
                b = [0, 0, 4096, 0, 0];
                c.ltp_q14[k * 5..k * 5 + 5].copy_from_slice(&b);
                signal = 2;
                lag = self.lag_previous;
                c.pitch[k] = lag;
            }
            if signal == 2 {
                let distance = lag as usize + 2;
                let dst = &mut ltp_q15[ltp_index - distance..ltp_index];
                if k == 0 || (k == 2 && self.indices.interpolation < 4) {
                    let mut inv_gain = inverse32_var_q(c.gains_q16[k], 47);
                    if k == 2 {
                        self.output_history[memory..memory + 2 * sublen].copy_from_slice(&out[..2 * sublen]);
                    } else {
                        inv_gain = smulwb(inv_gain, c.ltp_scale_q14).wrapping_shl(2);
                    }
                    let end = memory + k * sublen;
                    let history = &self.output_history[end - distance - order..end];
                    if order == 16 {
                        rewhiten::<16>(dst, history, a, inv_gain);
                    } else {
                        rewhiten::<10>(dst, history, a, inv_gain);
                    }
                } else if gain_adj != 65536 {
                    for sample in dst {
                        *sample = smulww(gain_adj, *sample);
                    }
                }
            }
            // Match decode_core.c: finish long-term prediction before
            // LPC synthesis. The unused tail of the LPC buffer stores
            // residuals until the corresponding sample is synthesized.
            let at = k * sublen;
            let excitation = &self.excitation_q14[at..at + sublen];
            let dst = &mut out[at..at + sublen];
            let residual = &mut lpc[16..16 + sublen];
            if signal == 2 {
                let start = ltp_index - lag as usize - 2;
                let end = ltp_index + sublen;
                let history = &mut ltp_q15[start..end];
                let distance = lag as usize + 2;
                predict_ltp(history, distance, residual, excitation, &b);
                ltp_index = end;
            } else {
                residual.copy_from_slice(excitation);
            }
            if order == 16 {
                synthesize::<16>(&mut lpc, dst, a, gain_q10);
            } else {
                synthesize::<10>(&mut lpc, dst, a, gain_q10);
            }
            lpc.copy_within(sublen..sublen + 16, 0);
        }
        self.lpc_state_q14.copy_from_slice(&lpc[..16]);
    }
}

// A five-tap prediction reads up to lag - 2 samples behind the
// output. Process at most that many samples before sliding the window
// so reads never overlap writes, even for the shortest pitch periods.
fn predict_ltp(mut history: &mut [i32], distance: usize, residual: &mut [i32], excitation: &[i32], b: &[i16; 5]) {
    let block = distance - 4;
    for (dst, src) in residual.chunks_mut(block).zip(excitation.chunks(block)) {
        let (past, future) = history.split_at_mut(distance);
        for (((r, &exc), h), y) in dst.iter_mut().zip(src).zip(past.windows(5)).zip(future) {
            let mut prediction = 2_i32;
            for j in 0..5 {
                prediction = smlawb(prediction, h[4 - j], i32::from(b[j]));
            }
            *r = exc.wrapping_add(prediction.wrapping_shl(1));
            *y = r.wrapping_shl(1);
        }
        history = &mut history[dst.len()..];
    }
}

// LPC analysis followed by inverse-gain scaling. Only the residual
// after the order-sample prefix is used by long-term prediction.
fn rewhiten<const ORDER: usize>(dst: &mut [i32], input: &[i16], a: &[i16; 16], inv_gain: i32) {
    debug_assert_eq!(input.len(), dst.len() + ORDER);
    for (sample, window) in dst.iter_mut().zip(input.windows(ORDER + 1)) {
        let mut prediction = 0i32;
        for j in 0..ORDER {
            prediction = prediction.wrapping_add(i32::from(window[ORDER - 1 - j]) * i32::from(a[j]));
        }
        let residual = (i32::from(window[ORDER]) << 12).wrapping_sub(prediction);
        *sample = smulwb(inv_gain, i32::from(sat16(rshift_round(residual, 12))));
    }
}

fn synthesize<const ORDER: usize>(lpc: &mut [i32; 96], out: &mut [i16], a: &[i16; 16], gain_q10: i32) {
    assert!(out.len() <= 80);
    for (i, sample) in out.iter_mut().enumerate() {
        let history: &[i32; 16] = lpc[i..i + 16].try_into().unwrap();
        let prediction = short_prediction(history, a, ORDER);
        let value = lpc[16 + i].saturating_add(lshift_sat(prediction, 4));
        lpc[16 + i] = value;
        *sample = sat16(rshift_round(smulww(value, gain_q10), 8));
    }
}

// Preserve the reference accumulation order, bias and wrapping Q16 products.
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

pub(crate) fn symbol(range: &mut RangeDecoder<'_>, table: &StaticIcdf8) -> Result<usize, SilkError> {
    Ok(usize::from(range.icdf_static(table, 0)?))
}

fn symbol_at(range: &mut RangeDecoder<'_>, table: &StaticIcdf8, offset: usize) -> Result<usize, SilkError> {
    Ok(usize::from(range.icdf_static(table, offset)?))
}

#[inline]
fn split(range: &mut PulseRange<'_, '_>, sum: usize, table: &StaticIcdf8) -> [usize; 2] {
    if sum == 0 {
        return [0, 0];
    }
    let left = range.symbol(table, SHELL_CODE_TABLE_OFFSETS[sum] as usize);
    [left, sum - left]
}

// Follow silk_shell_decoder's fixed 16-leaf tree in bitstream order.
// Zero parents consume no symbols, including at the last split.
fn shell(range: &mut PulseRange<'_, '_>, out: &mut [i16; 16], sum: usize) {
    if sum == 0 {
        out.fill(0);
        return;
    }
    let halves = split(range, sum, &models::SHELL_CODE_TABLE3);
    #[expect(
        clippy::chunks_exact_to_as_chunks,
        reason = "Keep the outer half as a slice to reduce register spills in the inner shell decoder"
    )]
    for (half, chunk) in halves.into_iter().zip(out.chunks_exact_mut(8)) {
        let quarters = split(range, half, &models::SHELL_CODE_TABLE2);
        for (quarter, dst) in quarters.into_iter().zip(chunk.as_chunks_mut::<4>().0) {
            let [a, b] = split(range, quarter, &models::SHELL_CODE_TABLE1);
            let [a0, a1] = split(range, a, &models::SHELL_CODE_TABLE0);
            let [b0, b1] = split(range, b, &models::SHELL_CODE_TABLE0);
            dst.copy_from_slice(&[a0 as i16, a1 as i16, b0 as i16, b1 as i16]);
        }
    }
}

pub(crate) fn decode_pulses(
    range: &mut RangeDecoder<'_>,
    pulses: &mut [i16; 320],
    signal: usize,
    offset: usize,
    len: usize,
) -> Result<(), SilkError> {
    debug_assert!(len <= pulses.len());
    let mut range = range.pulse_range()?;
    let rate = range.symbol(&models::RATE_LEVELS_ICDF, (signal >> 1) * 9);
    let blocks = len.div_ceil(16);
    let mut sums = [0_usize; 20];
    let mut shifts = [0_usize; 20];
    for i in 0..blocks {
        sums[i] = range.symbol(&models::PULSES_PER_BLOCK_ICDF, rate * 18);
        while sums[i] == 17 {
            shifts[i] += 1;
            if shifts[i] > 10 {
                return Err(SilkError::InvalidPacket);
            }
            sums[i] = range.symbol(&models::PULSES_PER_BLOCK_ICDF, 9 * 18 + usize::from(shifts[i] == 10));
        }
    }
    for i in 0..blocks {
        shell(&mut range, (&mut pulses[i * 16..i * 16 + 16]).try_into().unwrap(), sums[i]);
    }
    for i in 0..blocks {
        if shifts[i] > 0 {
            for value in &mut pulses[i * 16..i * 16 + 16] {
                let mut abs = i32::from(*value);
                for _ in 0..shifts[i] {
                    abs = (abs << 1) + i32::from(range.binary(LSB_ICDF[0]));
                }
                *value = abs as i16;
            }
            sums[i] |= shifts[i] << 5;
        }
    }
    for i in 0..blocks {
        if sums[i] > 0 {
            let p = SIGN_ICDF[7 * (offset + 2 * signal) + (sums[i] & 31).min(6)];
            for value in &mut pulses[i * 16..i * 16 + 16] {
                if *value > 0 && !range.binary(p) {
                    *value = -*value;
                }
            }
        }
    }
    Ok(())
}

fn packet_shape(duration_ms: u32) -> Result<(usize, usize), SilkError> {
    match duration_ms {
        10 => Ok((1, 2)),
        20 => Ok((1, 4)),
        40 => Ok((2, 4)),
        60 => Ok((3, 4)),
        _ => Err(SilkError::InvalidDuration),
    }
}

#[test]
fn shell_matches_recursive_tree_and_range_state() {
    fn reference(range: &mut RangeDecoder<'_>, out: &mut [i16], sum: usize) {
        if sum == 0 || out.len() == 1 {
            out.fill(sum as i16);
            return;
        }
        let table = match out.len() {
            16 => &models::SHELL_CODE_TABLE3,
            8 => &models::SHELL_CODE_TABLE2,
            4 => &models::SHELL_CODE_TABLE1,
            2 => &models::SHELL_CODE_TABLE0,
            _ => unreachable!(),
        };
        let left = range
            .icdf(&table.model(SHELL_CODE_TABLE_OFFSETS[sum] as usize))
            .unwrap();
        let (a, b) = out.split_at_mut(out.len() / 2);
        reference(range, a, left);
        reference(range, b, sum - left);
    }

    let mut seed = 42u32;
    for len in [0, 1, 3, 16] {
        for _ in 0..64 {
            let bytes: [u8; 16] = core::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            });
            for sum in 0..=16 {
                let mut a = RangeDecoder::new(&bytes[..len]).unwrap();
                let mut b = RangeDecoder::new(&bytes[..len]).unwrap();
                let mut expected = [-1; 16];
                let mut actual = [-2; 16];
                reference(&mut a, &mut expected, sum);
                shell(&mut b.pulse_range().unwrap(), &mut actual, sum);
                assert_eq!(expected, actual);
                assert_eq!(a.snapshot(), b.snapshot());
            }
        }
    }
}

#[test]
fn binary_pulses_match_checked_icdf() {
    let bytes: [u8; 64] = core::array::from_fn(|i| (i * 73 + 39) as u8);
    for len in [0, 1, 4, 64] {
        for p in 1..=255 {
            let table = [p, 0];
            let model = crate::range::Icdf8::new(&table, 8).unwrap();
            let mut a = RangeDecoder::new(&bytes[..len]).unwrap();
            let mut b = RangeDecoder::new(&bytes[..len]).unwrap();
            for _ in 0..128 {
                assert_eq!(a.icdf(&model).unwrap(), usize::from(b.pulse_range().unwrap().binary(p)));
                assert_eq!(a.snapshot(), b.snapshot());
            }
        }
    }
}

#[test]
fn rewhitening_matches_separate_lpc_filter_and_scaling() {
    let mut seed = 97;
    let mut next = || {
        seed = random(seed);
        (seed >> 16) as i16
    };
    for _ in 0..100 {
        let a = core::array::from_fn(|_| next());
        let input: [i16; 320] = core::array::from_fn(|_| next());
        let gain = i32::from(next()) << 16;
        for order in [10, 16] {
            let mut residual = [0; 320];
            lpc_analysis_filter(&mut residual, &input, &a[..order]);
            let mut history = [0; 320];
            let dst = &mut history[..320 - order];
            if order == 16 {
                rewhiten::<16>(dst, &input, &a, gain);
            } else {
                rewhiten::<10>(dst, &input, &a, gain);
            }
            for (&actual, &x) in dst.iter().zip(&residual[order..]) {
                assert_eq!(actual, smulwb(gain, i32::from(x)));
            }
        }
    }
}

#[test]
fn pitch_feedback_matches_scalar_loop_across_blocks() {
    let mut seed = 41;
    let mut next = || {
        seed = random(seed);
        seed
    };
    for lag in 16..=288 {
        let distance = lag + 2;
        let mut history: [i32; 370] = core::array::from_fn(|_| next());
        let mut expected = history;
        let b = core::array::from_fn(|_| next() as i16);
        let excitation: [i32; 80] = core::array::from_fn(|_| next());
        let mut residual = [0; 80];
        predict_ltp(&mut history[..distance + 80], distance, &mut residual, &excitation, &b);
        for i in 0..80 {
            let mut p = 2;
            for j in 0..5 {
                p = smlawb(p, expected[i + 4 - j], i32::from(b[j]));
            }
            let r = excitation[i].wrapping_add(p.wrapping_shl(1));
            assert_eq!(residual[i], r);
            expected[i + distance] = r.wrapping_shl(1);
        }
        assert_eq!(history, expected);
    }
}
