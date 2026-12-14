#![recursion_limit = "256"]

mod config;
#[cfg(feature = "output-carplay")]
mod cp_output_manager;
mod homekit_manager;
mod main_init;
mod mfi_manager;
#[cfg(feature = "output-carplay")]
mod prod_gadget;
#[cfg(feature = "output-carplay")]
pub mod proxy;
mod ui;

#[cfg(feature = "output-carplay")]
pub mod audiov2;

pub use config::*;
#[cfg(feature = "output-carplay")]
pub use cp_output_manager::*;
pub use homekit_manager::*;
pub use main_init::*;
pub use mfi_manager::*;
#[cfg(feature = "output-carplay")]
pub use prod_gadget::*;

#[cfg(feature = "output-carplay")]
pub mod proxy_rpc;
