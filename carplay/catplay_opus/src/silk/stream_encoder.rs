//! Streaming mono wideband SILK encoder for 20 ms CBR frames without FEC or DTX.
use super::{
    control, frame, gains, noise_shape, nsq, pitch_analysis,
    prediction::PredictionOrder,
    predictor,
    resampler::Resampler16k,
    vad::{Activity, Vad},
};
use crate::{
    range::Icdf8,
    range_encoder::{EncodeError, RangeEncoder},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub sample_rate: u32,
    pub bitrate: i32,
    pub complexity: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    InputLength,
    OutputTooSmall,
    Analysis,
    Frame(frame::Error),
    Entropy(EncodeError),
}
impl From<EncodeError> for Error {
    fn from(e: EncodeError) -> Self {
        Self::Entropy(e)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Payload {
    pub len: usize,
    pub bits: u32,
    pub signal_type: u8,
    pub quant_offset: u8,
}
pub struct Scratch {
    pitch: pitch_analysis::Scratch,
    noise: noise_shape::Scratch,
    predictor: predictor::PredictorScratch,
    frame: frame::Scratch,
    residual: [i16; 672],
    bytes: [u8; 1275],
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}
impl Scratch {
    pub const fn new() -> Self {
        Self {
            pitch: pitch_analysis::Scratch::new(),
            noise: noise_shape::Scratch::new(),
            predictor: predictor::PredictorScratch::new(),
            frame: frame::Scratch::new(),
            residual: [0; 672],
            bytes: [0; 1275],
        }
    }
}
#[derive(Clone)]
pub struct Encoder {
    config: Config,
    settings: control::Complexity,
    resampler: Resampler16k,
    vad: Vad,
    activity: Activity,
    noise: noise_shape::State,
    predictor: predictor::PredictorState,
    frame: frame::State,
    indices: frame::Indices,
    hp: control::HighPass,
    input: [i16; 322],
    history: [i16; 720],
    mid: [i16; 2],
    previous_lag: i32,
    previous_signal: u8,
    first: bool,
    bit_reservoir: i32,
    target_rate: i32,
    snr: i32,
    no_speech_counter: i32,
    time_since_switch: i32,
    allow_switch: i32,
}
/// Field-wise diagnostic view of the persistent outer control and analysis state.
/// Field order: reservoir, target bitrate, SNR, previous lag/type, reset flag,
/// frame counter, last gain index, entropy type/lag, HP smoother1, shaping
/// harmonic/tilt smoothers, summed log gain, LTP correlation, activity, input tilt,
/// four band qualities, two mono tail samples, silence counter, DTX, HP smoother2,
/// switch timer/permission, LP transition/mode/saved rate, LBRR bit count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub fields: [i32; 32],
    pub history: [i16; 720],
    pub input: [i16; 322],
    pub previous_nlsf: [i16; 16],
}
impl Encoder {
    pub fn new(config: Config) -> Result<Self, Error> {
        if ![16000, 24000, 48000].contains(&config.sample_rate) || config.complexity > 1 || !(5000..=512000).contains(&config.bitrate) {
            return Err(Error::Configuration);
        }
        let settings = control::complexity(16, config.complexity).map_err(|_| Error::Configuration)?;
        let mut frame = frame::State::new();
        frame.quantizer = nsq::NoiseShapingQuantizer::for_encoder(16, 100);
        frame.last_gain_index = 10;
        Ok(Self {
            config,
            settings,
            resampler: Resampler16k::new(config.sample_rate).ok_or(Error::Configuration)?,
            vad: Vad::new(),
            activity: Activity {
                speech_activity_q8: 0,
                input_tilt_q15: 0,
                input_quality_bands_q15: [0; 4],
            },
            noise: noise_shape::State::default(),
            predictor: predictor::PredictorState::default(),
            frame,
            indices: frame::Indices::default(),
            hp: control::HighPass::new(),
            input: [0; 322],
            history: [0; 720],
            mid: [0; 2],
            previous_lag: 100,
            previous_signal: 0,
            first: true,
            bit_reservoir: 0,
            target_rate: 0,
            snr: 0,
            no_speech_counter: 0,
            time_since_switch: 0,
            allow_switch: 0,
        })
    }
    pub fn config(&self) -> Config {
        self.config
    }
    /// First adaptive high-pass controller smoother, consumed by the Opus wrapper.
    pub fn high_pass_log_q15(&self) -> i32 {
        self.hp.smoothed_log_q15
    }
    pub fn frame_samples(&self) -> usize {
        self.config.sample_rate as usize / 50
    }
    pub fn reset(&mut self) {
        *self = Self::new(self.config).expect("validated encoder configuration");
    }
    /// Encode one standalone SILK payload. `bitrate` is the SILK API target rate;
    /// the caller supplies the complete payload bit budget separately in `max_bits`.
    /// This function adds no Opus TOC, outer adaptive filter, padding or mode selection.
    pub fn encode_payload(&mut self, pcm: &[i16], output: &mut [u8], max_bits: i32, s: &mut Scratch) -> Result<Payload, Error> {
        self.encode_payload_with_activity(pcm, output, max_bits, -1, s)
    }
    /// SILK API activity decision: -1 lets SILK decide, 0 marks no activity,
    /// 1 marks activity. The external no-activity decision clamps VAD to 12.
    pub fn encode_payload_with_activity(
        &mut self,
        pcm: &[i16],
        output: &mut [u8],
        max_bits: i32,
        activity: i32,
        s: &mut Scratch,
    ) -> Result<Payload, Error> {
        // A legal tiny budget can still produce the minimum six-byte SILK
        // payload. Keep every persistent field unchanged if the output is too
        // small after the actual entropy-coded length becomes known.
        let previous = self.clone();
        let result = self.encode_payload_in_place(pcm, output, max_bits, activity, s);
        if result.is_err() {
            *self = previous;
        }
        result
    }
    fn encode_payload_in_place(
        &mut self,
        pcm: &[i16],
        output: &mut [u8],
        max_bits: i32,
        activity: i32,
        s: &mut Scratch,
    ) -> Result<Payload, Error> {
        if !(-1..=1).contains(&activity) {
            return Err(Error::Configuration);
        }
        if pcm.len() != self.frame_samples() {
            return Err(Error::InputLength);
        }
        if !(0..=10200).contains(&max_bits) {
            return Err(Error::Configuration);
        }
        if output.len() < (max_bits as usize).div_ceil(8) {
            return Err(Error::OutputTooSmall);
        }
        self.resampler
            .process(pcm, &mut self.input[2..])
            .ok_or(Error::InputLength)?;
        self.hp
            .update(control::HighPassInput {
                fs_khz: 16,
                previous_signal_type: self.previous_signal,
                previous_lag: self.previous_lag as u32,
                quality_q15: self.activity.input_quality_bands_q15[0],
                speech_activity_q8: self.activity.speech_activity_q8,
            })
            .map_err(|_| Error::Analysis)?;
        self.target_rate = (((self.config.bitrate * 20 / 1000) * 50) - self.bit_reservoir * 1000 / 500).clamp(5000, self.config.bitrate);
        self.snr = control::snr(16, 4, self.target_rate)
            .map_err(|_| Error::Analysis)?
            .snr_db_q7;
        self.input[..2].copy_from_slice(&self.mid);
        self.mid.copy_from_slice(&self.input[320..322]);
        self.activity = self
            .vad
            .analyse(&self.input[1..321], 16)
            .map_err(|_| Error::Analysis)?;
        if activity == 0 && self.activity.speech_activity_q8 >= 13 {
            self.activity.speech_activity_q8 = 12;
        }
        let vad_active = self.activity.speech_activity_q8 >= 13;
        if !vad_active {
            self.no_speech_counter += 1;
            if self.no_speech_counter > 30 {
                self.no_speech_counter = 10;
            }
        } else {
            self.no_speech_counter = 0;
        }
        self.history[400..720].copy_from_slice(&self.input[1..321]);
        let pitch = pitch_analysis::analyse(
            &self.history[..672],
            pitch_analysis::Config {
                fs_khz: 16,
                subframes: 4,
                lpc_order: self.settings.pitch_lpc_order,
                pitch_complexity: self.settings.pitch_complexity,
                threshold1_q16: self.settings.pitch_threshold_q16,
                previous_lag: self.previous_lag,
                correlation_q15: self.predictor.ltp_correlation_q15,
                signal_type: if vad_active { 1 } else { 0 },
                previous_signal_type: self.previous_signal,
                first_frame_after_reset: self.first,
                activity: self.activity,
            },
            &mut s.residual,
            &mut s.pitch,
        )
        .map_err(|_| Error::Analysis)?;
        self.predictor.ltp_correlation_q15 = pitch.pitch.correlation_q15;
        let shape = noise_shape::analyse(
            &self.history,
            320,
            &s.residual[320..],
            noise_shape::Parameters {
                fs_khz: 16,
                subframes: 4,
                shaping_order: self.settings.shaping_lpc_order,
                lookahead_ms: (self.settings.shaping_lookahead / 16) as u8,
                warping_q16: self.settings.warping_q16,
                snr_db_q7: self.snr,
                speech_activity_q8: self.activity.speech_activity_q8,
                signal_type: pitch.signal_type,
                use_cbr: true,
                ltp_correlation_q15: pitch.pitch.correlation_q15,
                prediction_gain_q16: pitch.prediction_gain_q16,
                input_quality_bands_q15: self.activity.input_quality_bands_q15,
                pitch_lags: pitch.pitch.lags,
            },
            &mut self.noise,
            &mut s.noise,
        )
        .map_err(|_| Error::Analysis)?;
        let mut prediction = predictor::PredictorControls {
            gains_q16: shape.gains_q16,
            pitch_lags: pitch.pitch.lags,
            coding_quality_q14: shape.coding_quality_q14,
            ltp_indices: self.indices.ltp,
            periodicity_index: self.indices.per as i8,
            ltp_scale_index: self.indices.ltp_scale as i8,
            ..Default::default()
        };
        predictor::analyze(
            &predictor::PredictorConfig {
                order: PredictionOrder::Wb,
                subframe_length: 80,
                subframes: 4,
                first_frame_after_reset: self.first,
                interpolate: self.settings.interpolate_nlsfs,
                speech_activity_q8: self.activity.speech_activity_q8 as i32,
                survivors: self.settings.nlsf_survivors as usize,
                signal_type: pitch.signal_type,
                packet_loss_percent: 0,
                frames_per_packet: 1,
                lbrr: false,
                snr_db_q7: self.snr,
                conditional_coding: 0,
            },
            &mut self.predictor,
            &mut prediction,
            &self.history,
            320,
            &s.residual,
            320,
            &mut s.predictor,
        )
        .map_err(|_| Error::Analysis)?;
        let mut gain_state = gains::State {
            last_gain_index: self.frame.last_gain_index,
        };
        let mut gain = gains::Control {
            gains_q16: shape.gains_q16,
            residual_energy: prediction.residual_energy,
            residual_energy_q: prediction.residual_energy_q,
            ..Default::default()
        };
        gains::process_gains(
            &gains::Parameters {
                fs_khz: 16,
                subframes: 4,
                signal_type: pitch.signal_type,
                quant_offset_type: shape.quantizer_offset_type,
                snr_db_q7: self.snr,
                ltp_coding_gain_q7: prediction.ltp_prediction_gain_q7,
                input_tilt_q15: self.activity.input_tilt_q15,
                delayed_decision_states: self.settings.delayed_decision_states,
                speech_activity_q8: self.activity.speech_activity_q8,
                input_quality_q14: shape.input_quality_q14,
                coding_quality_q14: shape.coding_quality_q14,
                conditional_coding: 0,
            },
            &mut gain_state,
            &mut gain,
        )
        .map_err(|_| Error::Analysis)?;
        self.frame.last_gain_index = gain_state.last_gain_index;
        self.indices = frame::Indices {
            gains: gain.indices,
            nlsf: prediction.nlsf_indices,
            ltp: prediction.ltp_indices,
            lag: pitch.pitch.lag_index,
            contour: pitch.pitch.contour_index as usize,
            signal: pitch.signal_type as usize,
            quant_offset: gain.quant_offset_type as usize,
            interpolation: prediction.nlsf_interpolation_q2 as i32,
            per: prediction.periodicity_index as usize,
            ltp_scale: prediction.ltp_scale_index as usize,
            seed: 0,
        };
        let mut p = nsq::Parameters {
            fs_khz: 16,
            subframes: 4,
            signal_type: pitch.signal_type as usize,
            quant_offset: gain.quant_offset_type as usize,
            interpolation_q2: prediction.nlsf_interpolation_q2,
            prediction_q12: prediction.lpc_q12,
            ltp_q14: prediction.ltp_q14,
            harmonic_gain_q14: shape.harmonic_shape_gain_q14,
            tilt_q14: shape.tilt_q14,
            low_frequency_q14: shape.lf_shaping_q14,
            gains_q16: gain.gains_q16,
            pitch_lags: pitch.pitch.lags,
            lambda_q10: gain.lambda_q10,
            ltp_scale_q14: prediction.ltp_scale_q14,
            shaping_order: self.settings.shaping_lpc_order as usize,
            ..Default::default()
        };
        for k in 0..4 {
            p.shaping_q13[k].copy_from_slice(&shape.ar_q13[k * 24..(k + 1) * 24]);
        }
        let mut c = frame::Control {
            nsq: p,
            gains_unquantized_q16: gain.gains_unquantized_q16,
            last_gain_index_previous: gain.last_gain_index_previous,
        };
        let mut range = RangeEncoder::new_silk_scratch(&mut s.bytes)?;
        range.icdf(0, &Icdf8::new(&[192, 0], 8).expect("valid flag reservation model"))?;
        let result = frame::encode_stream(
            &self.history[320..640],
            &mut c,
            &mut self.indices,
            &mut self.frame,
            &mut range,
            &mut s.frame,
            0,
            max_bits,
            true,
        )
        .map_err(Error::Frame)?;
        self.history.copy_within(320..720, 0);
        self.previous_lag = pitch.pitch.lags[3];
        self.previous_signal = pitch.signal_type;
        self.first = false;
        let count = result.bytes as usize;
        range.patch_initial_bits(if vad_active { 2 } else { 0 }, 2)?;
        self.bit_reservoir = (self.bit_reservoir + count as i32 * 8 - self.config.bitrate * 20 / 1000).clamp(0, 10000);
        let threshold = 13 + super::math::smulwb(3188, self.time_since_switch);
        if i32::from(self.activity.speech_activity_q8) < threshold {
            self.allow_switch = 1;
            self.time_since_switch = 0;
        } else {
            self.allow_switch = 0;
            self.time_since_switch += 20;
        }
        range.shrink(count)?;
        range.done()?;
        if output.len() < count {
            return Err(Error::OutputTooSmall);
        }
        output[..count].copy_from_slice(range.buffer());
        Ok(Payload {
            len: count,
            bits: result.bits,
            signal_type: pitch.signal_type,
            quant_offset: gain.quant_offset_type,
        })
    }
    pub fn snapshot(&self) -> Snapshot {
        let mut f = [0; 32];
        f[0] = self.bit_reservoir;
        f[1] = self.target_rate;
        f[2] = self.snr;
        f[3] = self.previous_lag;
        f[4] = self.previous_signal as i32;
        f[5] = self.first as i32;
        f[6] = self.frame.frame_counter as i32;
        f[7] = self.frame.last_gain_index as i32;
        f[8] = self.frame.entropy.previous_signal as i32;
        f[9] = self.frame.entropy.previous_lag as i32;
        f[10] = self.hp.smoothed_log_q15;
        f[11] = self.noise.harmonic_shape_gain_smth_q16;
        f[12] = self.noise.tilt_smth_q16;
        f[13] = self.predictor.sum_log_gain_q7;
        f[14] = self.predictor.ltp_correlation_q15;
        f[15] = self.activity.speech_activity_q8 as i32;
        f[16] = self.activity.input_tilt_q15;
        f[17..21].copy_from_slice(&self.activity.input_quality_bands_q15);
        f[21] = self.mid[0] as i32;
        f[22] = self.mid[1] as i32;
        f[23] = self.no_speech_counter;
        f[25] = control::HighPass::new().smoothed_log_q15;
        f[26] = self.time_since_switch;
        f[27] = self.allow_switch;
        Snapshot {
            fields: f,
            history: self.history,
            input: self.input,
            previous_nlsf: self.predictor.previous_nlsf_q15,
        }
    }
}
