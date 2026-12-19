// A restricted, interoperable mono WB encoder built around the exact SILK
// entropy coder, NLSF/LPC tools, resampler and single-state NSQ ports.
// Analysis choices are deliberately simpler than upstream's full SILK encoder.
use super::{
    SilkError,
    decoder::Indices,
    encode_entropy,
    math::*,
    nlsf,
    nsq::{NoiseShapingQuantizer, Parameters},
    resampler::Resampler16k,
    tables::*,
};
use crate::range_encoder::{EncodeError, RangeEncoder};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncoderError {
    InvalidSampleRate,
    InvalidBitrate,
    InvalidComplexity,
    InvalidFrameLength,
    OutputTooSmall,
    BitrateTooLow,
    Entropy(EncodeError),
    Quantizer(SilkError),
}
impl From<EncodeError> for EncoderError {
    fn from(value: EncodeError) -> Self {
        Self::Entropy(value)
    }
}
impl From<SilkError> for EncoderError {
    fn from(value: SilkError) -> Self {
        Self::Quantizer(value)
    }
}

/// The initial encoder profile: mono, 20 ms frames, 16 kHz SILK bandwidth.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncoderConfig {
    /// PCM input rate; 24000 is the default. Also supports 16000 and 48000.
    pub sample_rate: u32,
    /// Target bitrate including TOC. The legacy `silk::Encoder` rounds frame
    /// bytes down; `voice::Encoder` uses the native CBR nearest-byte rounding.
    pub bitrate: u32,
    /// Complexity 0 or 1. `voice::Encoder` follows the corresponding upstream
    /// fixed-point profile; the legacy SILK API uses simplified analysis.
    pub complexity: u8,
}
impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            sample_rate: 24000,
            bitrate: 24000,
            complexity: 0,
        }
    }
}

/// Native fixed-point PCM-to-Opus speech encoder, with no allocation or FFI.
///
/// This is a restricted SILK analysis profile. Quantization, bitstream syntax,
/// NLSF reconstruction and resampling use the original algorithms. Predictor
/// selection, voicing decisions and rate control are simpler than libopus;
/// encoded bytes are not expected to match libopus' encoder. No DTX or FEC is
/// emitted, and CELT/hybrid/stereo encoding is outside this API.
#[derive(Clone)]
pub struct Encoder {
    config: EncoderConfig,
    resampler: Resampler16k,
    quantizer: NoiseShapingQuantizer,
    history: [i16; 320],
    previous_gain_index: i8,
    frames: u64,
}
impl Encoder {
    pub fn new(config: EncoderConfig) -> Result<Self, EncoderError> {
        let resampler = Resampler16k::new(config.sample_rate).ok_or(EncoderError::InvalidSampleRate)?;
        if !(12000..=64000).contains(&config.bitrate) {
            return Err(EncoderError::InvalidBitrate);
        }
        if config.complexity > 1 {
            return Err(EncoderError::InvalidComplexity);
        }
        Ok(Self {
            config,
            resampler,
            quantizer: NoiseShapingQuantizer::new(),
            history: [0; 320],
            previous_gain_index: 10,
            frames: 0,
        })
    }
    pub fn config(&self) -> EncoderConfig {
        self.config
    }
    pub fn frame_samples(&self) -> usize {
        self.config.sample_rate as usize / 50
    }
    pub fn maximum_packet_bytes(&self) -> usize {
        self.config.bitrate as usize / 400
    }
    pub fn reset(&mut self) {
        *self = Self::new(self.config).expect("validated encoder configuration");
    }

    /// Encode one 20 ms frame into a complete mono SILK WB Opus packet.
    pub fn encode(&mut self, pcm: &[i16], packet: &mut [u8]) -> Result<usize, EncoderError> {
        if packet.len() < self.maximum_packet_bytes() {
            return Err(EncoderError::OutputTooSmall);
        }
        let bytes = self.encode_payload(pcm, &mut packet[1..])?;
        packet[0] = 0x48; // SILK WB, 20 ms, mono, one frame.
        Ok(bytes + 1)
    }

    /// Encode only the range-coded 20 ms SILK payload; an outer packet builder
    /// may combine several returned payloads under TOC 0x48.
    pub fn encode_payload(&mut self, pcm: &[i16], payload: &mut [u8]) -> Result<usize, EncoderError> {
        if pcm.len() != self.frame_samples() {
            return Err(EncoderError::InvalidFrameLength);
        }
        let budget = self.maximum_packet_bytes() - 1;
        if payload.len() < budget {
            return Err(EncoderError::OutputTooSmall);
        }
        let mut resampler = self.resampler.clone();
        let mut input = [0_i16; 320];
        resampler
            .process(pcm, &mut input)
            .ok_or(EncoderError::InvalidFrameLength)?;
        let mut window = [0_i16; 640];
        window[..320].copy_from_slice(&self.history);
        window[320..].copy_from_slice(&input);
        let (mut indices, mut parameters, initial_gain) = analyse(&window, self.config.complexity, self.frames);
        let minimum = (i32::from(self.previous_gain_index) - 16).max(0) as usize;
        let first = initial_gain.max(minimum).min(63);
        let mut encoded = [0_u8; 1274];
        let mut pulses = [0_i8; 320];
        let mut reconstructed = [0_i16; 320];
        for attempt in 0..(64 - first + 4) {
            let gain_index = (first + attempt).min(63);
            parameters.lambda_q10 = if first + attempt < 64 {
                1024
            } else {
                2048 << (first + attempt - 64)
            };
            indices.gains = [gain_index as i8, 4, 4, 4];
            parameters.gains_q16.fill(gain_from_index(gain_index));
            let mut candidate = self.quantizer.clone();
            let Some((mut range, plan)) = quantize_trial(
                &mut candidate,
                &parameters,
                &input,
                &mut pulses,
                &mut reconstructed,
                &indices,
                &mut encoded,
                (budget * 8) as u32,
                attempt > 0,
            )?
            else {
                continue;
            };
            // tell() cannot decrease, so an oversized trial cannot become the
            // first fitting gain. Keep the full scratch capacity: storage errors
            // have separate delayed-carry semantics from this bit-budget test.
            // Valid streams in this restricted profile need less than 1150 bytes
            // and cannot overflow the 1274-byte scratch before this rejection.
            let complete = if let Some(plan) = &plan {
                encode_entropy::encode_pulses_prepared_budgeted(
                    &mut range,
                    &pulses,
                    indices.signal,
                    indices.quant_offset,
                    (budget * 8) as u32,
                    plan,
                )?
            } else {
                encode_entropy::encode_pulses_budgeted(&mut range, &pulses, indices.signal, indices.quant_offset, 320, (budget * 8) as u32)?
            };
            if !complete {
                continue;
            }
            let bytes = range.tell().div_ceil(8) as usize;
            if bytes > budget {
                continue;
            }
            range.shrink(bytes)?;
            range.done()?;
            payload[..bytes].copy_from_slice(range.buffer());
            self.quantizer = candidate;
            self.previous_gain_index = gain_index as i8;
            self.resampler = resampler;
            self.history = input;
            self.frames = self.frames.wrapping_add(1);
            return Ok(bytes);
        }
        Err(EncoderError::BitrateTooLow)
    }
}

/// Only private, valid WB320 trials can activate prefix rejection.
#[expect(
    clippy::too_many_arguments,
    reason = "Each disposable gain trial reuses separate pulse, reconstruction and entropy buffers"
)]
fn quantize_trial<'a>(
    candidate: &mut NoiseShapingQuantizer,
    parameters: &Parameters,
    input: &[i16; 320],
    pulses: &mut [i8; 320],
    reconstructed: &mut [i16; 320],
    indices: &Indices,
    encoded: &'a mut [u8; 1274],
    max_bits: u32,
    active: bool,
) -> Result<Option<(RangeEncoder<'a>, Option<super::prefix_bound::PrefixPlan>)>, EncoderError> {
    let mut plan = None;
    let range = if active {
        let mut range = RangeEncoder::new(encoded)?;
        // Header failures retain their old precedence: NSQ must finish
        // and report any quantizer error before returning the header error.
        let header_result = encode_header(&mut range, indices);
        if header_result.is_ok() {
            plan = super::prefix_bound::PrefixPlan::new(indices.signal, indices.quant_offset, range.tell(), max_bits);
        }
        let complete = if let Some(observer) = &mut plan {
            candidate.quantize_wb_observed(parameters, input, pulses, reconstructed, observer)?
        } else {
            candidate.quantize(parameters, input, pulses, reconstructed)?;
            true
        };
        header_result?;
        if !complete {
            return Ok(None);
        }
        range
    } else {
        candidate.quantize(parameters, input, pulses, reconstructed)?;
        let mut range = RangeEncoder::new(encoded)?;
        encode_header(&mut range, indices)?;
        range
    };
    Ok(Some((range, plan)))
}

fn encode_header(range: &mut RangeEncoder<'_>, indices: &Indices) -> Result<(), EncodeError> {
    range.bit_logp(indices.signal != 0, 1)?;
    range.bit_logp(false, 1)?; // No LBRR for this profile.
    encode_entropy::encode_indices(range, indices, nlsf::WB, 16, 4, false, &mut 0, &mut 0)
}

fn gain_from_index(index: usize) -> i32 {
    log2lin((smulwb(1907825, index as i32) + 2090).min(3967))
}

fn analyse(window: &[i16; 640], complexity: u8, frames: u64) -> (Indices, Parameters, usize) {
    let mut indices = Indices {
        signal: 1,
        interpolation: 4,
        seed: (frames & 3) as i32,
        ..Indices::default()
    };
    let mut parameters = Parameters {
        seed: (frames & 3) as u8,
        ..Parameters::default()
    };
    let mut correlations = [0_i64; 17];
    for lag in 0..=16 {
        for i in 320..640 {
            correlations[lag] += i64::from(window[i]) * i64::from(window[i - lag]);
        }
    }
    let shift = (64 - correlations[0].unsigned_abs().leading_zeros()).saturating_sub(24);
    for r in &mut correlations {
        *r >>= shift;
    }
    let mut best_cost = i64::MAX;
    for candidate in 0..32 {
        let mut trial = [0_i8; 17];
        trial[0] = candidate;
        let coef = FIRST_STAGE_LPC[candidate as usize];
        let mut cost = 0_i64;
        for (&weight, &correlation) in FIRST_STAGE_WEIGHTS[candidate as usize]
            .iter()
            .zip(&correlations)
        {
            cost += i64::from(weight) * correlation;
        }
        let cost = cost.max(0);
        if cost < best_cost {
            best_cost = cost;
            indices.nlsf = trial;
            parameters.prediction_q12 = [coef; 2];
        }
    }
    // Every refinement cost is nonnegative, so zero cannot improve further.
    if complexity > 0 && best_cost > 0 {
        for position in 1..=16 {
            let current = indices.nlsf[position];
            for change in [-1, 1] {
                let mut trial = indices.nlsf;
                trial[position] = (current + change).clamp(-3, 3);
                let (cost, coef) = predictor_cost(&trial, &correlations);
                // A small prediction improvement must justify residual-index bits.
                if cost < best_cost - best_cost / 1000 {
                    best_cost = cost;
                    indices.nlsf = trial;
                    parameters.prediction_q12 = [coef; 2];
                }
            }
        }
    }
    let mut residual = [0_i16; 640];
    lpc_analysis_filter(&mut residual, window, &parameters.prediction_q12[1]);
    let energy = residual[320..]
        .iter()
        .map(|&x| i64::from(x) * i64::from(x))
        .sum::<i64>();
    if energy < 320 * 4 {
        indices.signal = 0;
        parameters.signal_type = 0;
    } else if frames > 0 {
        let mut best_lag = 32;
        let mut best_score = 0_i64;
        // Each parity advances its 160-sample energy window by two samples.
        let mut past_energies = [1_i64; 2];
        for lag in 32..=287 {
            if lag < 34 {
                for i in (320..640).step_by(2) {
                    past_energies[lag & 1] += i64::from(residual[i - lag]) * i64::from(residual[i - lag]);
                }
            } else {
                past_energies[lag & 1] -= i64::from(residual[640 - lag]) * i64::from(residual[640 - lag]);
                past_energies[lag & 1] += i64::from(residual[320 - lag]) * i64::from(residual[320 - lag]);
            }
            let past_energy = past_energies[lag & 1];
            let mut cross = 0_i64;
            for i in (320..640).step_by(2) {
                // All partial sums have magnitude <= 160 * 32768^2 < 2^38.
                // Wrapping avoids redundant overflow checks without losing bits.
                cross = cross.wrapping_add(i64::from(residual[i]) * i64::from(residual[i - lag]));
            }
            if cross > 0 {
                let gain = (cross * 32768 / past_energy).min(32767);
                let score = cross * gain;
                if score > best_score {
                    best_score = score;
                    best_lag = lag;
                }
            }
        }
        if best_score > energy * 8192 {
            indices.signal = 2;
            parameters.signal_type = 2;
            indices.lag = (best_lag - 32) as i16;
            parameters.pitch_lags.fill(best_lag as i32);
            for k in 0..4 {
                let mut best_error = i64::MAX;
                let mut best_vector = 1;
                for vector in 0..8 {
                    let mut error = 0_i64;
                    for i in 320 + k * 80..320 + (k + 1) * 80 {
                        let mut prediction = 0_i32;
                        for j in 0..5 {
                            prediction += i32::from(residual[i - best_lag + 2 - j]) * i32::from(LTP_GAIN_VQ_0[vector * 5 + j]);
                        }
                        let e = i64::from(residual[i]) - i64::from(rshift_round(prediction, 7));
                        error += e * e;
                    }
                    if error < best_error {
                        best_error = error;
                        best_vector = vector;
                    }
                }
                indices.ltp[k] = best_vector as i8;
                for j in 0..5 {
                    parameters.ltp_q14[k * 5 + j] = i16::from(LTP_GAIN_VQ_0[best_vector * 5 + j]) << 7;
                }
            }
        }
    }
    let mut excitation_energy = 0_u64;
    for i in 320..640 {
        let k = (i - 320) / 80;
        let mut value = i32::from(residual[i]);
        if indices.signal == 2 {
            let lag = parameters.pitch_lags[k] as usize;
            let mut prediction = 0_i32;
            for j in 0..5 {
                prediction += i32::from(residual[i - lag + 2 - j]) * i32::from(parameters.ltp_q14[k * 5 + j] >> 7);
            }
            value -= rshift_round(prediction, 7);
        }
        excitation_energy += (i64::from(value) * i64::from(value)) as u64;
    }
    let rms = isqrt(excitation_energy / 320).max(1);
    let desired = (u64::from(rms) * 32768).clamp(65536, i32::MAX as u64) as i32;
    let initial_gain = (((lin2log(desired) - 2090) as i64 * 65536) / 1907825).clamp(0, 63) as usize;
    if complexity > 0 {
        for k in 0..4 {
            let mut ar = parameters.prediction_q12[1];
            bwexpander(&mut ar, 58982);
            for (dst, coefficient) in parameters.shaping_q13[k].iter_mut().zip(ar) {
                *dst = sat16(i32::from(coefficient) * 2);
            }
            parameters.tilt_q14[k] = -1000;
            if indices.signal == 2 {
                parameters.harmonic_gain_q14[k] = 1000;
            }
        }
    }
    (indices, parameters, initial_gain)
}

fn predictor_cost(indices: &[i8; 17], r: &[i64; 17]) -> (i64, [i16; 16]) {
    let mut nlsfs = [0; 16];
    let mut a = [0; 16];
    nlsf::decode(indices, nlsf::WB, &mut nlsfs);
    nlsf::to_lpc(&nlsfs, &mut a);
    (folded_cost(&a, r), a)
}

fn folded_cost(a: &[i16; 16], r: &[i64; 17]) -> i64 {
    // Fold the symmetric Toeplitz form into one weight per correlation.
    // Each i16 product fits i32; each sum of at most 16 fits i64.
    let mut diagonal = 1_i64 << 24;
    for &value in a {
        diagonal += i64::from(i32::from(value) * i32::from(value));
    }
    let mut cost = diagonal.wrapping_mul(r[0]);
    for distance in 1..=16 {
        let mut weight = -(i64::from(a[distance - 1]) << 13);
        for i in 0..16 - distance {
            weight += 2 * i64::from(i32::from(a[i]) * i32::from(a[i + distance]));
        }
        // Reassociation preserves the old result modulo 2^64, without
        // introducing intermediate overflow for a cancelling quadratic form.
        cost = cost.wrapping_add(weight.wrapping_mul(r[distance]));
    }
    cost.max(0)
}

fn isqrt(mut value: u64) -> u32 {
    let mut root = 0_u64;
    let mut bit = 1_u64 << 62;
    while bit > value {
        bit >>= 2;
    }
    while bit != 0 {
        if value >= root + bit {
            value -= root + bit;
            root = (root >> 1) + bit;
        } else {
            root >>= 1;
        }
        bit >>= 2;
    }
    root as u32
}

// Generated from predictor_cost for each WB first-stage index with zero residuals.
// Folded Toeplitz quadratic form: w[0] = 2^24 + sum(a[i]^2),
// w[d] = 2*sum(a[i]*a[i+d]) - (a[d-1] << 13), for d in 1..16.
// All weights fit signed 32 bits. Keep the final max(0) after the full sum.
const FIRST_STAGE_LPC: [[i16; 16]; 32] = [
    [2435, 167, 527, -128, 336, -104, 171, -11, 53, 30, 25, 9, 31, 0, -20, 122],
    [
        4082, -2541, 1713, -1001, 674, -334, 345, -319, 372, -312, 171, -216, 155, -196, 124, -123,
    ],
    [
        6103, -3658, 1209, 512, -1563, 1405, -502, -165, 191, -325, 419, -406, -203, -155, 510, -209,
    ],
    [4897, -1876, 889, -618, 424, -396, 405, -209, 236, -170, 130, -185, 20, -39, 74, -40],
    [
        6725, -4824, 1792, 584, -2004, 1729, -448, -409, 447, -438, 177, 36, -357, -350, 254, 15,
    ],
    [
        4457, -1580, 1558, -871, 768, -462, 532, -535, 44, -289, 221, -226, 30, -127, 227, -173,
    ],
    [
        6387, -6854, 8580, -9124, 9216, -9202, 8842, -7851, 7419, -6760, 5524, -4209, 2962, -1808, 1025, -429,
    ],
    [
        7199, -5906, 2943, -436, 273, -596, 1226, -703, 125, -402, 151, -112, -165, -31, -440, 487,
    ],
    [
        6863, -3870, 1503, -550, 301, -1057, 33, 58, 433, -352, 368, 194, -151, -80, -551, 243,
    ],
    [454, 396, 257, 270, 62, 58, 138, 70, 108, 89, 56, 129, 95, 29, 23, -42],
    [
        6944, -5255, 4693, -4929, 4903, -4711, 4398, -3886, 3715, -3352, 2696, -2018, 1492, -1272, 977, -430,
    ],
    [
        7384, -5038, 2566, -1714, 1341, -1480, 1376, -971, 643, -559, 553, -392, 159, -246, 198, -24,
    ],
    [
        8628, -7942, 5297, -3442, 2325, -1890, 1797, -1531, 1037, -803, 809, -750, 208, -233, 552, -264,
    ],
    [
        6753, -4495, 1891, -346, -708, 126, 234, -435, 632, -587, 516, -336, -169, -305, 493, -193,
    ],
    [
        6537, -4363, 498, 1156, -360, -536, 635, 408, -368, -43, -270, 331, -410, 191, -630, 119,
    ],
    [
        7327, -3646, 141, 67, 372, -597, 430, -370, 439, -258, 115, -268, 403, -278, 176, -142,
    ],
    [
        7623, -6101, 2971, -1161, 710, -996, 968, -546, 221, -210, 43, 137, -238, -200, -103, 162,
    ],
    [
        6326, -5254, 3647, -887, -23, 870, -383, -668, 138, -464, 393, -543, 336, -177, 640, -418,
    ],
    [
        -1815, -1269, 1228, 618, 365, -284, 53, 124, 273, -104, -147, -228, -170, -249, -143, -149,
    ],
    [4757, -425, 0, -286, 81, -198, 178, -146, -36, 26, -20, 38, 55, -161, 53, -64],
    [
        1152, -2376, 891, -758, 692, -605, 470, -384, 302, -331, 143, -322, 32, -446, -49, -347,
    ],
    [6054, -2852, 460, 51, 17, -439, 335, -62, -11, -88, 80, -114, 256, -238, -196, -9],
    [
        6357, -3289, 1295, -718, 408, -513, 510, -487, 374, -442, 504, -416, 183, -133, 28, -22,
    ],
    [
        8747, -6950, 2385, -100, -94, -514, 678, -267, 237, -432, 131, 75, 136, -132, -404, 298,
    ],
    [
        5654, -2267, 504, 146, -1109, 388, -180, -51, 154, -69, 124, 24, -123, -279, 85, -106,
    ],
    [2987, 617, 421, -42, 140, -169, 119, -118, 18, -120, 123, -105, -55, -6, -86, -65],
    [
        4527, -3914, 1808, 1086, -1468, 2551, -297, -340, 353, -826, -203, -307, -576, -56, 194, 79,
    ],
    [
        8702, -10862, 10463, -8604, 6031, -3934, 2462, -1728, 1269, -1262, 1293, -1506, 1021, -585, 435, -246,
    ],
    [
        -4190, -2089, 252, 533, 17, -355, -402, -319, -381, -366, -387, -368, -443, -409, -244, -66,
    ],
    [
        -1952, -3356, -681, 87, 685, 264, 5, -196, -159, -181, -222, -388, -444, -514, -393, -340,
    ],
    [864, -1029, 95, 185, -104, -15, 175, -65, 78, -56, -202, -50, -119, -105, -136, -154],
    [
        11828, -17493, 15313, -5817, -3440, 5636, -1401, -2923, 2773, 252, -2188, 1091, 1028, -2077, 1482, -475,
    ],
];
const FIRST_STAGE_WEIGHTS: [[i32; 17]; 32] = [
    [
        23202177, -19288716, 1674608, -4980400, 2875420, -3204784, 1759976, -1398508, 393596, -232292, -127146, -63512, 24930, -132044,
        -56652, 757980, -999424,
    ],
    [
        45024180, -69426382, 44485912, -28884342, 18519562, -12887112, 9848764, -9432886, 8758020, -7945850, 6222398, -5037514, 4702034,
        -3921470, 3243054, -2019980, 1007616,
    ],
    [
        74676355, -110433126, 39895506, 11421726, -36110778, 35524874, -18166016, 950452, 6414082, -7659140, 7915886, -6102152, 3001278,
        -4465476, 9023864, -6728974, 1712128,
    ],
    [
        46138462, -64565862, 28558280, -16820320, 12253656, -9993988, 8962288, -6967240, 5245660, -4563782, 3538176, -3146616, 2038740,
        -894574, 1194324, -997968, 327680,
    ],
    [
        96938547, -146468894, 52945614, 21844054, -53918446, 45147608, -14917892, -8766302, 14245620, -9280880, 2966968, 1460704, -791906,
        -4179788, 6138780, -1879018, -122880,
    ],
    [
        43980848, -61798998, 34727464, -26933174, 19096946, -14974072, 11694154, -11319778, 7360570, -4980322, 5874880, -4976690, 3528830,
        -2634226, 3610542, -3401706, 1417216,
    ],
    [
        733089094,
        -1431621952,
        1356132076,
        -1253600008,
        1121867796,
        -976985020,
        827677578,
        -677751202,
        536081724,
        -408904288,
        294246888,
        -197258278,
        122518172,
        -68772436,
        33785218,
        -13876846,
        3514368,
    ],
    [
        115433557, -185871996, 100610890, -39886088, 23188434, -29495028, 31277918, -23339624, 11476860, -7409282, 5025324, -433472,
        -4106498, 8969104, -11833612, 10616306, -3989504,
    ],
    [
        83505001, -124246130, 58710182, -26337994, 17519592, -18028642, 9495716, -3711316, 9155550, -9345052, 5221882, 1328834, -4966280,
        5134110, -8788486, 7849210, -1990656,
    ],
    [
        17361770, -2853094, -2611034, -1607160, -1926222, -179554, -141140, -876246, -290832, -647294, -513602, -244262, -958398, -755280,
        -249948, -226552, 344064,
    ],
    [
        260968343, -491479212, 441707190, -406629842, 371597916, -330848094, 287028820, -242903662, 202406640, -164430706, 126286022,
        -91579374, 64030134, -44192250, 28508100, -13975424, 3522560,
    ],
    [
        114340146, -188182826, 119404310, -80393838, 65527268, -58982008, 51285078, -39469616, 29010614, -22963492, 18957176, -13926900,
        9136480, -7053672, 5181120, -1976448, 196608,
    ],
    [
        212160544, -373729784, 273030494, -191718200, 143070808, -115483182, 96950826, -79036708, 61565018, -48698026, 39823524, -30369170,
        21099484, -17289368, 15627424, -9077568, 2162688,
    ],
    [
        88566997, -136690514, 64102416, -14240156, -6400650, 3103046, 9055954, -16433238, 20121544, -18432218, 13623618, -8467156, 5210030,
        -7896878, 10892088, -6645314, 1581056,
    ],
    [
        82051655, -115638898, 30250630, 14109222, -6981136, -9788448, 8594920, 2518478, -7894546, 4879220, -5706766, 8764990, -10090910,
        11471758, -10839686, 6716766, -974848,
    ],
    [
        85231591, -116946766, 33502512, -4819018, 10873190, -16202458, 15164762, -13377644, 12230204, -8776270, 6129888, -7968488,
        10158798, -8698624, 5891944, -3522660, 1163264,
    ],
    [
        125262620, -204965132, 118963106, -60499474, 40188550, -36460302, 30812676, -19832964, 10026138, -3935280, -714536, 3921328,
        -3298642, 1119906, -1908662, 3313628, -1327104,
    ],
    [
        101249915, -165591978, 97808302, -35307152, -2950540, 9803902, -3542962, -11070910, 15668540, -14245444, 16487190, -16027350,
        15968936, -14765928, 13939608, -10531416, 3424256,
    ],
    [
        24096265, 18487490, 5139852, -13873560, -5128188, -1572858, 2256706, -2227378, -2420464, -2372238, 1219200, 1566262, 2581466,
        2293500, 2937060, 1712326, 1220608,
    ],
    [
        39807118, -43244966, 3919618, -2882418, 3311698, -2651524, 3465896, -2888988, 919914, 457962, -309550, 437938, 385432, -2027364,
        1877554, -1043072, 524288,
    ],
    [
        26979034, -23902384, 29824904, -15776238, 13822776, -11732922, 10064026, -8052274, 6961810, -5422614, 5656382, -3266144, 5269678,
        -1675234, 5189680, -398080, 2842624,
    ],
    [
        62273254, -87164586, 28700050, -3719368, 2745550, -7566742, 8296760, -3868674, 1026104, -1352514, 2552274, -3735154, 5209850,
        -3869152, -372136, 1496660, 73728,
    ],
    [
        71940395, -108064886, 52708276, -26843350, 18442838, -16644542, 16688168, -15404936, 13890526, -13498632, 13475546, -11024196,
        6713520, -3431262, 1590244, -509084, 180224,
    ],
    [
        148645474, -228385320, 100225648, -23513368, 10261314, -18626870, 20704018, -15582126, 12351184, -10145046, 5232886, -2256366,
        1612904, 3613740, -10128432, 8522780, -2441216,
    ],
    [
        55730839, -75447344, 22944440, 3119094, -16117722, 14411334, -4990480, 76714, 2640592, -1892818, 1382386, -208038, -267778,
        -2639554, 3727352, -1894968, 868352,
    ],
    [
        26390885, -20466278, -2325756, -3742832, 1173596, -2193258, 2045738, -1763222, 1019994, -784426, 1540356, -1718784, 457234, 253862,
        -544822, 316202, 532480,
    ],
    [
        67226167, -94676252, 40053456, 19067696, -49332176, 38556172, -22026560, -8916634, 12282886, -10035202, 4960852, 3379254, -1388700,
        2978600, 1596816, -873982, -647168,
    ],
    [
        463662291, -866527052, 718457600, -542398254, 384906206, -268913370, 197106110, -157675976, 136539904, -121222706, 104172644,
        -81677326, 56151154, -33143108, 17707164, -7844904, 2015232,
    ],
    [
        40426241, 53604332, 14635594, -5249250, -1901044, 5330452, 8126998, 7798034, 7261452, 7359806, 7158134, 7636514, 8242466, 8042644,
        5670996, 2551928, 540672,
    ],
    [
        33888199, 35871278, 30158278, 1134644, -4597756, -6174790, -745494, 1490370, 2925770, 3035332, 4751058, 6479390, 8837946, 8744800,
        8027040, 4546816, 2785280,
    ],
    [
        18791616, -8948434, 8285190, -66588, -1670366, 559154, 564698, -1820948, 725954, -401538, 184044, 1775048, 337238, 1044036, 942084,
        848000, 1261568,
    ],
    [
        806637453,
        -1261239668,
        489990384,
        127575476,
        -259157824,
        44583122,
        149538690,
        -122909562,
        -30835848,
        113573292,
        -51896452,
        -69816606,
        138960700,
        -123951490,
        68691326,
        -23377144,
        3891200,
    ],
];

#[cfg(test)]
mod first_stage_regression {
    use super::*;
    #[test]
    fn precomputed_first_stage_matches_dynamic_nlsf_and_cost() {
        let mut state = 0x94d0_49bbu32;
        for _ in 0..2048 {
            let mut correlations = [0i64; 17];
            for v in &mut correlations {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *v = i64::from((state >> 8) as i32) - (1 << 23);
            }
            for candidate in 0..32 {
                let mut indices = [0i8; 17];
                indices[0] = candidate as i8;
                let (reference, lpc) = predictor_cost(&indices, &correlations);
                let actual = FIRST_STAGE_WEIGHTS[candidate]
                    .iter()
                    .zip(&correlations)
                    .map(|(&w, &r)| i64::from(w) * r)
                    .sum::<i64>()
                    .max(0);
                assert_eq!(lpc, FIRST_STAGE_LPC[candidate]);
                assert_eq!(actual, reference);
            }
        }
    }
}

#[cfg(test)]
mod refinement_cost_regression {
    use super::folded_cost;

    #[test]
    fn folded_cost_matches_independent_full_matrix() {
        let mut seed = 42_u64;
        for case in 0..4096 {
            let a = core::array::from_fn(|i| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                match case % 8 {
                    0 => i16::MIN,
                    1 => i16::MAX,
                    2 => {
                        if i % 2 == 0 {
                            i16::MIN
                        } else {
                            i16::MAX
                        }
                    }
                    3 => 0,
                    _ => (seed >> 32) as i16,
                }
            });
            let r = core::array::from_fn(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                if case < 2048 { (seed as i32 as i64) >> 7 } else { seed as i64 }
            });
            // i128 keeps the original unfactored expression exact, even for
            // deliberately oversized correlations exercising cancellation.
            let mut reference = i128::from(r[0]) << 24;
            for i in 0..16 {
                reference -= (i128::from(a[i]) * i128::from(r[i + 1])) << 13;
                for j in 0..16 {
                    reference += i128::from(a[i]) * i128::from(a[j]) * i128::from(r[i.abs_diff(j)]);
                }
            }
            assert_eq!(folded_cost(&a, &r), (reference as i64).max(0), "case {case}");
        }
    }
}
