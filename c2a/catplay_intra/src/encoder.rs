use bytes::BytesMut;
use catplay_encoder::{EncodeOptions, Frame, H264Encoder};

use crate::{IntraEncoder, IntraError};

impl H264Encoder for IntraEncoder {
    type Error = IntraError;

    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn encode(&mut self, frame: Frame<'_>, _options: EncodeOptions, out: &mut BytesMut) -> Result<(), IntraError> {
        if frame.dimensions() != self.dimensions() {
            return Err(IntraError::InvalidInput("frame dimensions do not match configuration"));
        }
        let (nal, qp) = if let Some([y, u, v]) = frame.packed_i420() {
            self.encode_planes(y, u, v)?
        } else {
            frame.copy_to_i420(&mut self.yuv, &mut self.rgba_scratch)?;
            let [y, u, v] = self.yuv.yuv_slices();
            self.encode_planes(y, u, v)?
        };
        // Every intra picture is an IDR. Commit headers and picture together,
        // after successful conversion/encoding, without advancing state on error.
        out.extend_from_slice(&self.parameter_sets);
        self.append_frame(&nal, qp, out);
        Ok(())
    }
}
