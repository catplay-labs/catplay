mod audio_decoder_dispatch;
mod audio_encoder_dispatch;

pub use audio_decoder_dispatch::*;
pub use audio_encoder_dispatch::*;

/// Explicit backend selection bypasses the factory's per-codec preferences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CodecBackend {
    #[default]
    C,
    NativeRust,
}

/// Availability and factory preference for a single codec and direction.
#[derive(Default)]
struct Backends {
    c: bool,
    rust: bool,
    prefer_rust: bool,
}

impl Backends {
    // Both explicit backends share the PCM implementation.
    const PCM: Self = Self {
        c: true,
        rust: true,
        prefer_rust: false,
    };

    fn supports(&self, backend: CodecBackend) -> bool {
        match backend {
            CodecBackend::C => self.c,
            CodecBackend::NativeRust => self.rust,
        }
    }

    fn create<T>(&self, build: impl Fn(CodecBackend) -> Result<T, CodecDispatchError>) -> Result<T, CodecDispatchError> {
        if self.rust && (self.prefer_rust || !self.c) {
            match build(CodecBackend::NativeRust) {
                // Rust supports a subset of configurations, e.g. mono Opus.
                // Only fall back at construction, before any stream state exists.
                Err(err) if self.c => log::debug!("Rust codec initialization failed, trying C: {err}"),
                result => return result,
            }
        }
        build(CodecBackend::C)
    }
}

/// The supplied Rust Opus port has separate voice, CELT and full-decoder APIs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpusMode {
    #[default]
    Auto,
    Voice,
    Celt,
    Full,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CodecOptions {
    /// None preserves the backend's normal default.
    pub bitrate: Option<u32>,
    pub complexity: Option<u8>,
    pub opus_mode: OpusMode,
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum NativeCodecError {
    #[error("unsupported native codec configuration: {0}")]
    Configuration(&'static str),
    #[error("native codec output buffer too small")]
    OutputTooSmall,
    #[error("native codec: {0}")]
    Codec(String),
}

#[cfg(test)]
fn carplay_profiles() -> [crate::AudioStreamBasicDescription; 11] {
    use crate::AudioStreamBasicDescription as Asbd;
    [
        Asbd::fill_aac_lc(44100, 2),
        Asbd::fill_aac_lc(48000, 2),
        Asbd::fill_aac_eld(16000, 1),
        Asbd::fill_aac_eld(24000, 1),
        Asbd::fill_aac_eld(44100, 1),
        Asbd::fill_aac_eld(44100, 2),
        Asbd::fill_aac_eld(48000, 1),
        Asbd::fill_aac_eld(48000, 2),
        Asbd::fill_opus(16000, 1),
        Asbd::fill_opus(24000, 1),
        Asbd::fill_opus(48000, 1),
    ]
}
