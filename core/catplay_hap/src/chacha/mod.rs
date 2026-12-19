//! ChaCha20-Poly1305 for complete HomeKit frames and progressive streams.

mod asm;
mod fast;
mod fast_prefetch;
mod fused;
mod shared;

pub use asm::{FastChaCha20, FastPoly1305};
pub use fast::HomeKitCipherFast;
pub use fused::HomeKitCipherFused;
pub use shared::*;

#[cfg(not(feature = "chacha_fused"))]
pub type HomeKitCipher = HomeKitCipherFast;
#[cfg(feature = "chacha_fused")]
pub type HomeKitCipher = HomeKitCipherFused;
