//! Shared stateful H.264 encoder contract and borrowed input frames.
pub use catplay_yuv::{Frame, FrameError, RgbFormat};

use bytes::BytesMut;

#[derive(Clone, Copy, Debug, Default)]
pub struct EncodeOptions {
    /// Request an IDR for this picture. IDR-only backends may always emit one.
    pub force_keyframe: bool,
}

/// One configured, synchronous H.264 stream. Reuse the same encoder across frames.
///
/// Input dimensions must match `dimensions()` (coded dimensions for V4L2).
/// Successful calls append one complete Annex-B access unit, including SPS/PPS
/// for IDRs. Errors leave `out` unchanged; a failed hardware session may require
/// reopening. Input views are borrowed only for the duration of the call.
pub trait H264Encoder {
    type Error: std::error::Error + Send + Sync + 'static;

    fn dimensions(&self) -> (usize, usize);
    fn encode(&mut self, frame: Frame<'_>, options: EncodeOptions, out: &mut BytesMut) -> Result<(), Self::Error>;
}
