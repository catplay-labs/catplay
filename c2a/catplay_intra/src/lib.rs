//! Portable, IDR-only H.264 encoder with native CarPlay headers.
//!
//! This backend deliberately implements only the active I16/CABAC path of the
//! framebuffer encoder. Reconstruction keeps only neighbor edges and feeds
//! coefficients directly to CABAC one macroblock at a time.

mod cabac;
mod cabac_tables;
mod headers;
mod intra;
mod syntax;
mod types;

use bytes::BytesMut;

use catplay_yuv::YuvShadowBuffer;

mod encoder;
mod error;
pub use error::IntraError;

/// I16/CABAC encoder that emits Apple-compatible SPS/PPS and IDR frames directly.
pub struct IntraEncoder {
    width: usize,
    height: usize,
    parameter_sets: Vec<u8>,
    yuv: YuvShadowBuffer,
    rgba_scratch: Vec<u8>,
    idr_pic_id: u32,
    max_frame_bytes: Option<usize>,
    initial_qp: u8,
    maximum_qp: u8,
    last_frame_qp: Option<u8>,
}

impl IntraEncoder {
    pub fn new(width: i32, height: i32, fps: i32) -> Result<Self, IntraError> {
        if width <= 0 || height <= 0 || fps <= 0 {
            return Err(IntraError::InvalidConfiguration("invalid image configuration"));
        }
        let (width, height) = (width as usize, height as usize);
        let parameter_sets = headers::parameter_sets(width, height, fps as u32).map_err(IntraError::InvalidConfiguration)?;
        Ok(Self {
            width,
            height,
            parameter_sets,
            yuv: YuvShadowBuffer::i420(width, height),
            rgba_scratch: Vec::new(),
            idr_pic_id: 0,
            max_frame_bytes: None,
            initial_qp: 23,
            maximum_qp: 51,
            last_frame_qp: None,
        })
    }

    /// Optional receiver limit on the complete Annex-B IDR, including CABAC padding.
    pub fn set_max_frame_bytes(&mut self, limit: Option<usize>) {
        self.max_frame_bytes = limit;
    }

    /// Choose the starting QP and the highest QP allowed on a retry (defaults: 23 and 51).
    /// Both values are inclusive and must satisfy `initial <= maximum <= 51`.
    /// Each frame starts at `initial`. Retries increase QP by three, capped at
    /// `maximum`. Equal values request a fixed QP. Size and CABAC limits still apply.
    pub fn set_qp_range(&mut self, initial: u8, maximum: u8) -> Result<(), IntraError> {
        if initial > maximum || maximum > 51 {
            return Err(IntraError::InvalidQpRange { initial, maximum });
        }
        self.initial_qp = initial;
        self.maximum_qp = maximum;
        Ok(())
    }

    /// QP of the most recently emitted frame, or None before the first success.
    pub fn last_frame_qp(&self) -> Option<u8> {
        self.last_frame_qp
    }

    /// Encode packed, unpadded I420 with the configured visible dimensions.
    /// This also permits comparisons with other encoders on identical samples.
    pub fn encode_i420(&mut self, y: &[u8], u: &[u8], v: &[u8], out: &mut BytesMut) -> Result<(), IntraError> {
        if y.len() != self.width * self.height || u.len() != self.width * self.height / 4 || v.len() != u.len() {
            return Err(IntraError::InvalidInput("I420 plane lengths do not match configuration"));
        }
        let (nal, qp) = self.encode_planes(y, u, v)?;
        self.append_frame(&nal, qp, out);
        Ok(())
    }

    fn encode_planes(&self, y: &[u8], u: &[u8], v: &[u8]) -> Result<(Vec<u8>, u8), IntraError> {
        let mut qp = self.initial_qp;
        loop {
            match self.encode_at_qp(y, u, v, qp) {
                Ok(nal) => return Ok((nal, qp)),
                Err(error) if qp == self.maximum_qp => return Err(error),
                Err(_) => qp = (qp + 3).min(self.maximum_qp),
            }
        }
    }

    fn encode_at_qp(&self, y: &[u8], u: &[u8], v: &[u8], qp: u8) -> Result<Vec<u8>, IntraError> {
        let mb_width = self.width.div_ceil(16);
        let mb_count = mb_width * self.height.div_ceil(16);
        let header = headers::idr_header(qp, self.idr_pic_id);
        let mut writer = syntax::SliceWriter::new(mb_width, qp, header);
        intra::visit_frame(y, u, v, self.width, self.height, qp, |mb| writer.write(mb)).map_err(|mb| {
            IntraError::VuiMacroblockTooLarge {
                index: mb.index,
                bits: mb.bits,
                limit: syntax::MAX_MB_BITS,
            }
        })?;
        let slice = writer.finish();
        // Apple parameter-set fixtures use nal_ref_idc=1. IDR is a reference
        // picture too; all syntax is written directly for the Apple SPS/PPS.
        let mut nal = headers::annexb_nal(0x25, &slice.rbsp);
        let vcl_bytes = nal.len() - 4; // Includes NAL header and prevention bytes.
        // H.264 7.4.2.10: 3*bins <= 32*VCL_bytes + 288*PicSizeInMbs.
        // 9.3.4.6 appends each cabac_zero_word as 00 00 03 in the escaped NAL.
        let minimum = (3 * slice.bins).saturating_sub(288 * mb_count).div_ceil(32);
        let words = minimum.saturating_sub(vcl_bytes).div_ceil(3);
        let padded = vcl_bytes + 3 * words;
        // E-79, with 8-bit 4:2:0 and max_bytes_per_pic_denom = 2.
        let limit = 192 * mb_count;
        if padded > limit {
            return Err(IntraError::VuiPictureTooLarge { actual: padded, limit });
        }
        if let Some(limit) = self.max_frame_bytes {
            if padded + 4 > limit {
                return Err(IntraError::EncodedFrameTooLarge { actual: padded + 4, limit });
            }
        }
        nal.reserve(3 * words);
        for _ in 0..words {
            nal.extend_from_slice(&[0, 0, 3]);
        }
        Ok(nal)
    }

    fn append_frame(&mut self, nal: &[u8], qp: u8, out: &mut BytesMut) {
        out.extend_from_slice(nal);
        self.idr_pic_id ^= 1;
        self.last_frame_qp = Some(qp);
    }
}

impl IntraEncoder {
    pub fn update_rgba(&mut self, rgba: &[u8], out: &mut BytesMut) -> Result<(), IntraError> {
        if rgba.len() != self.width * self.height * 4 {
            return Err(IntraError::InvalidInput("RGBA length does not match configuration"));
        }
        self.yuv.update(rgba)?;
        let [y, u, v] = self.yuv.yuv_slices();
        let (nal, qp) = self.encode_planes(y, u, v)?;
        self.append_frame(&nal, qp, out);
        Ok(())
    }

    pub fn get_headers(&mut self, out: &mut BytesMut) -> Result<(), IntraError> {
        out.extend_from_slice(&self.parameter_sets);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
