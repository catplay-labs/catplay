//! PCM adaptation for native CarLife audio. Input is already decoded signed i16.
//!
//! Ch3 is 48 kHz stereo s16le in exactly 4096-byte packets. Ch4 `Voice` is mono
//! s16le in 20 ms packets at the caller's selected rate, while `Navi` sends
//! resampled Ch4 chunks immediately up to 10,240 bytes per packet without tail
//! padding. Ch5 VR output uses 20 ms packets of 16 kHz mono s16le regardless of
//! the Ch4 rate. This crate
//! has no playback queue, codec, transport, pacing thread, or TxQueue consumer.
//! Queue acceptance does not imply USB delivery or peer acknowledgement.
//! Each writer retains at most one output packet and a split input frame.

mod microphone;
mod resample;
mod writer;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub sample_rate: u32,
    pub channels: u8,
    pub sample_bits: u8,
}
impl PcmFormat {
    pub const MEDIA: Self = Self {
        sample_rate: 48_000,
        channels: 2,
        sample_bits: 16,
    };
    pub const MICROPHONE: Self = Self {
        sample_rate: 16_000,
        channels: 1,
        sample_bits: 16,
    };
    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * usize::from(self.sample_bits) / 8
    }
    pub fn bytes_for_ms(self, millis: usize) -> usize {
        self.sample_rate as usize * self.frame_bytes() * millis / 1000
    }
}
pub use microphone::{
    MICROPHONE_CAPACITY_SAMPLES, MicrophoneError, MicrophoneInput, MicrophonePushReport, MicrophoneReadReport, MicrophoneStatus,
};
pub use resample::Resampler;
pub use writer::{DEFAULT_CH4_RATE, MEDIA_PACKET_BYTES, Packet, PcmError, PcmReport, PcmWriter, Role};
