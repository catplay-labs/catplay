#[cfg(feature = "aac_enc")]
use crate::codec::aac::AacEncoder;
#[cfg(feature = "opus_enc")]
use crate::codec::opus::OpusEncoder;
use crate::{
    AudioCodec, AudioStreamBasicDescription,
    codec::{AudioEncoder, AudioEncoderFactory, pcm::PcmEncoder, runtime::CodecDispatchError},
};

pub struct AudioEncoderDispatch {
    codec: Dispatch,
}

enum Dispatch {
    #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
    Native(Box<dyn AudioEncoder<Error = super::NativeCodecError, Sample = i16>>),
    #[cfg(feature = "aac_enc")]
    Aac(AacEncoder),
    #[cfg(feature = "opus_enc")]
    Opus(OpusEncoder),
    Pcm(PcmEncoder),
}

impl AudioEncoder for Dispatch {
    type Error = CodecDispatchError;
    type Sample = i16;

    fn output_type(&self) -> AudioStreamBasicDescription {
        match self {
            #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
            Dispatch::Native(native) => native.output_type(),
            #[cfg(feature = "aac_enc")]
            Dispatch::Aac(enc) => enc.output_type(),
            #[cfg(feature = "opus_enc")]
            Dispatch::Opus(dec) => dec.output_type(),
            Dispatch::Pcm(dec) => dec.output_type(),
        }
    }

    fn input_type(&self) -> AudioStreamBasicDescription {
        match self {
            #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
            Dispatch::Native(native) => native.input_type(),
            #[cfg(feature = "aac_enc")]
            Dispatch::Aac(enc) => enc.input_type(),
            #[cfg(feature = "opus_enc")]
            Dispatch::Opus(dec) => dec.input_type(),
            Dispatch::Pcm(dec) => dec.input_type(),
        }
    }

    fn encode(&mut self, samples: &[Self::Sample], output: &mut [u8]) -> Result<(usize, usize), Self::Error> {
        match self {
            #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
            Dispatch::Native(native) => Ok(native.encode(samples, output)?),
            #[cfg(feature = "aac_enc")]
            Dispatch::Aac(enc) => Ok(enc.encode(samples, output)?),
            #[cfg(feature = "opus_enc")]
            Dispatch::Opus(dec) => Ok(dec.encode(samples, output)?),
            Dispatch::Pcm(dec) => Ok(dec.encode(samples, output)?),
        }
    }
}

impl AudioEncoderDispatch {
    /// Construct the requested backend without applying factory preferences or fallback.
    pub fn new_with_backend(
        input: AudioStreamBasicDescription,
        output: AudioStreamBasicDescription,
        backend: super::CodecBackend,
        options: super::CodecOptions,
    ) -> Result<Self, CodecDispatchError> {
        if input.format != AudioCodec::LinearPcm {
            return Err(CodecDispatchError::UnsupportedCodec(input.format, output.format));
        }
        if output.format == AudioCodec::LinearPcm {
            return Ok(Self {
                codec: Dispatch::Pcm(PcmEncoder::new(input, output)?),
            });
        }
        if backend == super::CodecBackend::C {
            return Self::new_with_c_options(input, output, options);
        }
        #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
        {
            return Ok(Self {
                codec: Dispatch::Native(crate::codec::native::encoder(input, output, options)?),
            });
        }
        #[cfg(not(any(feature = "rust_aac_enc", feature = "rust_opus_enc")))]
        {
            let _ = options;
            Err(CodecDispatchError::BackendUnavailable(backend, output.format))
        }
    }

    fn new_with_c_options(
        input: AudioStreamBasicDescription,
        output: AudioStreamBasicDescription,
        options: super::CodecOptions,
    ) -> Result<Self, CodecDispatchError> {
        if options.opus_mode == super::OpusMode::Full {
            return Err(super::NativeCodecError::Configuration("Full Opus is a decoder mode").into());
        }
        match output.format {
            #[cfg(feature = "aac_enc")]
            AudioCodec::Mpeg4Aac | AudioCodec::Mpeg4AacEld => Ok(Self {
                codec: Dispatch::Aac(AacEncoder::new_with_bitrate(input, output, options.bitrate.unwrap_or(128_000))?),
            }),
            #[cfg(feature = "opus_enc")]
            AudioCodec::Opus => Ok(Self {
                codec: Dispatch::Opus(OpusEncoder::new_with_options(input, output, options)?),
            }),
            _ => Err(CodecDispatchError::UnsupportedCodec(input.format, output.format)),
        }
    }

    /// Probe the exact configuration, including backend availability and codec limits.
    /// This performs codec construction and may allocate; retain a constructed codec on hot paths.
    pub fn supports_configuration(
        input: AudioStreamBasicDescription,
        output: AudioStreamBasicDescription,
        backend: super::CodecBackend,
        options: super::CodecOptions,
    ) -> bool {
        Self::new_with_backend(input, output, backend, options).is_ok()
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
                c: cfg!(feature = "aac_enc"),
                rust: cfg!(feature = "rust_aac_enc"),
                prefer_rust: cfg!(feature = "prefer_rust_aac_enc"),
            },
            AudioCodec::Opus => super::Backends {
                c: cfg!(feature = "opus_enc"),
                rust: cfg!(feature = "rust_opus_enc"),
                prefer_rust: cfg!(feature = "prefer_rust_opus_enc"),
            },
            AudioCodec::AppleLossless => super::Backends::default(),
        }
    }
}

impl AudioEncoderFactory for AudioEncoderDispatch {
    type Error = CodecDispatchError;

    fn new(input: AudioStreamBasicDescription, output: AudioStreamBasicDescription) -> Result<Self, Self::Error> {
        Self::backends(output.format).create(|backend| Self::new_with_backend(input, output, backend, super::CodecOptions::default()))
    }
}

impl AudioEncoder for AudioEncoderDispatch {
    type Error = CodecDispatchError;
    type Sample = i16;

    fn input_type(&self) -> AudioStreamBasicDescription {
        self.codec.input_type()
    }

    fn output_type(&self) -> AudioStreamBasicDescription {
        self.codec.output_type()
    }

    fn encode(&mut self, samples: &[Self::Sample], output: &mut [u8]) -> Result<(usize, usize), Self::Error> {
        self.codec.encode(samples, output)
    }
}

#[test]
fn factory_selects_the_requested_backend_for_carplay_profiles() {
    use super::{CodecBackend, CodecOptions};
    let backend = |instance: AudioEncoderDispatch| match instance.codec {
        #[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
        Dispatch::Native(_) => CodecBackend::NativeRust,
        _ => CodecBackend::C,
    };
    for asbd in super::carplay_profiles() {
        let pcm = AudioStreamBasicDescription::fill_pcm(asbd.sample_rate, 16, 16, asbd.channels(), false);
        let (c, rust, prefer_rust) = if asbd.format.is_aac() {
            (
                cfg!(feature = "aac_enc"),
                cfg!(feature = "rust_aac_enc"),
                cfg!(feature = "prefer_rust_aac_enc"),
            )
        } else {
            (
                cfg!(feature = "opus_enc"),
                cfg!(feature = "rust_opus_enc"),
                cfg!(feature = "prefer_rust_opus_enc"),
            )
        };
        let expected = if prefer_rust || (rust && !c) {
            Some(CodecBackend::NativeRust)
        } else {
            c.then_some(CodecBackend::C)
        };
        assert_eq!(AudioEncoderDispatch::new(pcm, asbd).map(backend).ok(), expected, "{asbd:?}");
        for (requested, enabled) in [(CodecBackend::C, c), (CodecBackend::NativeRust, rust)] {
            assert_eq!(
                AudioEncoderDispatch::has_runtime_support_with_backend(asbd.format, requested),
                enabled
            );
            let result = AudioEncoderDispatch::new_with_backend(pcm, asbd, requested, CodecOptions::default());
            assert_eq!(result.map(backend).ok(), enabled.then_some(requested), "{asbd:?}");
        }
    }
}
