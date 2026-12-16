//! JPEG decoding for CatPlay's controlled UI assets. No encoder or C codec.
#![cfg_attr(
    all(target_arch = "arm", target_feature = "neon"),
    feature(stdarch_arm_neon_intrinsics, arm_target_feature)
)]

mod entropy;
mod idct;
mod parser;
mod pixels;
mod storage;

use std::fmt;

#[derive(Debug)]
pub enum DecodeError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Limit,
}

impl DecodeError {
    #[cold]
    fn invalid(reason: &'static str) -> Self {
        Self::Invalid(reason)
    }

    #[cold]
    fn unsupported(reason: &'static str) -> Self {
        Self::Unsupported(reason)
    }

    #[cold]
    fn limit() -> Self {
        Self::Limit
    }

    // Mark propagation across non-inlined Result boundaries as unlikely too.
    #[cold]
    fn propagate(self) -> Self {
        self
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) => write!(f, "invalid JPEG: {s}"),
            Self::Unsupported(s) => write!(f, "unsupported JPEG: {s}"),
            Self::Limit => f.write_str("JPEG size/allocation limit exceeded"),
        }
    }
}
impl std::error::Error for DecodeError {}
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
pub(crate) fn check_size(w: usize, h: usize) -> Result<(), DecodeError> {
    if w == 0 || h == 0 {
        return Err(DecodeError::invalid("zero dimensions"));
    }
    if w > 16384 || h > 16384 || w.checked_mul(h).is_none_or(|n| n > 16 * 1024 * 1024) {
        return Err(DecodeError::limit());
    }
    Ok(())
}
pub(crate) fn zeros(n: usize) -> Result<Vec<u8>, DecodeError> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| DecodeError::limit())?;
    v.resize(n, 0);
    Ok(v)
}

/// Decode an 8-bit baseline JPEG to tightly packed, opaque RGBA8.
/// Supports grayscale and YCbCr with 4:2:0 or 4:4:4 sampling.
pub fn decode_baseline_rgba(data: &[u8]) -> Result<Image, DecodeError> {
    let header = parser::parse(data).map_err(DecodeError::propagate)?;
    let pixels = pixels::render(&header, data).map_err(DecodeError::propagate)?;
    Ok(Image {
        width: header.width,
        height: header.height,
        pixels,
    })
}

pub use decode_baseline_rgba as decode_rgba;

#[cfg(test)]
mod allocation_tests {
    use super::*;
    #[test]
    fn fallible_buffers_are_initialized_and_reject_unrepresentable_sizes() {
        for n in [0, 1, 7, 256, 1024 * 1024] {
            let mut data = zeros(n).unwrap();
            assert_eq!(data.len(), n);
            assert!(data.iter().all(|&b| b == 0));
            data.fill(255);
        }
        assert!(matches!(zeros(usize::MAX), Err(DecodeError::Limit)));
    }
}
