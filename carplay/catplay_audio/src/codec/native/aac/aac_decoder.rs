use super::config;
use crate::codec::native::{Asbd, AudioDecoder, Error, codec_error};
use catplay_aac::decoder::{DecodeError, Decoder as CoreDecoder, DecoderScratch};

pub(in crate::codec::native) struct Decoder {
    core: Box<CoreDecoder>,
    scratch: Box<DecoderScratch>,
    output: Asbd,
}

impl Decoder {
    pub(in crate::codec::native) fn new(input: Asbd) -> Result<Self, Error> {
        let cfg = config(input)?;
        let mut core = Box::<CoreDecoder>::new_uninit();
        CoreDecoder::init_in_place(&mut core, cfg).map_err(codec_error)?;
        let mut scratch = Box::<DecoderScratch>::new_uninit();
        DecoderScratch::init_in_place(&mut scratch);
        // SAFETY: successful in-place constructors initialized all fields.
        let (core, scratch) = unsafe { (core.assume_init(), scratch.assume_init()) };
        Ok(Self {
            core,
            scratch,
            output: Asbd::fill_pcm(input.sample_rate, 16, 16, input.channels_per_frame as u8, false),
        })
    }
}

impl AudioDecoder for Decoder {
    type Error = Error;
    type Sample = i16;
    fn output_type(&self) -> Asbd {
        self.output
    }
    fn decode(&mut self, packet: &[u8], out: &mut [i16]) -> Result<(usize, usize), Error> {
        let n = self
            .core
            .decode(packet, out, &mut self.scratch)
            .map_err(|error| match error {
                DecodeError::BufferTooSmall => Error::OutputTooSmall,
                other => codec_error(other),
            })?;
        // The core aligns to a byte at the end of one access unit. Another
        // AAC-LC frame can follow it in the same input buffer.
        Ok((n, self.core.last_frame_info().consumed_bits / 8))
    }
}
