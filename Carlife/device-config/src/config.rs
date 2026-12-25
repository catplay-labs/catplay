use crate::AppResult;
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Component, Path, PathBuf};

pub const MAX_CONFIG_BYTES: usize = 16 * 1024;

// Accept retired millisecond fields in old TOML files and Web requests without retaining them.
fn legacy_ms<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    u32::deserialize(deserializer).map(drop)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CarLifeTransport {
    #[default]
    Usb,
    TcpListen,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelephonyMode {
    #[default]
    Auto,
    DuplexCh5,
    DuplexCh3Ch5,
    DuplexCh4Ch5,
    DownlinkOnly,
    Muted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiriReplyChannel {
    #[default]
    Auto,
    Ch5,
    Ch5Duplex,
    Ch4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainAudioRecoveryAction {
    Borrow,
    Take,
}

impl MainAudioRecoveryAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Borrow => "borrow",
            Self::Take => "take",
        }
    }
}

impl From<MainAudioRecoveryAction> for HangupRecoveryMode {
    fn from(action: MainAudioRecoveryAction) -> Self {
        match action {
            MainAudioRecoveryAction::Borrow => Self::Borrow,
            MainAudioRecoveryAction::Take => Self::Take,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HangupRecoveryMode {
    Off,
    #[default]
    Borrow,
    Take,
}

impl HangupRecoveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Borrow => "borrow",
            Self::Take => "take",
        }
    }

    pub fn to_action(self) -> Option<MainAudioRecoveryAction> {
        match self {
            Self::Off => None,
            Self::Borrow => Some(MainAudioRecoveryAction::Borrow),
            Self::Take => Some(MainAudioRecoveryAction::Take),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HangupRecoveryConfig {
    pub mode: HangupRecoveryMode,
    pub delay_ms: u32,
}

impl Default for HangupRecoveryConfig {
    fn default() -> Self {
        Self {
            mode: HangupRecoveryMode::Borrow,
            delay_ms: 1000,
        }
    }
}

impl HangupRecoveryConfig {
    pub const MAX_DELAY_MS: u32 = 5000;

    fn validate(&self) -> AppResult<()> {
        if self.delay_ms > Self::MAX_DELAY_MS {
            return Err("hangup_recovery.delay_ms must be 0–5000 ms".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioLatency {
    pub input: u32,
    pub output: u32,
}

impl AudioLatency {
    pub fn input_micros(self) -> u64 {
        u64::from(self.input) * 1000
    }
    pub fn output_micros(self) -> u64 {
        u64::from(self.output) * 1000
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioLatencies {
    pub media: AudioLatency,
    pub telephony: AudioLatency,
    pub speech_recognition: AudioLatency,
    pub alert: AudioLatency,
    pub nav: AudioLatency,
}
impl Default for AudioLatencies {
    fn default() -> Self {
        Self {
            media: AudioLatency { input: 0, output: 0 },
            telephony: AudioLatency::default(),
            speech_recognition: AudioLatency::default(),
            alert: AudioLatency::default(),
            nav: AudioLatency::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaybackConfig {
    pub media_start_ms: u32,
    pub nav_start_ms: u32,
    pub speech_start_ms: u32,
    pub telephony_start_ms: u32,
    #[serde(rename = "media_buffer_ms", skip_serializing, deserialize_with = "legacy_ms")]
    pub legacy_media_buffer_ms: (),
    pub voice_buffer_ms: u32,
    pub mic_buffer_ms: u32,
    pub max_video_fps: u32,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            media_start_ms: 0,
            nav_start_ms: 32,
            speech_start_ms: 32,
            telephony_start_ms: 32,
            legacy_media_buffer_ms: (),
            voice_buffer_ms: 80,
            mic_buffer_ms: 160,
            max_video_fps: 30,
        }
    }
}

impl PlaybackConfig {
    fn validate(&self, telephony_mode: TelephonyMode) -> AppResult<()> {
        if !(20..=80).contains(&self.voice_buffer_ms) {
            return Err("playback voice_buffer_ms must be 20–80 ms".into());
        }
        const MAX_MEDIA_START_MS: u32 = 600;
        let max_telephony_start_ms = match telephony_mode {
            TelephonyMode::DuplexCh3Ch5 => MAX_MEDIA_START_MS,
            TelephonyMode::Auto
            | TelephonyMode::DuplexCh5
            | TelephonyMode::DuplexCh4Ch5
            | TelephonyMode::DownlinkOnly
            | TelephonyMode::Muted => self.voice_buffer_ms,
        };
        if self.media_start_ms > MAX_MEDIA_START_MS
            || self.nav_start_ms > self.voice_buffer_ms
            || self.speech_start_ms > self.voice_buffer_ms
            || self.telephony_start_ms > max_telephony_start_ms
        {
            return Err("playback startup delay exceeds 600 ms for CH3 or voice_buffer_ms for voice".into());
        }
        if !(128..=320).contains(&self.mic_buffer_ms) {
            return Err("playback mic_buffer_ms must be 128–320ms to retain a complete 4096-byte Ch5 packet".into());
        }
        if !(15..=30).contains(&self.max_video_fps) {
            return Err("playback max_video_fps must be 15–30".into());
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub ssid: String,
    pub password: String,
    pub wifi_channel: u8,
    pub iface: String,
    pub persist_dir: PathBuf,
    pub oem_bt_mac: String,
    pub telephony_mode: TelephonyMode,
    pub siri_reply_channel: SiriReplyChannel,
    pub hangup_recovery: HangupRecoveryConfig,
    pub mic_after_tips_ms: u32,
    #[serde(rename = "nav_hangover_ms", skip_serializing, deserialize_with = "legacy_ms")]
    pub legacy_nav_hangover_ms: (),
    pub ch4_sample_rate: u32,
    pub audio_latencies_ms: AudioLatencies,
    pub playback: PlaybackConfig,
    pub carlife_transport: CarLifeTransport,
    pub carlife_tcp_bind: IpAddr,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ssid: "P2L-ly2872".into(),
            password: "change-me-before-use".into(),
            wifi_channel: 36,
            iface: "wlan0".into(),
            persist_dir: "/tmp/p2l".into(),
            oem_bt_mac: String::new(),
            telephony_mode: TelephonyMode::default(),
            siri_reply_channel: SiriReplyChannel::default(),
            hangup_recovery: HangupRecoveryConfig::default(),
            mic_after_tips_ms: 0,
            legacy_nav_hangover_ms: (),
            ch4_sample_rate: 16000,
            audio_latencies_ms: AudioLatencies::default(),
            playback: PlaybackConfig::default(),
            carlife_transport: CarLifeTransport::Usb,
            carlife_tcp_bind: Ipv4Addr::LOCALHOST.into(),
        }
    }
}

impl Config {
    pub fn validate(&self, ram_only: bool) -> AppResult<()> {
        self.playback.validate(self.telephony_mode)?;
        self.hangup_recovery.validate()?;
        if self.ssid.is_empty() || self.ssid.len() > 32 || self.ssid.chars().any(char::is_control) {
            return Err("ssid must contain 1–32 UTF-8 bytes without control characters".into());
        }
        if !(8..=63).contains(&self.password.len()) || !self.password.bytes().all(|c| (32..=126).contains(&c)) {
            return Err("password must contain 8–63 printable ASCII bytes".into());
        }
        if !(1..=13).contains(&self.wifi_channel) && ![36, 40, 44, 48, 149, 153, 157, 161, 165].contains(&self.wifi_channel) {
            return Err("wifi_channel must be 1–13 or a supported non-DFS 5 GHz channel".into());
        }
        if self.iface.is_empty()
            || self.iface.len() > 15
            || [".", ".."].contains(&self.iface.as_str())
            || !self
                .iface
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            return Err("iface must be 1–15 ASCII letters, digits, underscores, dots or hyphens".into());
        }
        validate_directory(&self.persist_dir, ram_only)?;
        if !self.oem_bt_mac.is_empty() {
            let mac = self.oem_bt_mac.as_bytes();
            if mac.len() != 17
                || !mac
                    .iter()
                    .enumerate()
                    .all(|(i, c)| if i % 3 == 2 { *c == b':' } else { c.is_ascii_hexdigit() })
            {
                return Err("oem_bt_mac must be empty or six colon-separated hexadecimal octets".into());
            }
        }
        if self.mic_after_tips_ms > 10000 {
            return Err("mic_after_tips_ms must be at most 10000 ms".into());
        }
        if ![8000, 16000, 24000, 32000, 44100, 48000].contains(&self.ch4_sample_rate) {
            return Err("ch4_sample_rate must be 8000, 16000, 24000, 32000, 44100 or 48000 Hz".into());
        }
        for latency in [
            &self.audio_latencies_ms.media,
            &self.audio_latencies_ms.telephony,
            &self.audio_latencies_ms.speech_recognition,
            &self.audio_latencies_ms.alert,
            &self.audio_latencies_ms.nav,
        ] {
            if latency.input > 2000 || latency.output > 2000 {
                return Err("audio latencies must be at most 2000 ms".into());
            }
        }
        Ok(())
    }

    pub fn load(path: &Path, ram_only: bool) -> AppResult<Self> {
        let bytes = crate::storage::read_if_exists(path, ram_only, MAX_CONFIG_BYTES)?.ok_or("configuration file does not exist")?;
        let config: Self = toml::from_str(std::str::from_utf8(&bytes)?)?;
        config.validate(ram_only)?;
        Ok(config)
    }

    pub fn restart_required_from(&self, applied: &Self) -> bool {
        // Call routing is sampled at call start. Network settings belong to the system.
        let comparable = Self {
            ssid: self.ssid.clone(),
            password: self.password.clone(),
            iface: self.iface.clone(),
            wifi_channel: self.wifi_channel,
            telephony_mode: self.telephony_mode,
            hangup_recovery: self.hangup_recovery,
            ..applied.clone()
        };
        self != &comparable
    }

    pub fn network_requires_system_apply(&self, applied: &Self) -> bool {
        self.ssid != applied.ssid
            || self.password != applied.password
            || self.iface != applied.iface
            || self.wifi_channel != applied.wifi_channel
    }

    pub fn save(&self, path: &Path, ram_only: bool) -> AppResult<bool> {
        self.validate(ram_only)?;
        let text = toml::to_string_pretty(self)?;
        crate::storage::atomic_write_if_changed(path, text.as_bytes(), ram_only)
    }

    /// With pairing erase, the caller first stops ingress and awaits all live
    /// pairing/cache writers so deleted files cannot be written back.
    pub fn restore_defaults(path: &Path, erase_pairings: bool, ram_only: bool) -> AppResult<()> {
        let current = Self::load(path, ram_only)?;
        let defaults = Self {
            persist_dir: current.persist_dir,
            ..Self::default()
        };
        defaults.save(path, ram_only)?;
        if erase_pairings {
            defaults.erase_pairing_files(ram_only)?;
        }
        Ok(())
    }

    /// Delete pairing files after the ingress owner has stopped all live writers.
    pub fn erase_pairing_files(&self, ram_only: bool) -> AppResult<()> {
        for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "catplay_last_connect.txt"] {
            crate::storage::remove_if_exists(&self.persist_dir.join(name), ram_only)?;
        }
        Ok(())
    }
}

fn validate_directory(path: &Path, ram_only: bool) -> AppResult<()> {
    let text = path.to_str().ok_or("persist_dir must be UTF-8")?;
    if !path.is_absolute()
        || text.len() > 256
        || text.chars().any(char::is_control)
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err("persist_dir must be an absolute path of at most 256 bytes without '..' or control characters".into());
    }
    if ram_only {
        if !path.starts_with("/tmp") {
            return Err("RAM-only persist_dir must reside under /tmp".into());
        }
        // Existing ancestors are an I/O boundary: reject symlinks escaping /tmp even before a save.
        let tmp = Path::new("/tmp").canonicalize()?;
        let mut ancestor = path;
        loop {
            match ancestor.canonicalize() {
                Ok(real) => {
                    if !real.starts_with(&tmp) {
                        return Err("RAM-only persist_dir resolves outside /tmp".into());
                    }
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    log::debug!("resolve RAM persist_dir {}: {error}; checking its parent", ancestor.display());
                    ancestor = ancestor
                        .parent()
                        .ok_or("persist_dir has no existing ancestor")?;
                }
                Err(error) => {
                    return Err(format!("resolve persist_dir {}: {error}", ancestor.display()).into());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/web_config.rs"]
mod tests;
