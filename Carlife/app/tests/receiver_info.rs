use super::*;
use crate::{diagnostics::Diagnostics, test_support::UnusedMfi};

fn serialized_info_bluetooth_ids(info: &InfoMessageResponse) -> Option<Vec<String>> {
    use catplay_plist::PlistSerializable as _;
    let bytes = info.pencode().expect("InfoMessageResponse binary plist");
    let decoded = catplay_plist::Value::pdecode(&bytes).expect("decode InfoMessageResponse binary plist");
    decoded
        .as_dictionary()
        .and_then(|dict| dict.get("bluetoothIDs"))
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_string().expect("bluetoothIDs string").to_string())
                .collect()
        })
}

#[test]
fn oem_mac_is_optional_and_latency_units_are_microseconds() {
    let mut config = Config::default();
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config, None);
    assert!(
        info.audio_formats
            .iter()
            .any(|f| f.audio_type == Some(AudioType::Telephony))
    );
    assert_eq!(serialized_info_bluetooth_ids(&info), None);
    config.oem_bt_mac = "aa:bb:cc:dd:ee:ff".into();
    config.audio_latencies_ms.telephony.output = 123;
    configure_info(&mut info, &config, Some("11:22:33:44:55:66"));
    assert_eq!(info.bluetooth_ids, vec!["AA:BB:CC:DD:EE:FF"]);
    assert_eq!(serialized_info_bluetooth_ids(&info), Some(vec!["AA:BB:CC:DD:EE:FF".into()]));
    let latency = info
        .audio_latencies
        .iter()
        .find(|l| l.audio_type == Some(AudioType::Telephony))
        .unwrap();
    assert_eq!(
        catplay_plist::to_value(latency)
            .unwrap()
            .as_dictionary()
            .unwrap()
            .get("outputLatencyMicros")
            .and_then(|v| v.as_unsigned_integer()),
        Some(123000)
    );
}

#[test]
fn empty_oem_mac_uses_local_bluetooth_address_in_serialized_info() {
    let config = Config::default();
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config, Some("f0:a8:82:bc:8b:73"));
    assert_eq!(info.bluetooth_ids, vec!["F0:A8:82:BC:8B:73"]);
    assert_eq!(serialized_info_bluetooth_ids(&info), Some(vec!["F0:A8:82:BC:8B:73".into()]));
}

#[test]
fn normalize_bt_mac_validates_and_uppercases() {
    assert_eq!(normalize_bt_mac(" f0:a8:82:bc:8b:73 \n").unwrap(), "F0:A8:82:BC:8B:73");
    assert!(normalize_bt_mac("").is_err());
    assert!(normalize_bt_mac("00:00:00:00:00:00").is_err());
    assert!(normalize_bt_mac("not-a-mac").is_err());
}

#[test]
fn unreadable_local_bt_adapter_logs_error_and_omits_bluetooth_ids_without_blocking() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let diagnostics = Diagnostics::new();
        let monitor = Monitor::new(diagnostics.clone());
        let mfi: catplay_mfi::MfiDeficeRef = Arc::new(UnusedMfi);
        let config = Arc::new(Config::default());
        let mut receiver = Receiver::new(monitor, mfi, config, None).with_bt_adapter("hci99");
        let mut info = InfoMessageResponse::default();
        receiver.on_info(&mut info).await;
        assert!(info.bluetooth_ids.is_empty());
        assert_eq!(serialized_info_bluetooth_ids(&info), None);
        let export = diagnostics.export();
        let log_text = export["log"]["text"].as_str().unwrap_or("");
        assert!(log_text.contains("hci99"), "expected adapter context in log: {log_text}");
    });
}

#[test]
fn phone_tuning_controls_local_audio_timing_and_advertised_video_rate() {
    let mut config = Config::default();
    config.playback.media_start_ms = 15;
    config.playback.speech_start_ms = 20;
    config.playback.voice_buffer_ms = 40;
    config.playback.max_video_fps = 24;
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config, None);
    assert_eq!(info.displays[0].max_fps, Some(24));
    assert_eq!(startup_latency(&config.playback, Role::Media), Duration::from_millis(15));
    assert_eq!(startup_latency(&config.playback, Role::Speech), Duration::from_millis(20));
}

#[test]
fn media_advertisement_never_reports_less_than_its_local_prebuffer() {
    let mut config = Config::default();
    config.playback.media_start_ms = 420;
    config.audio_latencies_ms.media.output = 0;
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config, None);
    let media = info
        .audio_latencies
        .iter()
        .find(|entry| entry.audio_type == Some(AudioType::Media))
        .unwrap();
    assert_eq!(
        catplay_plist::to_value(media)
            .unwrap()
            .as_dictionary()
            .unwrap()
            .get("outputLatencyMicros")
            .and_then(|v| v.as_unsigned_integer()),
        Some(420000)
    );
}
