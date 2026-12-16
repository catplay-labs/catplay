//! Allocation-free, fixed-point SILK speech coding primitives.
//!
//! These are native Rust ports of the corresponding functions in the pinned
//! Xiph.Org Opus reference. The decoder owns its streaming state, while callers
//! supply encoded input and PCM output.
mod decoder;
pub mod math;
pub mod nlsf;
pub mod resampler;
mod tables;
pub use decoder::{Decoder, SilkError};
mod encode_entropy;
mod encoder;
pub mod nsq;
pub use encoder::{Encoder, EncoderConfig, EncoderError};
mod concealment;

mod models;

mod prefix_bound;

pub mod control;
pub mod frame;
pub mod gains;
pub mod ltp;
pub mod noise_shape;
pub mod pitch;
pub mod pitch_analysis;
pub mod prediction;
pub mod predictor;
pub mod stream_encoder;
pub mod vad;
