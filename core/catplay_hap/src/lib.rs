#![cfg_attr(any(target_arch = "mips", target_arch = "mips64"), feature(asm_experimental_arch))]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod backend;
pub mod prefetch;
mod ring_sha512;
mod ring_util;
mod storage;
mod xor_cipher;

pub use backend::*;
pub(crate) use ring_sha512::*;
pub(crate) use ring_util::*;
pub use storage::*;

pub mod aes;
pub mod chacha;
pub mod srp;
