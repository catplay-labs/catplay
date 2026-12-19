mod audio_decoder;
mod audio_encoder;

pub use audio_decoder::*;
pub use audio_encoder::*;

#[cfg(any(feature = "aac_enc", feature = "aac_dec"))]
pub mod aac;
#[cfg(feature = "alac")]
pub mod alac;
#[cfg(any(feature = "opus_enc", feature = "opus_dec"))]
pub mod opus;
pub mod pcm;

pub mod runtime;

#[cfg(any(
    feature = "rust_aac_enc",
    feature = "rust_aac_dec",
    feature = "rust_opus_enc",
    feature = "rust_opus_dec"
))]
mod native;
