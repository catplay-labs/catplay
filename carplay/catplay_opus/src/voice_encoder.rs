//! Fixed mono wide-band 20 ms Opus VOIP profile, matching the pinned
//! libopus `opus_encode` path: CBR, voice signal, c0/c1, no FEC or DTX.
pub use crate::silk::EncoderConfig;
use crate::{
    packet::Toc,
    packet_builder::{PacketBuildError, PacketBuilder},
    silk::{math::*, stream_encoder},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderError {
    InvalidSampleRate,
    InvalidBitrate,
    InvalidComplexity,
    InvalidFrameLength,
    OutputTooSmall,
    Stream(stream_encoder::Error),
    Packet(PacketBuildError),
}
impl From<stream_encoder::Error> for EncoderError {
    fn from(e: stream_encoder::Error) -> Self {
        Self::Stream(e)
    }
}
impl From<PacketBuildError> for EncoderError {
    fn from(e: PacketBuildError) -> Self {
        Self::Packet(e)
    }
}
/// Persistent codec and outer adaptive high-pass state; all storage is native Rust.
#[derive(Clone)]
pub struct Encoder {
    config: EncoderConfig,
    silk: stream_encoder::Encoder,
    high_pass_log2_q15: i32,
    high_pass_memory: [i32; 2],
}
/// Caller-owned input-filter, entropy and frame-analysis workspace.
pub struct Scratch {
    silk: stream_encoder::Scratch,
    filtered: [i16; 960],
    payload: [u8; 1275],
}
impl Scratch {
    /// Initialize caller storage without a whole-workspace stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        let ptr = slot.as_mut_ptr();
        // SAFETY: Scratch and every transitive stream/pitch/noise/predictor/frame
        // workspace field contain only integers and integer arrays; zero is a
        // valid representation throughout (there are no references or enums).
        // Frame's two NSQ scratch snapshots are overwritten before reading:
        // base_nsq unconditionally; lower_nsq before found_lower can restore it.
        // Their constructor's nonzero previous gain is therefore not needed.
        unsafe {
            ptr.write_bytes(0, 1);
            &mut *ptr
        }
    }
    pub const fn new() -> Self {
        Self {
            silk: stream_encoder::Scratch::new(),
            filtered: [0; 960],
            payload: [0; 1275],
        }
    }
}
impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}
impl Encoder {
    pub fn new(config: EncoderConfig) -> Result<Self, EncoderError> {
        if !matches!(config.sample_rate, 16000 | 24000 | 48000) {
            return Err(EncoderError::InvalidSampleRate);
        }
        if !(12000..=64000).contains(&config.bitrate) {
            return Err(EncoderError::InvalidBitrate);
        }
        if config.complexity > 1 {
            return Err(EncoderError::InvalidComplexity);
        }
        let bytes = ((config.bitrate / 50 + 4) / 8) as i32;
        let silk = stream_encoder::Encoder::new(stream_encoder::Config {
            sample_rate: config.sample_rate,
            bitrate: (bytes - 1) * 400,
            complexity: config.complexity,
        })?;
        Ok(Self {
            config,
            silk,
            high_pass_log2_q15: lin2log(60) << 8,
            high_pass_memory: [0; 2],
        })
    }
    pub fn config(&self) -> EncoderConfig {
        self.config
    }
    pub fn frame_samples(&self) -> usize {
        self.config.sample_rate as usize / 50
    }
    /// Full CBR packet size, using libopus' nearest-byte rate rounding.
    pub fn maximum_packet_bytes(&self) -> usize {
        ((self.config.bitrate / 50 + 4) / 8) as usize
    }
    pub fn reset(&mut self) {
        *self = Self::new(self.config).expect("validated encoder configuration");
    }
    /// Encode a complete mono WB Opus packet from exactly 20 ms of PCM.
    /// Input/output sizing errors leave codec state and caller output unchanged.
    pub fn encode20(&mut self, pcm: &[i16], packet: &mut [u8], scratch: &mut Scratch) -> Result<usize, EncoderError> {
        if pcm.len() != self.frame_samples() {
            return Err(EncoderError::InvalidFrameLength);
        }
        let bytes = self.maximum_packet_bytes();
        if packet.len() < bytes {
            return Err(EncoderError::OutputTooSmall);
        }
        let next_high_pass_log2_q15 = smlawb(
            self.high_pass_log2_q15,
            self.silk
                .high_pass_log_q15()
                .wrapping_sub(self.high_pass_log2_q15),
            983,
        );
        let cutoff = log2lin(next_high_pass_log2_q15 >> 8);
        let mut next_high_pass_memory = self.high_pass_memory;
        high_pass(
            pcm,
            &mut scratch.filtered[..pcm.len()],
            cutoff,
            self.config.sample_rate,
            &mut next_high_pass_memory,
        );
        let max_bits = ((bytes - 1) * 8) as i32;
        let activity = if pcm.iter().all(|&sample| sample == 0) { 0 } else { -1 };
        let payload = self.silk.encode_payload_with_activity(
            &scratch.filtered[..pcm.len()],
            &mut scratch.payload,
            max_bits,
            activity,
            &mut scratch.silk,
        )?;
        let mut length = payload.len;
        if payload.bits > max_bits as u32 {
            scratch.payload[0] = 0;
            length = 1;
        } else {
            // SILK carries no raw entropy bits; Opus removes zero termination
            // bytes while retaining at least two bytes of coded payload.
            while length > 2 && scratch.payload[length - 1] == 0 {
                length -= 1;
            }
        }
        let mut builder = PacketBuilder::new();
        builder.push_frame(Toc::new(0x48), &scratch.payload[..length])?;
        let length = builder.write_padded(packet, bytes)?;
        self.high_pass_log2_q15 = next_high_pass_log2_q15;
        self.high_pass_memory = next_high_pass_memory;
        Ok(length)
    }
}

// src/opus_encoder.c hp_cutoff and silk_biquad_alt_stride1, retaining every
// fixed-point split, product and rounding operation of the pinned C path.
fn high_pass(input: &[i16], output: &mut [i16], cutoff_hz: i32, sample_rate: u32, state: &mut [i32; 2]) {
    let fc = 2471 * cutoff_hz / (sample_rate as i32 / 1000);
    let r = (1 << 28) - 471 * fc;
    let b = [r, r.wrapping_neg().wrapping_shl(1), r];
    let rq22 = r >> 6;
    let a = [smulww(rq22, smulww(fc, fc) - (2 << 22)), smulww(rq22, rq22)];
    let a0 = a[0].wrapping_neg();
    let a1 = a[1].wrapping_neg();
    let (a0_low, a0_high) = (a0 & 16383, a0 >> 14);
    let (a1_low, a1_high) = (a1 & 16383, a1 >> 14);
    for (&sample, out) in input.iter().zip(output) {
        let sample = i32::from(sample);
        let value = smlawb(state[0], b[0], sample).wrapping_shl(2);
        state[0] = state[1].wrapping_add(rshift_round(smulwb(value, a0_low), 14));
        state[0] = smlawb(state[0], value, a0_high);
        state[0] = smlawb(state[0], b[1], sample);
        state[1] = rshift_round(smulwb(value, a1_low), 14);
        state[1] = smlawb(state[1], value, a1_high);
        state[1] = smlawb(state[1], b[2], sample);
        *out = sat16(value.wrapping_add(16383) >> 14);
    }
}
