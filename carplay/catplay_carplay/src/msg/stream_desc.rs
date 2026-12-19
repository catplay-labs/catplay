use std::time::Duration;

use crate::{
    common::AirPlayCompressionType,
    msg::{AudioFormat, AudioType, StreamType},
};
use catplay_plist::{downcast_enum_to_legacy_u64, plist_enum_untagged, plist_struct, u64_as_i64};

plist_struct! {
    pub struct StreamDescriptionAudio {
        #[plist(
            rename = "streamConnectionID",
            with = "u64_as_i64"
        )]
        pub stream_connection_id: u64,
        #[plist(rename = "type")]
        pub stream_type: StreamType,

        #[plist(with = "downcast_enum_to_legacy_u64")]
        pub audio_format: AudioFormat,
        pub audio_latency_ms: u64,
        pub audio_loopback: Option<bool>,
        #[plist(default)]
        pub audio_type: AudioType,
        pub control_port: Option<u16>,
        pub data_port: Option<u16>,

        #[plist(default, with = "optional_audio_input", skip_serializing_if = "Option::is_none")]
        pub input: Option<bool>,
        pub spf: Option<u64>,
        pub vocoder_info: Option<VocoderInfo>,

        // Modern CarPlay
        #[plist(rename = "supportsRTPPacketRedundancy")]
        #[plist(default)]
        pub supports_rtp_packet_redundancy: bool,
        #[plist(default)]
        pub supports_high_accuracy_timestamps: bool
    }
}

plist_struct! {
    pub struct StreamDescriptionAudioLegacy {
        pub ct: AirPlayCompressionType, // ALAC (2)
        pub spf: u64,                   // 352
        pub latency_min: u64,           // 11025
        pub latency_max: u64,           // 88200
        pub sr: u32,

        #[plist(default)]
        pub audio_mode: String, // "default"

        pub control_port: u16,
        pub is_media: bool, // true

        #[plist(rename = "type")]
        pub stream_type: StreamType, // LegacyAudio (96)

        #[plist(rename = "streamConnectionID", with = "u64_as_i64", default)]
        pub stream_connection_id: u64, // default 0

        #[plist(default)]
        pub supports_dynamic_stream_id: bool,

        #[plist(default)]
        pub redundant_audio: u32, // default 0

        #[plist(default)]
        pub using_screen: bool, // default false

        #[plist(with = "downcast_enum_to_legacy_u64")]
        pub audio_format: AudioFormat,
    }
}

impl StreamDescriptionAudioLegacy {
    pub fn as_modern(&self) -> StreamDescriptionAudio {
        StreamDescriptionAudio {
            stream_connection_id: self.stream_connection_id,
            stream_type: self.stream_type,
            audio_format: self.audio_format,
            // Enforce a minimum of 250ms latency when streaming from AirPlay or AirPlay mirroring; 32ms minimum is not stable.
            audio_latency_ms: (self.latency_min.saturating_mul(1000) / u64::from(self.sr.max(1))).max(250),
            audio_loopback: None,
            audio_type: AudioType::Default,
            control_port: Some(self.control_port),
            data_port: None,
            input: Some(false),
            spf: Some(self.spf),
            vocoder_info: None,
            supports_rtp_packet_redundancy: false,
            supports_high_accuracy_timestamps: false,
        }
    }
}

plist_struct! {
    pub struct StreamDescriptionScreen {
        #[plist(
            rename = "streamConnectionID",
            with = "u64_as_i64"
        )]
        pub stream_connection_id: u64,
        #[plist(rename = "type")]
        pub stream_type: StreamType,
        pub latency_ms: Option<u64>,
        pub uuid: Option<String>
    }
}

plist_enum_untagged! {
    pub enum StreamDescription {
        AudioLegacy(StreamDescriptionAudioLegacy),
        Audio(StreamDescriptionAudio),
        Data(StreamDescriptionData),
        Screen(StreamDescriptionScreen),
        #[default]
        Invalid,
    }
}

plist_struct! {
    pub struct StreamDescriptionData {
        #[plist(rename = "type")]
        pub stream_type: StreamType,
        #[plist(rename = "clientTypeUUID")]
        pub client_type_uuid: String,
        #[plist(with = "u64_as_i64")]
        pub seed: u64,
        #[plist(rename = "streamConnectionID", with = "optional_u64_as_i64", default)]
        pub stream_connection_id: Option<u64>,
        pub control_type: Option<u8>,
    }
}

mod optional_u64_as_i64 {
    use catplay_plist::{Input, codec::Error, u64_as_i64};

    pub fn decode(input: Input<'_>) -> Result<Option<u64>, Error> {
        u64_as_i64::decode(input).map(Some)
    }

    pub fn encode(value: &Option<u64>) -> Option<i64> {
        value.as_ref().map(u64_as_i64::encode)
    }
}

mod optional_audio_input {
    use catplay_plist::{FlexBool, Input, codec::Error};

    pub fn decode(input: Input<'_>) -> Result<Option<bool>, Error> {
        input.decode::<FlexBool>().map(|value| Some(value.to_bool()))
    }

    pub fn encode(value: &Option<bool>) -> Option<bool> {
        *value
    }
}

plist_struct! {
    pub struct VocoderInfo {
        pub sample_rate: f64
    }
}

plist_struct! {
    pub struct StreamDescriptionResponse {
        pub data_port: u16,
        #[plist(rename = "type")]
        pub stream_type: StreamType,
        #[plist(
            rename = "streamConnectionID",
            with = "u64_as_i64",
            default
        )]
        pub stream_connection_id: u64,
        pub control_port: Option<u16>,

        pub sample_time: Option<u64>,
        pub timestamp: Option<u64>,
        pub timestamp_raw_ns: Option<u64>,

        // Modern CarPlay
        #[plist(rename = "supportsRTPPacketRedundancy")]
        #[plist(default)]
        pub supports_rtp_packet_redundancy: bool,
        #[plist(default)]
        pub supports_high_accuracy_timestamps: bool,
    }
}

plist_struct! {
    pub struct StreamFeedback {
        pub sr: Option<f32>,
        #[plist(rename = "type")]
        pub stream_type: StreamType,
        #[plist(
            rename = "streamConnectionID",
            with = "u64_as_i64"
        )]
        pub stream_connection_id: u64,

        pub sample_time: Option<u64>,
        pub timestamp: Option<u64>,
        pub timestamp_raw_ns: Option<u64>,
    }
}

impl StreamDescriptionScreen {
    pub fn new(stream_connection_id: u64, stream_type: StreamType, latency: Duration, uuid: &str) -> Self {
        Self {
            stream_connection_id,
            stream_type,
            latency_ms: Some(latency.as_millis() as _),
            uuid: Some(uuid.into()),
        }
    }
}

impl StreamDescriptionAudio {
    pub fn is_duplex(&self) -> bool {
        if self.stream_type != StreamType::MainAudio || !self.data_port.is_some_and(|port| port > 0) {
            return false;
        }
        match self.audio_type {
            AudioType::Telephony | AudioType::SpeechRecognition => true,
            AudioType::Default | AudioType::Compatibility => self.input.unwrap_or(true),
            AudioType::Media | AudioType::Alert => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        stream_connection_id: u64,
        latency: Duration,
        stream_type: StreamType,
        audio_format: AudioFormat,
        audio_type: AudioType,

        data_port: Option<u16>,
        control_port: Option<u16>,
        input: bool,

        supports_rtp_packet_redundancy: bool,
        supports_high_accuracy_timestamps: bool,
    ) -> Self {
        Self {
            stream_connection_id,
            audio_latency_ms: latency.as_millis() as _,
            stream_type,
            audio_format,
            audio_type,
            data_port,
            control_port,
            input: Some(input),
            supports_high_accuracy_timestamps,
            supports_rtp_packet_redundancy,

            // vocoder_info
            ..Default::default()
        }
    }
}

impl StreamDescriptionResponse {
    pub fn new_audio(
        stream_type: StreamType,
        stream_connection_id: u64,
        data_port: u16,
        control_port: u16,
        supports_rtp_packet_redundancy: bool,
        supports_high_accuracy_timestamps: bool,
    ) -> Self {
        Self {
            data_port,
            control_port: Some(control_port),
            stream_type,
            stream_connection_id,
            supports_rtp_packet_redundancy,
            supports_high_accuracy_timestamps,
            ..Default::default()
        }
    }

    pub fn new_screen(stream_type: StreamType, data_port: u16) -> Self {
        Self {
            data_port,
            stream_type,
            ..Default::default()
        }
    }
}

impl From<StreamDescriptionAudio> for StreamDescription {
    fn from(value: StreamDescriptionAudio) -> Self {
        Self::Audio(value)
    }
}

impl From<StreamDescriptionScreen> for StreamDescription {
    fn from(value: StreamDescriptionScreen) -> Self {
        Self::Screen(value)
    }
}

plist_struct! {
    pub struct StreamDescriptionDataResponse {
        pub data_port: u16,
        #[plist(rename = "type")]
        pub stream_type: StreamType,
        #[plist(rename = "streamID")]
        pub stream_id: u64,
        #[plist(rename = "streamConnectionID", with = "optional_u64_as_i64", default)]
        pub stream_connection_id: Option<u64>,
    }
}

impl StreamDescriptionDataResponse {
    pub fn new(data_port: u16, stream_connection_id: Option<u64>) -> Self {
        Self {
            data_port,
            stream_type: StreamType::Data,
            stream_id: 1,
            stream_connection_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_without_stream_connection_id_deserializes_as_audio() {
        let response: StreamDescriptionResponse =
            catplay_plist::from_xml_bytes(b"<dict><key>dataPort</key><integer>65526</integer><key>type</key><integer>100</integer></dict>")
                .unwrap();

        assert_eq!(response.data_port, 65526);
        assert_eq!(response.stream_type, StreamType::MainAudio);
        assert_eq!(response.stream_connection_id, 0);
    }
}
