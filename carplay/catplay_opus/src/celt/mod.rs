//! Fixed-point CELT coding, spectral transforms and bit allocation.

pub mod bands;
pub mod codec;
pub mod energy;
pub mod entropy;
pub mod math;
pub mod rate;
pub mod tables;
pub mod transform;
pub mod vq;

// The ARM fixed-point profile truncates to Q16 before doubling. Use the
// same word-by-halfword operation as SILK in the runtime kernels.
#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
#[inline]
fn mul16_32_q16(a: i16, b: i32) -> i32 {
    crate::fixed::smulwb(b, i32::from(a))
}

#[cfg(all(target_arch = "arm", target_feature = "v5te"))]
#[inline]
fn mul16_32_q15(a: i16, b: i32) -> i32 {
    mul16_32_q16(a, b).wrapping_shl(1)
}

#[cfg(not(all(target_arch = "arm", target_feature = "v5te")))]
use crate::fixed::{mul16_32_q15, mul16_32_q16};
