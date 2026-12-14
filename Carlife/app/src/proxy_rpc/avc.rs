//! Parameter-set handling from Carlife_on_box d9397d90, android-md/src/org/
//! carlife/hulab/AvcAccessUnits.java::addCsd/accept. CatPlay already supplies
//! Annex-B access units, so its NAL iterator is reused without another decoder.
use bytes::{Bytes, BytesMut};
use catplay_carplay::{
    rtsp_frame::{RtspError, RtspResult},
    video::AnnexBIter,
};

#[derive(Default)]
pub(crate) struct ParameterSets {
    sps: Bytes,
    pps: Bytes,
}

pub(crate) fn is_idr(bytes: &Bytes) -> RtspResult<bool> {
    for nal in AnnexBIter::annexb(bytes) {
        let nal = nal.map_err(|_| RtspError::ProtocolViolation("invalid H264 Annex-B AU"))?;
        if nal.data_size != 0 && bytes[nal.prefix_start + nal.prefix_len] & 31 == 5 {
            return Ok(true);
        }
    }
    Ok(false)
}

impl ParameterSets {
    pub fn configure(&mut self, headers: Bytes) -> RtspResult<()> {
        *self = Self::default();
        self.scan(&headers)?;
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err(RtspError::ProtocolViolation("H264 configuration lacks SPS/PPS"));
        }
        Ok(())
    }

    fn scan(&mut self, bytes: &Bytes) -> RtspResult<(bool, bool, bool, bool)> {
        let (mut vcl, mut idr, mut sps, mut pps) = (false, false, false, false);
        for nal in AnnexBIter::annexb(bytes) {
            let nal = nal.map_err(|_| RtspError::ProtocolViolation("invalid H264 Annex-B AU"))?;
            if nal.data_size == 0 {
                return Err(RtspError::ProtocolViolation("empty H264 NAL"));
            }
            let start = nal.prefix_start + nal.prefix_len;
            match bytes[start] & 31 {
                1 => vcl = true,
                5 => {
                    vcl = true;
                    idr = true;
                }
                7 => {
                    self.sps = Bytes::copy_from_slice(&bytes[nal.prefix_start..start + nal.data_size]);
                    sps = true;
                }
                8 => {
                    self.pps = Bytes::copy_from_slice(&bytes[nal.prefix_start..start + nal.data_size]);
                    pps = true;
                }
                _ => {}
            }
        }
        Ok((vcl, idr, sps, pps))
    }

    pub fn prepare(&mut self, bytes: Bytes) -> RtspResult<Option<Bytes>> {
        // TX checks the final payload size after any SPS/PPS prefix and recovers
        // by dropping the frame, rather than terminating the screen session.
        let (vcl, idr, has_sps, has_pps) = self.scan(&bytes)?;
        if !vcl {
            return Ok(None);
        }
        if !idr || (has_sps && has_pps) {
            return Ok(Some(bytes));
        }
        if self.sps.is_empty() || self.pps.is_empty() {
            return Err(RtspError::ProtocolViolation("H264 IDR lacks cached SPS/PPS"));
        }
        // Like AvcAccessUnits.accept, an incomplete in-band configuration gets
        // the complete pair in SPS/PPS order before the unchanged access unit.
        let sps = self.sps.as_ref();
        let pps = self.pps.as_ref();
        let length = sps.len() + pps.len() + bytes.len();
        let mut joined = BytesMut::with_capacity(length);
        joined.extend_from_slice(sps);
        joined.extend_from_slice(pps);
        joined.extend_from_slice(&bytes);
        Ok(Some(joined.freeze()))
    }
}

#[cfg(test)]
#[path = "../../tests/carlife_video.rs"]
mod tests;
