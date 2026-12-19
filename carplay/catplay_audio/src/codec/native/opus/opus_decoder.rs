use super::validate;
use crate::codec::{
    native::{Asbd, AudioDecoder, CodecOptions, Error, codec_error},
    runtime::OpusMode,
};
use catplay_opus::{
    celt::codec::{CodecError, CodecScratch, MonoDecoder},
    opus_decoder::{DecodeError, Decoder as FullOpusDecoder, DecoderScratch},
    packet::{Bandwidth, Toc},
};

enum DecodeCore {
    Full(Box<FullOpusDecoder>, Box<DecoderScratch>),
    Celt(Box<MonoDecoder>, Box<CodecScratch>),
}

pub(in crate::codec::native) struct Decoder {
    core: DecodeCore,
    output: Asbd,
    last_lm: u8,
    last_samples: usize,
    last_end: usize,
}

impl Decoder {
    pub(in crate::codec::native) fn new(input: Asbd, options: CodecOptions) -> Result<Self, Error> {
        validate(input)?;
        let core = match options.opus_mode {
            OpusMode::Celt => {
                let mut dec = Box::<MonoDecoder>::new_uninit();
                MonoDecoder::init_in_place(&mut dec, input.sample_rate).map_err(codec_error)?;
                let mut scratch = Box::<CodecScratch>::new_uninit();
                CodecScratch::init_in_place(&mut scratch);
                // SAFETY: in-place constructors initialized all fields.
                unsafe { DecodeCore::Celt(dec.assume_init(), scratch.assume_init()) }
            }
            _ => {
                let mut dec = Box::<FullOpusDecoder>::new_uninit();
                FullOpusDecoder::init_in_place_with_sample_rate(&mut dec, input.sample_rate).map_err(codec_error)?;
                let mut scratch = Box::<DecoderScratch>::new_uninit();
                DecoderScratch::init_in_place(&mut scratch);
                // SAFETY: in-place constructors initialized all fields.
                unsafe { DecodeCore::Full(dec.assume_init(), scratch.assume_init()) }
            }
        };
        let last_end = match input.sample_rate {
            8000 => 13,
            12000 | 16000 => 17,
            24000 => 19,
            _ => 21,
        };
        Ok(Self {
            core,
            output: Asbd::fill_pcm(input.sample_rate, 16, 16, 1, false),
            last_lm: 3,
            last_samples: input.sample_rate as usize / 50,
            last_end,
        })
    }
}

impl AudioDecoder for Decoder {
    type Error = Error;
    type Sample = i16;
    fn output_type(&self) -> Asbd {
        self.output
    }
    fn decode(&mut self, data: &[u8], out: &mut [i16]) -> Result<(usize, usize), Error> {
        let n = match &mut self.core {
            DecodeCore::Full(dec, scratch) => dec
                .decode(data, out, scratch)
                .map_err(|error| match error {
                    DecodeError::OutputTooSmall => Error::OutputTooSmall,
                    other => codec_error(other),
                })?,
            DecodeCore::Celt(dec, scratch) => {
                let n = dec
                    .decode(data, out, scratch)
                    .map_err(|error| match error {
                        CodecError::BufferTooSmall => Error::OutputTooSmall,
                        other => codec_error(other),
                    })?;
                // Successful decode already validated the packet, including its TOC.
                let toc = Toc::new(data[0]);
                self.last_lm = (toc.byte() >> 3) & 3;
                self.last_end = match toc.bandwidth() {
                    Bandwidth::Narrowband => 13,
                    Bandwidth::Wideband => 17,
                    Bandwidth::Superwideband => 19,
                    Bandwidth::Fullband => 21,
                    _ => return Err(Error::Configuration("CELT bandwidth")),
                };
                n
            }
        };
        self.last_samples = n;
        Ok((n, data.len()))
    }
    fn conceal_lost_packet(&mut self, out: &mut [i16]) -> Result<usize, Error> {
        if out.len() < self.last_samples {
            return Err(Error::OutputTooSmall);
        }
        match &mut self.core {
            DecodeCore::Full(dec, scratch) => dec
                .conceal(self.last_samples, out, scratch)
                .map_err(codec_error),
            DecodeCore::Celt(dec, scratch) => {
                let frame = (120usize << self.last_lm) * self.output.sample_rate as usize / 48000;
                let mut total = 0;
                for pcm in out[..self.last_samples].chunks_exact_mut(frame) {
                    total += dec
                        .conceal(self.last_lm, 0, self.last_end, false, pcm, scratch)
                        .map_err(codec_error)?;
                }
                Ok(total)
            }
        }
    }
}
