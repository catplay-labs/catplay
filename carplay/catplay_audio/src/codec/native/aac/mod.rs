use super::{Asbd, AudioCodec, Error, codec_error};
use catplay_aac::config::Config;

#[cfg(feature = "rust_aac_dec")]
mod aac_decoder;
#[cfg(feature = "rust_aac_enc")]
mod aac_encoder;

#[cfg(feature = "rust_aac_dec")]
pub(super) use aac_decoder::Decoder;
#[cfg(feature = "rust_aac_enc")]
pub(super) use aac_encoder::Encoder;

fn config(asbd: Asbd) -> Result<Config, Error> {
    if !(1..=2).contains(&asbd.channels_per_frame) {
        return Err(Error::Configuration("AAC mono/stereo only"));
    }
    let config = match asbd.format {
        AudioCodec::Mpeg4Aac if asbd.frames_per_packet == 1024 => Config::lc(asbd.sample_rate, asbd.channels_per_frame as u8),
        AudioCodec::Mpeg4AacEld if asbd.frames_per_packet == 480 => Config::eld(asbd.sample_rate, asbd.channels_per_frame as u8),
        _ => return Err(Error::Configuration("AAC LC1024/ELD480 only")),
    };
    config.validate().map_err(codec_error)
}
