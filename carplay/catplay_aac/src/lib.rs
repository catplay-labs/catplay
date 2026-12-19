#![cfg_attr(not(test), no_std)]
#![cfg_attr(target_arch = "mips", feature(asm_experimental_arch))]
#![deny(unsafe_op_in_unsafe_fn)]
//! Fixed-point AAC-LC and AAC-ELD for mono and stereo streams. Each call to
//! [`encoder::Encoder::encode`] or [`decoder::Decoder::decode`] processes one
//! raw access unit. Stereo PCM samples are interleaved. The [`transport`]
//! module handles AudioSpecificConfig, ADTS and LATM/LOAS framing.
//!
//! # Allocation contract
//!
//! The codec uses `core` and caller-owned storage. Each stream needs its own
//! encoder or decoder. Independent streams can take turns using the same
//! [`encoder::EncodeScratch`] or [`decoder::DecoderScratch`]. On small stacks,
//! use the in-place constructors to initialize preallocated storage.
//! Tests may use `std` and heap-backed data.

pub mod bitreader;
pub mod bitwriter;
pub mod channel_writer;
pub mod config;
pub mod decoder;
pub mod decoder_tables;
pub mod encoder;
mod encoder_tables;
pub mod fixed;
pub mod huffman;
pub mod math;
pub mod psy;
mod quant_tables;
pub mod quantize;
pub mod scalefactors;
pub mod sections;
pub mod tns_encoder;
pub mod transform;
mod transform_tables;
pub mod transport;
