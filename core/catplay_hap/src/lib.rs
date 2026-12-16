#![cfg_attr(any(target_arch = "mips", target_arch = "mips64"), feature(asm_experimental_arch))]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod backend;
pub mod prefetch;
mod ring_util;
mod storage;
mod xor_cipher;

pub use backend::*;
pub(crate) use ring_util::*;
pub use sha::{sha1_salt, sha256_salt, sha512, sha512_parts};
pub use storage::*;

pub mod aes;
pub mod chacha;
pub mod sha;
pub mod srp;
