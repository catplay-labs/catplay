use crate::{
    common::AirPlayEncryptionType,
    msg::{ControllerFeature, StreamDescription, StreamDescriptionResponse},
};
use catplay_plist::{PlistByteArray, plist_struct};

plist_struct! {
    pub struct InitialSetup {
        /// Bluetooth MAC address (preferably)
        #[plist(rename = "deviceID")]
        pub device_id: String,
        #[plist(default)]
        pub mac_address: String,
        pub model: String,
        pub name: String,
        pub os_build_version: String,

        #[plist(rename = "sessionUUID")]
        pub session_uuid: String,
        pub source_version: String,

        pub streams: Option<Vec<StreamDescription>>,

        #[plist(default)]
        pub stats_collection_enabled: bool,
        pub timing_port: u16,

        // Modern extra keys
        pub os_version: Option<String>,
        pub os_name: Option<String>,
        #[plist(rename = "sessionCorrelationUUID")]
        pub session_correlation_uuid: Option<String>,
        #[plist(default)]
        pub update_session_request: bool,
        #[plist(default)]
        pub keep_alive_low_power: bool,
        #[plist(default)]
        pub features: Vec<ControllerFeature>,

        // Non-CarPlay keys
        pub et: Option<AirPlayEncryptionType>,
        pub ekey: Option<PlistByteArray>,
        pub eiv: Option<PlistByteArray>,
        pub timing_protocol: Option<String>,

        #[plist(default)]
        pub is_screen_mirroring_session: bool

    }
}

plist_struct! {
    pub struct InitialSetupResponse {
        pub event_port: u16,
        pub keep_alive_port: Option<u16>,
        pub streams: Option<Vec<StreamDescriptionResponse>>,
        pub timing_port: u16,

        // Modern extra keys
        #[plist(default)]
        pub enabled_features: Vec<ControllerFeature>,
    }
}
