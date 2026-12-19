#![cfg_attr(not(test), no_std)]
#![deny(unsafe_op_in_unsafe_fn)]
//! Allocation-free, native fixed-point Opus for mono audio.
//!
//! [`opus_decoder::Decoder`] decodes SILK, hybrid and CELT packets to PCM at
//! 8, 12, 16, 24 or 48 kHz. The default output rate is 24 kHz.
//! [`voice::Encoder`] codes wideband SILK speech at a constant bitrate from
//! 16, 24 or 48 kHz PCM. [`celt::codec::MonoEncoder`] encodes CELT frames.
//! See the individual modules for framing, DSP operations and profile limits.
//!
//! # Allocation contract
//!
//! Non-test builds use `core` and caller-owned storage only: no `std`, no
//! `alloc`, no global allocator and no dependencies that allocate. Unit tests
//! may use `std` and heap-backed test data. Rust has no `#![no_alloc]` attribute;
//! allocation freedom is checked separately from the `no_std` crate attribute.

pub mod celt;
pub mod dsp;
pub mod fixed;
pub mod opus_decoder;
pub mod packet;
pub mod packet_builder;
pub mod range;
pub mod range_encoder;
pub mod silk;
pub mod voice;
pub mod voice_encoder;
