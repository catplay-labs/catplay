//! Stateful H.264 decoding without prescribing hardware queues or picture ownership.
use catplay_yuv::{Frame, FrameError, YuvShadowBuffer};

/// The returned view borrows this picture. Hardware pictures may retain a
/// CAPTURE lease; keep the picture alive while consuming the view.
pub trait DecodedPicture {
    fn frame(&self) -> Result<Frame<'_>, FrameError>;

    /// Normalize a leased picture into owned I420 before releasing its producer.
    fn into_i420(self) -> Result<YuvShadowBuffer, FrameError>
    where
        Self: Sized,
    {
        let frame = self.frame()?;
        let (width, height) = frame.dimensions();
        let mut owned = YuvShadowBuffer::i420(width, height);
        frame.copy_to_i420(&mut owned, &mut Vec::new())?;
        Ok(owned)
    }
}

/// One configured decoder session, reused across calls. Input contains complete
/// bare NAL units or Annex-B packets, not arbitrary fragments of a NAL.
/// Parameter-set-only input may return no pictures. Pictures own/lease their
/// storage independently of the mutable decoder borrow. Supplied backends target
/// low-latency I/P streams; delayed/B-picture draining is not part of this contract.
pub trait H264Decoder {
    type Error: std::error::Error + Send + Sync + 'static;
    type Picture: DecodedPicture;

    fn decode(&mut self, input: &[u8]) -> Result<Vec<Self::Picture>, Self::Error>;
}

impl DecodedPicture for YuvShadowBuffer {
    fn into_i420(self) -> Result<YuvShadowBuffer, FrameError> {
        Ok(self)
    }

    fn frame(&self) -> Result<Frame<'_>, FrameError> {
        let layout = self.layout();
        Frame::i420(
            layout.width,
            layout.height,
            self.yuv_slices(),
            [layout.width, layout.chroma_width, layout.chroma_width],
        )
    }
}

#[cfg(feature = "openh264")]
mod openh264;
#[cfg(feature = "openh264")]
pub use openh264::{OpenH264Decoder, OpenH264Error};
