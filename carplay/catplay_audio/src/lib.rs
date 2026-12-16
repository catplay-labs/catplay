#![cfg_attr(all(target_arch = "arm", target_feature = "neon"), feature(stdarch_arm_neon_intrinsics))]
#![cfg_attr(target_arch = "mips", feature(asm_experimental_arch))]

mod asbd;

pub use asbd::*;
pub use catplay_ring::Zeroable;

pub mod codec;
