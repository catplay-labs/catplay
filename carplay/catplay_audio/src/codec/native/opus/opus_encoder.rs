use super::validate;
use crate::codec::{
    native::{Asbd, AudioEncoder, CodecOptions, Error, PendingPcm, codec_error},
    runtime::OpusMode,
};
use catplay_opus::{
    celt::codec::{CodecScratch, MonoEncoder},
    voice,
};

enum EncodeCore {
    Voice(Box<voice::Encoder>, Box<voice::EncodeScratch>),
    Celt(Box<MonoEncoder>, Box<CodecScratch>),
}

pub(in crate::codec::native) struct Encoder {
    core: EncodeCore,
    pending: PendingPcm,
    input: Asbd,
    output: Asbd,
    packet_bytes: usize,
}

impl Encoder {
    pub(in crate::codec::native) fn new(input: Asbd, output: Asbd, options: CodecOptions) -> Result<Self, Error> {
        validate(output)?;
        let bitrate = options.bitrate.unwrap_or(32000);
        let core = match options.opus_mode {
            OpusMode::Auto | OpusMode::Voice => {
                let mut enc = Box::<voice::Encoder>::new_uninit();
                voice::Encoder::init_in_place(
                    &mut enc,
                    voice::Config {
                        sample_rate: output.sample_rate,
                        bitrate,
                        complexity: options.complexity.unwrap_or(0),
                    },
                )
                .map_err(codec_error)?;
                let mut scratch = Box::<voice::EncodeScratch>::new_uninit();
                voice::EncodeScratch::init_in_place(&mut scratch);
                // SAFETY: in-place constructors initialized all fields.
                unsafe { EncodeCore::Voice(enc.assume_init(), scratch.assume_init()) }
            }
            OpusMode::Celt => {
                if !(1200..=510400).contains(&bitrate) {
                    return Err(Error::Configuration("CELT packet budget outside 3..1276 bytes"));
                }
                let mut enc = Box::<MonoEncoder>::new_uninit();
                MonoEncoder::init_in_place(&mut enc, output.sample_rate).map_err(codec_error)?;
                let mut scratch = Box::<CodecScratch>::new_uninit();
                CodecScratch::init_in_place(&mut scratch);
                // SAFETY: in-place constructors initialized all fields.
                unsafe { EncodeCore::Celt(enc.assume_init(), scratch.assume_init()) }
            }
            OpusMode::Full => return Err(Error::Configuration("Full Opus is a decoder mode")),
        };
        let packet_bytes = match &core {
            EncodeCore::Voice(enc, _) => enc.maximum_packet_bytes(20).map_err(codec_error)?,
            EncodeCore::Celt(..) => bitrate as usize / 400,
        };
        Ok(Self {
            core,
            pending: PendingPcm::new(output.sample_rate as usize / 50),
            input,
            output,
            packet_bytes,
        })
    }
}

impl AudioEncoder for Encoder {
    type Error = Error;
    type Sample = i16;
    fn input_type(&self) -> Asbd {
        self.input
    }
    fn output_type(&self) -> Asbd {
        self.output
    }
    fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<(usize, usize), Error> {
        self.pending
            .encode(pcm, out, self.packet_bytes, |frame, packet| match &mut self.core {
                EncodeCore::Voice(enc, scratch) => enc.encode(frame, packet, scratch).map_err(codec_error),
                EncodeCore::Celt(enc, scratch) => enc
                    .encode(frame, &mut packet[..self.packet_bytes], scratch)
                    .map_err(codec_error),
            })
    }
}
