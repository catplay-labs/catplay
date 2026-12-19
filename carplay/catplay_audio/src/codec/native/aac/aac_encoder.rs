use super::config;
use crate::codec::native::{Asbd, AudioCodec, AudioEncoder, CodecOptions, Error, PendingPcm, codec_error};
use catplay_aac::encoder::{EncodeScratch, Encoder as CoreEncoder};

pub(in crate::codec::native) struct Encoder {
    core: Box<CoreEncoder>,
    scratch: Box<EncodeScratch>,
    pending: PendingPcm,
    input: Asbd,
    output: Asbd,
}

impl Encoder {
    pub(in crate::codec::native) fn new(input: Asbd, output: Asbd, options: CodecOptions) -> Result<Self, Error> {
        let cfg = config(output)?;
        let mut core = Box::<CoreEncoder>::new_uninit();
        let mut settings = catplay_aac::encoder::EncoderSettings::new(cfg, options.bitrate.unwrap_or(128000));
        // FDK defaults to AACENC_AFTERBURNER=0. Keep the existing 16 kHz
        // stereo passband and cap mono at the same limit as FDK. Its
        // nominal stereo cutoff rounds differently at band boundaries.
        if settings.bitrate == 128_000
            && matches!(
                (output.format, cfg.sample_rate, cfg.channels),
                (AudioCodec::Mpeg4Aac, 44_100 | 48_000, 2)
                    | (AudioCodec::Mpeg4AacEld, 16_000 | 24_000, 1)
                    | (AudioCodec::Mpeg4AacEld, 44_100 | 48_000, 1 | 2)
            )
        {
            settings.bandwidth_hz = (cfg.sample_rate / 2).min(16_000);
            settings.refine_quantizer = false;
        }
        CoreEncoder::init_in_place_with_settings(&mut core, settings).map_err(codec_error)?;
        let mut scratch = Box::<EncodeScratch>::new_uninit();
        EncodeScratch::init_in_place(&mut scratch);
        // SAFETY: successful in-place constructors initialized all fields.
        let (core, scratch) = unsafe { (core.assume_init(), scratch.assume_init()) };
        Ok(Self {
            core,
            scratch,
            pending: PendingPcm::new(cfg.samples_per_frame()),
            input,
            output,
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
            .encode(pcm, out, self.core.maximum_packet_bytes(), |frame, packet| {
                self.core
                    .encode(frame, packet, &mut self.scratch)
                    .map_err(|error| {
                        // Capacity and input length are already checked. A coding error
                        // can leave the analyzers ahead of the last committed packet.
                        self.core.reset();
                        codec_error(error)
                    })
            })
    }
}
