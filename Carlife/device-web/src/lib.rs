pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub use lycarplay_config::config;
pub mod diagnostics;
pub mod web;
