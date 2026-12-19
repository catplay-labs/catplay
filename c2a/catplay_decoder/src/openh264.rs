use catplay_yuv::{Frame, FrameError, YuvShadowBuffer};

use crate::H264Decoder;

#[derive(Debug, thiserror::Error)]
pub enum OpenH264Error {
    #[error(transparent)]
    Decoder(#[from] ::openh264::Error),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

/// Software decoder with owned I420 pictures. References remain inside OpenH264;
/// each returned picture can outlive subsequent calls without a hardware lease.
pub struct OpenH264Decoder {
    decoder: ::openh264::decoder::Decoder,
    annex_b: Vec<u8>,
}

impl OpenH264Decoder {
    pub fn new() -> Result<Self, OpenH264Error> {
        Ok(Self {
            decoder: ::openh264::decoder::Decoder::new()?,
            annex_b: Vec::new(),
        })
    }
}

impl H264Decoder for OpenH264Decoder {
    type Error = OpenH264Error;
    type Picture = YuvShadowBuffer;

    fn decode(&mut self, input: &[u8]) -> Result<Vec<YuvShadowBuffer>, OpenH264Error> {
        let bytes = if input.is_empty() || input.starts_with(&[0, 0, 1]) || input.starts_with(&[0, 0, 0, 1]) {
            input
        } else {
            self.annex_b.clear();
            self.annex_b.extend_from_slice(&[0, 0, 0, 1]);
            self.annex_b.extend_from_slice(input);
            &self.annex_b
        };
        let mut pictures = Vec::new();
        for nal in ::openh264::nal_units(bytes) {
            let Some(decoded) = self.decoder.decode(nal)? else {
                continue;
            };
            use ::openh264::formats::YUVSource;
            let (width, height) = decoded.dimensions();
            let (y, u, v) = decoded.strides();
            let frame = Frame::i420(width, height, [decoded.y(), decoded.u(), decoded.v()], [y, u, v])?;
            let mut owned = YuvShadowBuffer::i420(width, height);
            frame.copy_to_i420(&mut owned, &mut Vec::new())?;
            pictures.push(owned);
        }
        Ok(pictures)
    }
}
