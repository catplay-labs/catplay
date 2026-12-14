pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
mod audio;
mod carlife_output;
mod diagnostics;
mod prod_gadget;
mod projection_led;
mod proxy_rpc;
mod ui;
pub use diagnostics::monitor;
pub use ui::connection as connection_ui;
pub(crate) use ui::pairing;

pub use lycarplay_config::{config, storage};
pub use lycarplay_web::web;
pub use prod_gadget::*;
pub const WIDTH: u16 = 1280;
pub const HEIGHT: u16 = 720;
pub const DISPLAY_UUID: &str = "fa95ea30-f134-4f39-a9dd-ec9a3c496ac1";
pub const TOUCH_UUID: &str = "fa95ea30-f134-4f39-a9dd-ec9a3c496ac2";
#[cfg(test)]
#[path = "../tests/mfi_auth_setup.rs"]
mod mfi_auth_setup_tests;

#[cfg(test)]
#[path = "../tests/support.rs"]
mod test_support;
