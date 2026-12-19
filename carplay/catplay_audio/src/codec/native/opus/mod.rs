use super::{Asbd, Error};

#[cfg(feature = "rust_opus_dec")]
mod opus_decoder;
#[cfg(feature = "rust_opus_enc")]
mod opus_encoder;

#[cfg(feature = "rust_opus_dec")]
pub(super) use opus_decoder::Decoder;
#[cfg(feature = "rust_opus_enc")]
pub(super) use opus_encoder::Encoder;

fn validate(asbd: Asbd) -> Result<(), Error> {
    if asbd.channels_per_frame != 1
        || ![8000, 12000, 16000, 24000, 48000].contains(&asbd.sample_rate)
        || asbd.frames_per_packet != asbd.sample_rate / 50
    {
        return Err(Error::Configuration("native Opus requires supported mono rate and 20ms ASBD"));
    }
    Ok(())
}
