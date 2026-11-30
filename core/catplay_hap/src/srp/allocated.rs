//! Allocating conveniences kept separate from the SRP traits and pure Rust backend.

#[cfg(all(
    not(any(
        target_arch = "mips",
        target_arch = "riscv32",
        all(target_arch = "arm", not(target_feature = "neon"))
    )),
    not(feature = "openssl")
))]
use super::srp_crate as backend;
#[cfg(all(
    not(any(
        target_arch = "mips",
        target_arch = "riscv32",
        all(target_arch = "arm", not(target_feature = "neon"))
    )),
    feature = "openssl"
))]
use super::srp_openssl as backend;
#[cfg(any(
    target_arch = "mips",
    target_arch = "riscv32",
    all(target_arch = "arm", not(target_feature = "neon"))
))]
use super::srp_rust as backend;
use super::{Client, Server, SmallVec};
use alloc::{boxed::Box, vec::Vec};

impl<const N: usize> From<SmallVec<N>> for Vec<u8> {
    fn from(bytes: SmallVec<N>) -> Self {
        bytes.as_ref().to_vec()
    }
}

/// Selects pure Rust on MIPS, RISC-V 32 and ARM without NEON; otherwise
/// prefers OpenSSL when enabled and falls back to the srp crate.
pub fn new_client() -> Box<dyn Client> {
    Box::new(backend::Client::new())
}

/// Uses the same backend selection as `new_client`.
pub fn new_server() -> Box<dyn Server> {
    Box::new(backend::Server::new())
}
