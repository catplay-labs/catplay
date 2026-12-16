use super::runtime::{CodecOptions, NativeCodecError as Error};
#[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
use crate::codec::AudioDecoder;
use crate::{AudioCodec, AudioStreamBasicDescription as Asbd};
#[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
use crate::{AudioFormatFlags, codec::AudioEncoder};

#[cfg(any(feature = "rust_aac_enc", feature = "rust_aac_dec"))]
mod aac;
#[cfg(any(feature = "rust_opus_enc", feature = "rust_opus_dec"))]
mod opus;

#[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
pub(super) fn encoder(
    input: Asbd,
    output: Asbd,
    options: CodecOptions,
) -> Result<Box<dyn AudioEncoder<Sample = i16, Error = Error>>, Error> {
    validate_pcm(input, output)?;
    match output.format {
        #[cfg(feature = "rust_aac_enc")]
        AudioCodec::Mpeg4Aac | AudioCodec::Mpeg4AacEld => Ok(Box::new(aac::Encoder::new(input, output, options)?)),
        #[cfg(feature = "rust_opus_enc")]
        AudioCodec::Opus => Ok(Box::new(opus::Encoder::new(input, output, options)?)),
        _ => Err(Error::Configuration("encoder backend not enabled for codec")),
    }
}

#[cfg(any(feature = "rust_aac_dec", feature = "rust_opus_dec"))]
pub(super) fn decoder(input: Asbd, options: CodecOptions) -> Result<Box<dyn AudioDecoder<Sample = i16, Error = Error>>, Error> {
    #[cfg(not(feature = "rust_opus_dec"))]
    let _ = options;
    match input.format {
        #[cfg(feature = "rust_aac_dec")]
        AudioCodec::Mpeg4Aac | AudioCodec::Mpeg4AacEld => Ok(Box::new(aac::Decoder::new(input)?)),
        #[cfg(feature = "rust_opus_dec")]
        AudioCodec::Opus => Ok(Box::new(opus::Decoder::new(input, options)?)),
        _ => Err(Error::Configuration("decoder backend not enabled for codec")),
    }
}

#[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
fn validate_pcm(input: Asbd, output: Asbd) -> Result<(), Error> {
    let good = Asbd::fill_pcm(input.sample_rate, 16, 16, input.channels_per_frame as u8, false);
    if input.format != AudioCodec::LinearPcm
        || input.bits_per_channel != 16
        || input.format_flags != good.format_flags
        || input.bytes_per_frame != good.bytes_per_frame
        || input.bytes_per_packet != good.bytes_per_packet
        || input.frames_per_packet != 1
        || input.sample_rate != output.sample_rate
        || input.channels_per_frame != output.channels_per_frame
        || !(1..=2).contains(&input.channels_per_frame)
        || input
            .format_flags
            .contains(AudioFormatFlags::IS_NON_INTERLEAVED)
    {
        return Err(Error::Configuration("expected matching interleaved native PCM16"));
    }
    Ok(())
}

fn codec_error(e: impl std::fmt::Debug) -> Error {
    Error::Codec(format!("{e:?}"))
}

#[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
/// One access unit per call; never concatenates independently framed packets.
struct PendingPcm {
    samples: Vec<i16>,
    frame: usize,
}

#[cfg(any(feature = "rust_aac_enc", feature = "rust_opus_enc"))]
impl PendingPcm {
    fn new(frame: usize) -> Self {
        Self {
            samples: Vec::with_capacity(frame),
            frame,
        }
    }

    /// Buffer partial input. On failure retain only samples accepted by earlier calls.
    fn encode(
        &mut self,
        pcm: &[i16],
        out: &mut [u8],
        packet_bytes: usize,
        encode_frame: impl FnOnce(&[i16], &mut [u8]) -> Result<usize, Error>,
    ) -> Result<(usize, usize), Error> {
        let old = self.samples.len();
        let needed = self.frame - old;
        if pcm.len() < needed {
            self.samples.extend_from_slice(pcm);
            return Ok((0, pcm.len()));
        }
        if out.len() < packet_bytes {
            return Err(Error::OutputTooSmall);
        }

        // A whole frame is already contiguous. Borrow it without staging a copy.
        if old == 0 {
            return encode_frame(&pcm[..needed], out).map(|bytes| (bytes, needed));
        }
        self.samples.extend_from_slice(&pcm[..needed]);
        let result = encode_frame(&self.samples, out);
        self.samples.truncate(if result.is_ok() { 0 } else { old });
        result.map(|bytes| (bytes, needed))
    }
}

#[cfg(all(test, any(feature = "rust_aac_enc", feature = "rust_opus_enc")))]
mod tests {
    use super::{Error, PendingPcm};

    #[test]
    fn complete_frame_borrows_input_and_leaves_next_frame_to_caller() {
        let mut pending = PendingPcm::new(4);
        let input = [1, 2, 3, 4, 5];
        let result = pending.encode(&input, &mut [0; 8], 8, |frame, _| {
            assert!(std::ptr::eq(frame, &input[..4]));
            Ok(8)
        });
        assert_eq!(result.unwrap(), (8, 4));
        assert!(pending.samples.is_empty());
    }

    #[test]
    fn coding_error_retains_only_previously_consumed_pcm() {
        let mut pending = PendingPcm::new(4);
        let result = pending.encode(&[1, 2], &mut [], 8, |_, _| unreachable!());
        assert_eq!(result.unwrap(), (0, 2));
        let result = pending.encode(&[3, 4], &mut [0; 8], 8, |_, _| Err(Error::Codec("test".into())));
        assert!(matches!(result, Err(Error::Codec(_))));
        let result = pending.encode(&[5, 6, 7], &mut [0; 8], 8, |frame, _| {
            assert_eq!(frame, [1, 2, 5, 6]);
            Ok(8)
        });
        assert_eq!(result.unwrap(), (8, 2));
        assert!(pending.samples.is_empty());
    }
}
