//! Bounded mono/stereo AAC-LC and AAC-ELD configuration.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Lc,
    Eld,
}
impl Profile {
    pub const fn audio_object_type(self) -> u8 {
        match self {
            Self::Lc => 2,
            Self::Eld => 39,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    UnsupportedSampleRate,
    UnsupportedChannels,
    UnsupportedFrameLength,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Config {
    pub profile: Profile,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_length: usize,
}
impl Config {
    pub const fn lc(sample_rate: u32, channels: u8) -> Self {
        Self {
            profile: Profile::Lc,
            sample_rate,
            channels,
            frame_length: 1024,
        }
    }
    pub const fn eld(sample_rate: u32, channels: u8) -> Self {
        Self {
            profile: Profile::Eld,
            sample_rate,
            channels,
            frame_length: 480,
        }
    }
    pub fn validate(self) -> Result<Self, ConfigError> {
        if ![8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000].contains(&self.sample_rate) {
            return Err(ConfigError::UnsupportedSampleRate);
        }
        if !(1..=2).contains(&self.channels) {
            return Err(ConfigError::UnsupportedChannels);
        }
        if !match self.profile {
            Profile::Lc => [960, 1024].contains(&self.frame_length),
            Profile::Eld => [480, 512].contains(&self.frame_length),
        } {
            return Err(ConfigError::UnsupportedFrameLength);
        }
        Ok(self)
    }
    pub fn sampling_frequency_index(self) -> Result<u8, ConfigError> {
        [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000]
            .iter()
            .position(|&rate| rate == self.sample_rate)
            .map(|index| index as u8)
            .ok_or(ConfigError::UnsupportedSampleRate)
    }
    pub const fn samples_per_frame(self) -> usize {
        self.frame_length * self.channels as usize
    }
}
