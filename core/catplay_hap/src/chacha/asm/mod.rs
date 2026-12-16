//! Compile-time-selected cryptographic backends.
pub(super) mod chacha;
pub(crate) mod fused;
pub(super) mod poly;

pub use chacha::FastChaCha20;
pub use poly::FastPoly1305;
