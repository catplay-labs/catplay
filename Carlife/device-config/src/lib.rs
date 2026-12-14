pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub mod config;
pub mod storage;
pub use config::*;
