//! Allocation-free mono VoIP encoder with 20–120 ms packet aggregation.
//!
//! The PCM rate defaults to 24 kHz. The current speech profile codes SILK WB
//! (16 kHz internally, approximately 8 kHz audio bandwidth), not narrowband.
//! Use [`crate::celt::codec::MonoEncoder`] when a wider passband is required. Longer
//! packets contain independent 20 ms frames, as defined by Opus framing.
use crate::packet_builder::{PacketBuildError, PacketBuilder};
use crate::{silk, voice_encoder};

pub use crate::silk::EncoderConfig as Config;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VoiceError {
    InvalidDuration,
    OutputTooSmall,
    Encoder(silk::EncoderError),
    FixedEncoder(voice_encoder::EncoderError),
    Packet(PacketBuildError),
}
impl From<silk::EncoderError> for VoiceError {
    fn from(e: silk::EncoderError) -> Self {
        Self::Encoder(e)
    }
}
impl From<voice_encoder::EncoderError> for VoiceError {
    fn from(e: voice_encoder::EncoderError) -> Self {
        match e {
            voice_encoder::EncoderError::InvalidSampleRate => Self::Encoder(silk::EncoderError::InvalidSampleRate),
            voice_encoder::EncoderError::InvalidBitrate => Self::Encoder(silk::EncoderError::InvalidBitrate),
            voice_encoder::EncoderError::InvalidComplexity => Self::Encoder(silk::EncoderError::InvalidComplexity),
            _ => Self::FixedEncoder(e),
        }
    }
}
impl From<PacketBuildError> for VoiceError {
    fn from(e: PacketBuildError) -> Self {
        Self::Packet(e)
    }
}

/// Caller-owned compressed frame staging. PCM is borrowed, not copied here.
pub struct EncodeScratch {
    frames: [[u8; 160]; 6],
    encoder: voice_encoder::Scratch,
}
impl EncodeScratch {
    pub const fn new() -> Self {
        Self {
            frames: [[0; 160]; 6],
            encoder: voice_encoder::Scratch::new(),
        }
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).frames).write([[0; 160]; 6]);
            voice_encoder::Scratch::init_in_place(&mut *core::ptr::addr_of_mut!((*ptr).encoder).cast());
            slot.assume_init_mut()
        }
    }
}
impl Default for EncodeScratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Fixed-point mono SILK WB VOIP encoder, matching the pinned C 20 ms profile.
/// Longer packets aggregate independent 20 ms frames. No DTX or in-band FEC.
#[derive(Clone)]
pub struct Encoder {
    inner: voice_encoder::Encoder,
}
impl Encoder {
    pub fn new(config: Config) -> Result<Self, VoiceError> {
        Ok(Self {
            inner: voice_encoder::Encoder::new(config)?,
        })
    }
    /// Initialize caller-owned storage without a whole-state stack temporary.
    pub fn init_in_place(slot: &mut core::mem::MaybeUninit<Self>, config: Config) -> Result<&mut Self, VoiceError> {
        let ptr = slot.as_mut_ptr();
        // SAFETY: every field is written once before exposing an initialized reference.
        unsafe {
            core::ptr::addr_of_mut!((*ptr).inner).write(voice_encoder::Encoder::new(config)?);
            Ok(slot.assume_init_mut())
        }
    }

    pub fn config(&self) -> Config {
        self.inner.config()
    }
    pub fn frame_samples(&self) -> usize {
        self.inner.frame_samples()
    }
    pub fn reset(&mut self) {
        self.inner.reset();
    }

    /// Conservative output capacity for a packet of 20, 40, 60, 80, 100 or 120 ms.
    /// The bitrate limits each 20 ms frame. Aggregation can add one header byte.
    pub fn maximum_packet_bytes(&self, duration_ms: u32) -> Result<usize, VoiceError> {
        if duration_ms == 0 || duration_ms > 120 || !duration_ms.is_multiple_of(20) {
            return Err(VoiceError::InvalidDuration);
        }
        let frames = duration_ms as usize / 20;
        Ok(frames * self.inner.maximum_packet_bytes() + usize::from(frames > 2))
    }

    /// Encode one or more complete 20 ms PCM frames into one Opus packet.
    /// Stream state is committed only after all frames and the packet succeed.
    /// The caller must provide `maximum_packet_bytes(duration_ms)` capacity.
    pub fn encode(&mut self, pcm: &[i16], output: &mut [u8], scratch: &mut EncodeScratch) -> Result<usize, VoiceError> {
        let samples = self.frame_samples();
        if pcm.is_empty() || !pcm.len().is_multiple_of(samples) || pcm.len() / samples > 6 {
            return Err(VoiceError::InvalidDuration);
        }
        let frames = pcm.len() / samples;
        if output.len() < self.maximum_packet_bytes(frames as u32 * 20)? {
            return Err(VoiceError::OutputTooSmall);
        }
        // The inner 20 ms entry point already rolls back errors. Cloning the
        // whole stream again is needed only for a multi-frame transaction.
        if frames == 1 {
            return Ok(self.inner.encode20(pcm, output, &mut scratch.encoder)?);
        }
        let mut candidate = self.inner.clone();
        let mut sizes = [0; 6];
        for (i, input) in pcm.chunks_exact(samples).enumerate() {
            sizes[i] = candidate.encode20(input, &mut scratch.frames[i], &mut scratch.encoder)?;
        }
        let mut packet = PacketBuilder::new();
        for (i, frame) in scratch.frames[..frames].iter().enumerate() {
            packet.push_packet_discard_padding(&frame[..sizes[i]])?;
        }
        let bytes = packet.write(output)?;
        self.inner = candidate;
        Ok(bytes)
    }
}
