use alloc::string::String;
use core::fmt;

/// Error returned by the local plist value and compatibility APIs.
#[derive(Debug)]
pub struct Error {
    message: String,
}

impl Error {
    pub fn message(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for Error {}
