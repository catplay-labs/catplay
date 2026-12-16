#[cfg(feature = "aac_dec")]
use crate::codec::aac::AacDecoder;
#[cfg(any(feature = "aac_enc", feature = "aac_dec"))]
use crate::codec::aac::AacError;
#[cfg(feature = "alac")]
use crate::codec::alac::{AlacDecoder, AlacError};
#[cfg(feature = "opus_dec")]
use crate::codec::opus::OpusDecoder;
#[cfg(any(feature = "opus_enc", feature = "opus_dec"))]
use crate::codec::opus::OpusError;
use crate::{
    AudioCodec, AudioStreamBasicDescription,
    codec::{
        AudioDecoder, AudioDecoderFactory,
        pcm::{PcmDecoder, PcmError},
    },
};

pub struct AudioDecoderDispatch {
    codec: Dispatch,
}

#[derive(thiserror::Error, Clone, Debug)]
pub enum CodecDispatchError {
    #[error("{0}")]
    Native(#[from] super::NativeCodecError),
    #[error("backend {0:?} is unavailable for {1:?}")]
    BackendUnavailable(super::CodecBackend, AudioCodec),
    #[cfg(any(feature = "aac_enc", feature = "aac_dec"))]
    #[error("{0}")]
    Aac(#[from] AacError),
    #[cfg(feature = "alac")]
    #[error("{0}")]
    Alac(#[from] AlacError),
    #[cfg(any(feature = "opus_enc", feature = "opus_dec"))]
    #[error("{0}")]
    Opus(#[from] OpusError),
    #[error("{0}")]
    Pcm(#[from] PcmError),

    #[error("Unsupported codec for {0:?} -> {1:?}")]
    UnsupportedCodec(AudioCodec, AudioCodec),
}
enum Dispatch {
    #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
    Native(Box<dyn AudioDecoder<Error = super::NativeCodecError, Sample = i16>>),
    #[cfg(feature = "aac_dec")]
    Aac(AacDecoder),
    #[cfg(feature = "alac")]
    Alac(AlacDecoder),
    #[cfg(feature = "opus_dec")]
    Opus(OpusDecoder),
    Pcm(PcmDecoder),
}

impl AudioDecoder for Dispatch {
    type Error = CodecDispatchError;
    type Sample = i16;

    fn output_type(&self) -> AudioStreamBasicDescription {
        match self {
            #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
            Dispatch::Native(native) => native.output_type(),
            #[cfg(feature = "aac_dec")]
            Dispatch::Aac(dec) => dec.output_type(),
            #[cfg(feature = "alac")]
            Dispatch::Alac(dec) => dec.output_type(),
            #[cfg(feature = "opus_dec")]
            Dispatch::Opus(dec) => dec.output_type(),
            Dispatch::Pcm(dec) => dec.output_type(),
        }
    }

    fn decode(&mut self, data: &[u8], output: &mut [Self::Sample]) -> Result<(usize, usize), Self::Error> {
        match self {
            #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
            Dispatch::Native(native) => Ok(native.decode(data, output)?),
            #[cfg(feature = "aac_dec")]
            Dispatch::Aac(dec) => Ok(dec.decode(data, output)?),
            #[cfg(feature = "alac")]
            Dispatch::Alac(dec) => Ok(dec.decode(data, output)?),
            #[cfg(feature = "opus_dec")]
            Dispatch::Opus(dec) => Ok(dec.decode(data, output)?),
            Dispatch::Pcm(dec) => Ok(dec.decode(data, output)?),
        }
    }

    fn conceal_lost_packet(&mut self, output: &mut [Self::Sample]) -> Result<usize, Self::Error> {
        match self {
            #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
            Dispatch::Native(native) => Ok(native.conceal_lost_packet(output)?),
            #[cfg(feature = "aac_dec")]
            Dispatch::Aac(dec) => Ok(dec.conceal_lost_packet(output)?),
            #[cfg(feature = "alac")]
            Dispatch::Alac(dec) => Ok(dec.conceal_lost_packet(output)?),
            #[cfg(feature = "opus_dec")]
            Dispatch::Opus(dec) => Ok(dec.conceal_lost_packet(output)?),
            Dispatch::Pcm(dec) => Ok(dec.conceal_lost_packet(output)?),
        }
    }
}

impl AudioDecoderDispatch {
    /// Construct the requested backend without applying factory preferences or fallback.
    pub fn new_with_backend(
        asbd: AudioStreamBasicDescription,
        backend: super::CodecBackend,
        options: super::CodecOptions,
    ) -> Result<Self, CodecDispatchError> {
        if backend == super::CodecBackend::C || asbd.format == AudioCodec::LinearPcm {
            return Self::new_with_c(asbd);
        }
        #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
        {
            return Ok(Self {
                codec: Dispatch::Native(crate::codec::native::decoder(asbd, options)?),
            });
        }
        #[cfg(not(any(feature = "rust_aac_dec", feature = "rust_opus_dec")))]
        {
            let _ = options;
            Err(CodecDispatchError::BackendUnavailable(backend, asbd.format))
        }
    }

    fn new_with_c(asbd: AudioStreamBasicDescription) -> Result<Self, CodecDispatchError> {
        let codec = match asbd.format {
            AudioCodec::LinearPcm => Dispatch::Pcm(PcmDecoder::new(asbd)?),
            #[cfg(feature = "alac")]
            AudioCodec::AppleLossless => Dispatch::Alac(AlacDecoder::new(asbd)?),
            #[cfg(feature = "aac_dec")]
            AudioCodec::Mpeg4Aac | AudioCodec::Mpeg4AacEld => Dispatch::Aac(AacDecoder::new(asbd)?),
            #[cfg(feature = "opus_dec")]
            AudioCodec::Opus => Dispatch::Opus(OpusDecoder::new(asbd)?),
            #[cfg(not(all(feature = "aac_dec", feature = "opus_dec", feature = "alac")))]
            _ => return Err(CodecDispatchError::UnsupportedCodec(asbd.format, AudioCodec::LinearPcm)),
        };
        Ok(Self { codec })
    }

    /// Probe the exact configuration, including backend availability and codec limits.
    /// This performs codec construction and may allocate; retain a constructed codec on hot paths.
    pub fn supports_configuration(input: AudioStreamBasicDescription, backend: super::CodecBackend, options: super::CodecOptions) -> bool {
        Self::new_with_backend(input, backend, options).is_ok()
    }

    /// Coarse backend capability. Constructors additionally validate rate, channels and mode.
    pub fn has_runtime_support_with_backend(codec: AudioCodec, backend: super::CodecBackend) -> bool {
        Self::backends(codec).supports(backend)
    }

    pub fn has_runtime_support(codec: AudioCodec) -> bool {
        let backends = Self::backends(codec);
        backends.c || backends.rust
    }

    fn backends(codec: AudioCodec) -> super::Backends {
        match codec {
            AudioCodec::LinearPcm => super::Backends::PCM,
            AudioCodec::Mpeg4Aac | AudioCodec::Mpeg4AacEld => super::Backends {
                c: cfg!(feature = "aac_dec"),
                rust: cfg!(feature = "rust_aac_dec"),
                prefer_rust: cfg!(feature = "prefer_rust_aac_dec"),
            },
            AudioCodec::Opus => super::Backends {
                c: cfg!(feature = "opus_dec"),
                rust: cfg!(feature = "rust_opus_dec"),
                prefer_rust: cfg!(feature = "prefer_rust_opus_dec"),
            },
            AudioCodec::AppleLossless => super::Backends {
                c: cfg!(feature = "alac"),
                ..Default::default()
            },
        }
    }
}

impl AudioDecoderFactory for AudioDecoderDispatch {
    type Error = CodecDispatchError;

    fn new(asbd: AudioStreamBasicDescription) -> Result<Self, Self::Error> {
        Self::backends(asbd.format).create(|backend| Self::new_with_backend(asbd, backend, super::CodecOptions::default()))
    }
}

impl AudioDecoder for AudioDecoderDispatch {
    type Error = CodecDispatchError;
    type Sample = i16;

    fn output_type(&self) -> AudioStreamBasicDescription {
        self.codec.output_type()
    }

    fn conceal_lost_packet(&mut self, output: &mut [Self::Sample]) -> Result<usize, Self::Error> {
        self.codec.conceal_lost_packet(output)
    }

    fn decode(&mut self, data: &[u8], output: &mut [Self::Sample]) -> Result<(usize, usize), Self::Error> {
        self.codec.decode(data, output)
    }
}

#[test]
fn factory_selects_the_requested_backend_for_carplay_profiles() {
    use super::{CodecBackend, CodecOptions};
    let backend = |instance: AudioDecoderDispatch| match instance.codec {
        #[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
        Dispatch::Native(_) => CodecBackend::NativeRust,
        _ => CodecBackend::C,
    };
    for asbd in super::carplay_profiles() {
        let (c, rust, prefer_rust) = if asbd.format.is_aac() {
            (
                cfg!(feature = "aac_dec"),
                cfg!(feature = "rust_aac_dec"),
                cfg!(feature = "prefer_rust_aac_dec"),
            )
        } else {
            (
                cfg!(feature = "opus_dec"),
                cfg!(feature = "rust_opus_dec"),
                cfg!(feature = "prefer_rust_opus_dec"),
            )
        };
        let expected = if prefer_rust || (rust && !c) {
            Some(CodecBackend::NativeRust)
        } else {
            c.then_some(CodecBackend::C)
        };
        assert_eq!(AudioDecoderDispatch::new(asbd).map(backend).ok(), expected, "{asbd:?}");
        for (requested, enabled) in [(CodecBackend::C, c), (CodecBackend::NativeRust, rust)] {
            assert_eq!(
                AudioDecoderDispatch::has_runtime_support_with_backend(asbd.format, requested),
                enabled
            );
            let result = AudioDecoderDispatch::new_with_backend(asbd, requested, CodecOptions::default());
            assert_eq!(result.map(backend).ok(), enabled.then_some(requested), "{asbd:?}");
        }
    }
}
