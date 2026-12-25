use super::*;
use std::{
    fs,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
fn temp_dir() -> PathBuf {
    let path = PathBuf::from(format!(
        "/tmp/lycarplay-config-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn defaults_example_and_latency_units_match_contract() {
    let config = Config::default();
    config.validate(true).unwrap();
    assert_eq!(config.ssid, "P2L-ly2872");
    assert_eq!(config.mic_after_tips_ms, 0);
    assert_eq!(config.ch4_sample_rate, 16000);
    assert_eq!(config.telephony_mode, TelephonyMode::Auto);
    assert_eq!(config.siri_reply_channel, SiriReplyChannel::Auto);
    assert_eq!(config.hangup_recovery.mode, HangupRecoveryMode::Borrow);
    assert_eq!(config.hangup_recovery.delay_ms, 1000);
    assert_eq!(serde_json::to_value(&config).unwrap().get("debug_mode"), None);
    let example: Config = toml::from_str(include_str!("../config.example.toml")).unwrap();
    assert!(example == config);
    let latency = AudioLatency { input: 37, output: 2000 };
    assert_eq!(latency.input_micros(), 37000);
    assert_eq!(latency.output_micros(), 2000000);
}

#[test]
fn missing_siri_channel_defaults_to_auto_and_all_modes_roundtrip() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    fs::write(&path, "telephony_mode = 'muted'\nnav_hangover_ms = 123\n").unwrap();
    let legacy = Config::load(&path, false).unwrap();
    assert_eq!(legacy.siri_reply_channel, SiriReplyChannel::Auto);
    let request: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(request.siri_reply_channel, SiriReplyChannel::Auto);
    for (name, channel) in [
        ("auto", SiriReplyChannel::Auto),
        ("ch4", SiriReplyChannel::Ch4),
        ("ch5", SiriReplyChannel::Ch5),
        ("ch5_duplex", SiriReplyChannel::Ch5Duplex),
    ] {
        let config = Config {
            siri_reply_channel: channel,
            ..legacy.clone()
        };
        config.save(&path, false).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(&format!("siri_reply_channel = \"{name}\"")));
        assert!(Config::load(&path, false).unwrap() == config);
        assert_eq!(config.restart_required_from(&legacy), channel != SiriReplyChannel::Auto);
        assert!(!config.network_requires_system_apply(&legacy));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retired_settings_load_without_affecting_startup_restart_or_saves() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    fs::write(
        &path,
        "nav_hangover_ms = 123\ntelephony_mode = 'duplex_ch3_ch5'\n[playback]\nmedia_buffer_ms = 40\nmedia_start_ms = 30\n",
    )
    .unwrap();
    let mut config = Config::load(&path, false).unwrap();
    assert_eq!(config.playback.media_start_ms, 30);
    assert_eq!(config.telephony_mode, TelephonyMode::DuplexCh3Ch5);
    let mut json = serde_json::to_value(&config).unwrap();
    assert!(json.get("nav_hangover_ms").is_none());
    assert!(json["playback"].get("media_buffer_ms").is_none());
    json["nav_hangover_ms"] = 300.into();
    json["playback"]["media_buffer_ms"] = 600.into();
    let legacy_request = serde_json::from_value::<Config>(json).unwrap();
    assert!(!legacy_request.restart_required_from(&config));
    config.playback.media_start_ms = 600;
    config.playback.telephony_start_ms = 600;
    config.save(&path, false).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("nav_hangover_ms"));
    assert!(!saved.contains("media_buffer_ms"));
    assert!(Config::load(&path, false).unwrap() == config);
    config.playback.media_start_ms += 1;
    assert!(config.validate(false).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn external_config_rejects_unknown_fields_and_injection() {
    for text in [
        "debug_mode = true",
        "ssid_typo = 'test'",
        "[playback]\nmedia_buffer_typo = 50",
        "[audio_latencies_ms.media]\ninput_ms = 12",
        "telephony_mode = 'duplex'",
        "siri_reply_channel = 'CH5'",
        "siri_reply_channel = 'ch3'",
        "siri_reply_channel = 4",
    ] {
        assert!(toml::from_str::<Config>(text).is_err(), "accepted {text}");
    }
    let invalid: Vec<(&str, Value)> = vec![
        ("ssid", serde_json::json!("bad\nwpa_key_mgmt=NONE")),
        ("ssid", serde_json::json!("一".repeat(11))),
        ("password", serde_json::json!("1234567")),
        ("password", serde_json::json!("12345678\nwpa=0")),
        ("wifi_channel", serde_json::json!(0)),
        ("wifi_channel", serde_json::json!(37)),
        ("iface", serde_json::json!("wlan0;reboot")),
        ("oem_bt_mac", serde_json::json!("11:22:33:44:55:GG")),
        ("mic_after_tips_ms", serde_json::json!(10001)),
        ("ch4_sample_rate", serde_json::json!(96000)),
        ("persist_dir", serde_json::json!("/tmp/../etc")),
        ("persist_dir", serde_json::json!("/etc")),
    ];
    for (field, value) in invalid {
        let mut json = serde_json::to_value(Config::default()).unwrap();
        json[field] = value;
        assert!(
            serde_json::from_value::<Config>(json)
                .unwrap()
                .validate(true)
                .is_err(),
            "accepted {field}"
        );
    }
    let mut config = Config::default();
    config.audio_latencies_ms.nav.input = 2001;
    assert!(config.validate(true).is_err());
    config.audio_latencies_ms.nav.input = 1;
    config.oem_bt_mac = "AA:bb:00:12:34:56".into();
    config.validate(true).unwrap();
}

use serde_json::Value;

#[test]
fn save_is_atomic_unchanged_and_load_is_bounded() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let config = Config::default();
    // Host /tmp need not be tmpfs. The production storage helper owns the Linux tmpfs guard.
    assert!(config.save(&path, false).unwrap());
    assert!(!config.save(&path, false).unwrap());
    assert!(Config::load(&path, true).unwrap() == config);
    fs::write(&path, vec![b'#'; MAX_CONFIG_BYTES + 1]).unwrap();
    assert!(
        Config::load(&path, true)
            .err()
            .unwrap()
            .to_string()
            .contains("exceeds size limit")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn ram_only_rejects_symlink_escape_and_missing_config_is_an_error() {
    let dir = temp_dir();
    let escape = dir.join("escape");
    std::os::unix::fs::symlink("/", &escape).unwrap();
    let mut config = Config::default();
    config.persist_dir = escape.join("etc");
    assert!(config.validate(true).is_err());
    assert!(Config::load(&dir.join("missing.toml"), true).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn playback_tuning_roundtrips_and_requires_restart() {
    let applied = Config::default();
    let mut config = applied.clone();
    config.playback.media_start_ms = 20;
    config.playback.nav_start_ms = 10;
    config.playback.voice_buffer_ms = 40;
    config.playback.mic_buffer_ms = 128;
    config.playback.max_video_fps = 24;
    config.validate(true).unwrap();
    let encoded = toml::to_string(&config).unwrap();
    assert!(toml::from_str::<Config>(&encoded).unwrap() == config);
    assert!(config.restart_required_from(&applied));
    config.playback.speech_start_ms = 41;
    assert!(config.validate(true).is_err());
}

#[test]
fn telephony_start_limit_depends_on_the_output_channel() {
    let mut config = Config::default();
    for voice in [40, 80] {
        config.playback.voice_buffer_ms = voice;
        for (mode, limit) in [
            (TelephonyMode::DuplexCh3Ch5, 600),
            (TelephonyMode::Auto, voice),
            (TelephonyMode::DuplexCh5, voice),
            (TelephonyMode::DuplexCh4Ch5, voice),
            (TelephonyMode::DownlinkOnly, voice),
            (TelephonyMode::Muted, voice),
        ] {
            config.telephony_mode = mode;
            config.playback.telephony_start_ms = limit;
            config.validate(true).unwrap();
            config.playback.telephony_start_ms += 1;
            assert!(config.validate(true).is_err(), "{mode:?} accepted more than {limit} ms");
        }
    }
}

#[test]
fn microphone_capacity_must_hold_a_whole_legal_ch5_packet() {
    let mut config = Config::default();
    assert_eq!(config.playback.mic_buffer_ms, 160);
    for capacity in [128, 160, 320] {
        config.playback.mic_buffer_ms = capacity;
        config.validate(true).unwrap();
    }
    for capacity in [80, 127, 321] {
        config.playback.mic_buffer_ms = capacity;
        assert!(config.validate(true).is_err());
    }
}

#[test]
fn transport_needs_restart_but_call_modes_apply_to_the_next_call() {
    let applied = Config::default();
    assert_eq!(applied.carlife_transport, CarLifeTransport::Usb);
    let mut changed = applied.clone();
    changed.carlife_transport = CarLifeTransport::TcpListen;
    changed.carlife_tcp_bind = "127.0.0.2".parse().unwrap();
    let text = toml::to_string(&changed).unwrap();
    assert!(toml::from_str::<Config>(&text).unwrap() == changed);
    assert!(changed.restart_required_from(&applied));
    for (value, mode) in [
        ("auto", TelephonyMode::Auto),
        ("downlink_only", TelephonyMode::DownlinkOnly),
        ("muted", TelephonyMode::Muted),
        ("duplex_ch5", TelephonyMode::DuplexCh5),
        ("duplex_ch4_ch5", TelephonyMode::DuplexCh4Ch5),
        ("duplex_ch3_ch5", TelephonyMode::DuplexCh3Ch5),
    ] {
        changed = toml::from_str(&format!("telephony_mode = '{value}'")).unwrap();
        assert_eq!(changed.telephony_mode, mode);
        assert_eq!(serde_json::to_value(&changed).unwrap()["telephony_mode"], value);
        assert_eq!(changed.siri_reply_channel, SiriReplyChannel::Auto);
        assert!(!changed.restart_required_from(&applied));
    }
}

#[test]
fn reset_defaults_preserves_pairings_unless_explicitly_erased() {
    let dir = temp_dir();
    let path = dir.join("config.toml");
    let persist = dir.join("identity");
    let mut config = Config::default();
    config.persist_dir = persist.clone();
    config.ssid = "Changed-SSID".into();
    config.playback.media_start_ms = 10;
    config.save(&path, false).unwrap();
    for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "unrelated.txt"] {
        crate::storage::atomic_write_if_changed(&persist.join(name), b"fixture", false).unwrap();
    }
    Config::restore_defaults(&path, false, false).unwrap();
    let reset = Config::load(&path, false).unwrap();
    assert_eq!(reset.persist_dir, persist);
    assert_eq!(reset.ssid, Config::default().ssid);
    assert_eq!(reset.playback, PlaybackConfig::default());
    assert_eq!(fs::read(persist.join("homekit_rx_db.bin")).unwrap(), b"fixture");
    assert_eq!(fs::read(persist.join("homekit_tx_db.bin")).unwrap(), b"fixture");
    Config::restore_defaults(&path, true, false).unwrap();
    assert!(!persist.join("homekit_rx_db.bin").exists());
    assert!(!persist.join("homekit_tx_db.bin").exists());
    assert_eq!(fs::read(persist.join("unrelated.txt")).unwrap(), b"fixture");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn network_requests_require_system_apply_and_do_not_claim_app_restart() {
    let applied = Config::default();
    let mut desired = applied.clone();
    desired.ssid = "Pending-network".into();
    desired.password = "pending-password".into();
    assert!(desired.network_requires_system_apply(&applied));
    assert!(!desired.restart_required_from(&applied));
    assert!(!desired.network_requires_system_apply(&desired));
    desired.siri_reply_channel = SiriReplyChannel::Ch4;
    assert!(desired.restart_required_from(&applied));
}

#[test]
fn hangup_recovery_defaults_validates_and_hot_reloads() {
    let legacy_toml: Config = toml::from_str("telephony_mode = 'auto'\n").unwrap();
    assert_eq!(legacy_toml.hangup_recovery, HangupRecoveryConfig::default());
    let legacy_json: Config = serde_json::from_str("{}").unwrap();
    assert_eq!(legacy_json.hangup_recovery.mode, HangupRecoveryMode::Borrow);
    assert_eq!(legacy_json.hangup_recovery.delay_ms, 1000);
    assert!(toml::from_str::<Config>("[hangup_recovery]\nunknown = 1\n").is_err());

    let applied = Config::default();
    for (name, mode) in [
        ("off", HangupRecoveryMode::Off),
        ("borrow", HangupRecoveryMode::Borrow),
        ("take", HangupRecoveryMode::Take),
    ] {
        for delay_ms in [0, 1000, 5000] {
            let mut next = applied.clone();
            next.hangup_recovery = HangupRecoveryConfig { mode, delay_ms };
            next.validate(true).unwrap();
            assert!(!next.restart_required_from(&applied));
            let text = toml::to_string(&next).unwrap();
            assert!(text.contains(&format!("mode = \"{name}\"")));
            assert!(toml::from_str::<Config>(&text).unwrap() == next);
        }
    }

    let mut invalid = applied;
    invalid.hangup_recovery.delay_ms = 5001;
    assert!(invalid.validate(true).is_err());
}
