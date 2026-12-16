//! Mono/stereo LC and plain ELD AudioSpecificConfig, raw AAC framing, LC ADTS,
//! and one-stream LATM/LOAS. SBR, CRC protection and multiple LATM subframes are
//! explicit unsupported configurations rather than silently omitted metadata.

use crate::{
    bitreader::BitReader,
    bitwriter::{BitCounter, BitError, BitSink, BitWriter},
    config::{Config, ConfigError, Profile},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransportError {
    Config(ConfigError),
    Bits(BitError),
    UnsupportedTransport,
    UnsupportedFeature,
    InvalidLength,
    InvalidPacket,
    MissingConfiguration,
}
impl From<ConfigError> for TransportError {
    fn from(value: ConfigError) -> Self {
        Self::Config(value)
    }
}
impl From<BitError> for TransportError {
    fn from(value: BitError) -> Self {
        Self::Bits(value)
    }
}

pub fn write_asc(sink: &mut impl BitSink, config: Config) -> Result<usize, TransportError> {
    config.validate()?;
    let start = sink.position();
    match config.profile {
        Profile::Lc => sink.write(2, 5)?,
        Profile::Eld => {
            sink.write(31, 5)?;
            sink.write(7, 6)?;
        }
    }
    sink.write(u32::from(config.sampling_frequency_index()?), 4)?;
    sink.write(u32::from(config.channels), 4)?;
    match config.profile {
        Profile::Lc => {
            sink.bit(config.frame_length == 960)?;
            sink.write(0, 2)?; // dependsOnCoreCoder, extensionFlag
        }
        Profile::Eld => {
            sink.bit(config.frame_length == 480)?;
            sink.write(0, 3)?; // section, scale-factor and spectral resilience
            sink.bit(false)?; // ldSbrPresentFlag
            sink.write(0, 4)?; // ELDEXT_TERM
            sink.write(0, 2)?; // epConfig
        }
    }
    Ok(sink.position() - start)
}

pub fn asc_bits(config: Config) -> Result<usize, TransportError> {
    let mut counter = BitCounter::new();
    write_asc(&mut counter, config)
}

/// Write a standalone ASC, zero-filling its final partial byte.
pub fn encode_asc(config: Config, output: &mut [u8]) -> Result<usize, TransportError> {
    let bits = asc_bits(config)?;
    if output.len() < bits.div_ceil(8) {
        return Err(BitError::OutputTooSmall.into());
    }
    let mut sink = BitWriter::new(output);
    write_asc(&mut sink, config)?;
    Ok(sink.bytes_written())
}

/// Parse the LC/ELD configuration supported by this crate from any bit offset.
pub fn read_asc(reader: &mut BitReader<'_>) -> Result<Config, TransportError> {
    let mut object = reader.read(5)?;
    if object == 31 {
        object = 32 + reader.read(6)?;
    }
    let profile = match object {
        2 => Profile::Lc,
        39 => Profile::Eld,
        _ => return Err(TransportError::UnsupportedFeature),
    };
    let frequency = reader.read(4)?;
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let sample_rate = if frequency == 15 {
        reader.read(24)?
    } else {
        *RATES
            .get(frequency as usize)
            .ok_or(TransportError::InvalidPacket)?
    };
    let channels = reader.read(4)? as u8;
    let short = reader.bit()?;
    let frame_length = match profile {
        Profile::Lc => {
            if reader.read(2)? != 0 {
                return Err(TransportError::UnsupportedFeature);
            }
            if short { 960 } else { 1024 }
        }
        Profile::Eld => {
            if reader.read(3)? != 0 || reader.bit()? || reader.read(4)? != 0 || reader.read(2)? != 0 {
                return Err(TransportError::UnsupportedFeature);
            }
            if short { 480 } else { 512 }
        }
    };
    Ok(Config {
        profile,
        sample_rate,
        channels,
        frame_length,
    }
    .validate()?)
}

/// MPEG-4 ADTS, one raw data block and no CRC. ADTS has no LC 960-sample flag.
pub fn write_adts_header(
    sink: &mut impl BitSink,
    config: Config,
    payload_bytes: usize,
    buffer_fullness: u16,
) -> Result<(), TransportError> {
    config.validate()?;
    if config.profile != Profile::Lc || config.frame_length != 1024 {
        return Err(TransportError::UnsupportedTransport);
    }
    let length = payload_bytes
        .checked_add(7)
        .filter(|&v| v < 8192)
        .ok_or(TransportError::InvalidLength)?;
    if buffer_fullness > 0x7ff {
        return Err(TransportError::InvalidLength);
    }
    sink.write(0xfff, 12)?;
    sink.write(0, 1)?;
    sink.write(0, 2)?;
    sink.bit(true)?;
    sink.write(1, 2)?;
    sink.write(u32::from(config.sampling_frequency_index()?), 4)?;
    sink.bit(false)?;
    sink.write(u32::from(config.channels), 3)?;
    sink.write(0, 4)?;
    sink.write(length as u32, 13)?;
    sink.write(u32::from(buffer_fullness), 11)?;
    sink.write(0, 2)?;
    Ok(())
}

pub fn encode_adts(config: Config, payload: &[u8], output: &mut [u8]) -> Result<usize, TransportError> {
    let mut counter = BitCounter::new();
    write_adts_header(&mut counter, config, payload.len(), 0x7ff)?;
    let length = payload.len() + 7;
    if output.len() < length {
        return Err(BitError::OutputTooSmall.into());
    }
    let mut sink = BitWriter::new(output);
    write_adts_header(&mut sink, config, payload.len(), 0x7ff)?;
    sink.write_bytes(payload)?;
    Ok(length)
}

#[derive(Clone, Copy, Debug)]
pub struct AdtsFrame<'a> {
    pub config: Config,
    pub payload: &'a [u8],
    pub frame_bytes: usize,
}
pub fn parse_adts(input: &[u8]) -> Result<AdtsFrame<'_>, TransportError> {
    let mut reader = BitReader::new(input);
    if reader.read(12)? != 0xfff {
        return Err(TransportError::InvalidPacket);
    }
    reader.skip(1)?;
    if reader.read(2)? != 0 {
        return Err(TransportError::InvalidPacket);
    }
    if !reader.bit()? {
        return Err(TransportError::UnsupportedFeature);
    }
    if reader.read(2)? != 1 {
        return Err(TransportError::UnsupportedFeature);
    }
    let frequency = reader.read(4)?;
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let sample_rate = *RATES
        .get(frequency as usize)
        .ok_or(TransportError::InvalidPacket)?;
    reader.skip(1)?;
    let channels = reader.read(3)? as u8;
    reader.skip(4)?;
    let length = reader.read(13)? as usize;
    reader.skip(11)?;
    if reader.read(2)? != 0 {
        return Err(TransportError::UnsupportedFeature);
    }
    if length < 7 || length > input.len() {
        return Err(TransportError::InvalidLength);
    }
    Ok(AdtsFrame {
        config: Config::lc(sample_rate, channels).validate()?,
        payload: &input[7..length],
        frame_bytes: length,
    })
}

fn write_stream_mux(sink: &mut impl BitSink, config: Config) -> Result<(), TransportError> {
    sink.bit(false)?; // audioMuxVersion=0
    sink.bit(true)?; // allStreamsSameTimeFraming
    sink.write(0, 6)?;
    sink.write(0, 4)?;
    sink.write(0, 3)?; // subframes, programs, layers
    write_asc(sink, config)?;
    sink.write(0, 3)?;
    sink.write(255, 8)?; // frameLengthType=0, VBR buffer fullness
    sink.write(0, 2)?; // otherDataPresent, crcCheckPresent
    Ok(())
}

fn write_latm_header(sink: &mut impl BitSink, config: Config, payload_bytes: usize, include_config: bool) -> Result<(), TransportError> {
    sink.bit(!include_config)?;
    if include_config {
        write_stream_mux(sink, config)?;
    }
    for _ in 0..payload_bytes / 255 {
        sink.write(255, 8)?;
    }
    sink.write((payload_bytes % 255) as u32, 8)?;
    Ok(())
}

pub fn latm_packet_len(config: Config, payload_bytes: usize, include_config: bool, loas: bool) -> Result<usize, TransportError> {
    config.validate()?;
    if payload_bytes > 8191 {
        return Err(TransportError::InvalidLength);
    }
    let mut counter = BitCounter::new();
    write_latm_header(&mut counter, config, payload_bytes, include_config)?;
    let body_bytes = (counter.position() + payload_bytes * 8).div_ceil(8);
    if loas && body_bytes > 8191 {
        return Err(TransportError::InvalidLength);
    }
    Ok(body_bytes + if loas { 3 } else { 0 })
}

/// One stream, one access unit, audioMuxVersion 0. `include_config=false`
/// explicitly depends on the receiver's previously supplied configuration.
pub fn encode_latm(config: Config, payload: &[u8], include_config: bool, loas: bool, output: &mut [u8]) -> Result<usize, TransportError> {
    let length = latm_packet_len(config, payload.len(), include_config, loas)?;
    if output.len() < length {
        return Err(BitError::OutputTooSmall.into());
    }
    let mut sink = BitWriter::new(output);
    if loas {
        sink.write(0x2b7, 11)?;
        sink.write((length - 3) as u32, 13)?;
    }
    write_latm_header(&mut sink, config, payload.len(), include_config)?;
    sink.write_bytes(payload)?;
    sink.align(0)?;
    Ok(length)
}

#[derive(Clone, Debug)]
pub struct LatmFrame<'a> {
    pub config: Config,
    pub payload: BitReader<'a>,
    pub payload_bytes: usize,
    pub frame_bytes: usize,
}
impl LatmFrame<'_> {
    /// AAC access units in LATM need not begin on a byte boundary.
    pub fn copy_payload(&self, output: &mut [u8]) -> Result<usize, TransportError> {
        if output.len() < self.payload_bytes {
            return Err(BitError::OutputTooSmall.into());
        }
        let mut reader = self.payload.clone();
        for value in &mut output[..self.payload_bytes] {
            *value = reader.read(8)? as u8;
        }
        Ok(self.payload_bytes)
    }
}

pub fn parse_latm(input: &[u8], previous: Option<Config>, loas: bool) -> Result<LatmFrame<'_>, TransportError> {
    let mut reader = BitReader::new(input);
    let frame_bytes = if loas {
        if reader.read(11)? != 0x2b7 {
            return Err(TransportError::InvalidPacket);
        }
        let length = reader.read(13)? as usize + 3;
        if length > input.len() {
            return Err(TransportError::InvalidLength);
        }
        reader = BitReader::new(&input[..length]);
        reader.skip(24)?;
        length
    } else {
        input.len()
    };
    let same = reader.bit()?;
    let config = if same {
        previous
            .ok_or(TransportError::MissingConfiguration)?
            .validate()?
    } else {
        if reader.bit()? || !reader.bit()? || reader.read(6)? != 0 || reader.read(4)? != 0 || reader.read(3)? != 0 {
            return Err(TransportError::UnsupportedFeature);
        }
        let config = read_asc(&mut reader)?;
        if reader.read(3)? != 0 {
            return Err(TransportError::UnsupportedFeature);
        }
        reader.skip(8)?;
        if reader.read(2)? != 0 {
            return Err(TransportError::UnsupportedFeature);
        }
        config
    };
    let mut payload_bytes = 0;
    loop {
        let length = reader.read(8)? as usize;
        payload_bytes += length;
        if payload_bytes > 8191 {
            return Err(TransportError::InvalidLength);
        }
        if length < 255 {
            break;
        }
    }
    let start = reader.position();
    let end = start + payload_bytes * 8;
    reader.skip(payload_bytes * 8)?;
    let mut payload = BitReader::with_bits(&input[..frame_bytes], end)?;
    payload.skip(start)?;
    Ok(LatmFrame {
        config,
        payload,
        payload_bytes,
        frame_bytes,
    })
}
