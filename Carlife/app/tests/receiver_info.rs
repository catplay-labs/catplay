use super::*;
#[test]
fn oem_mac_is_optional_and_latency_units_are_microseconds() {
    let mut config = Config::default();
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config);
    assert!(
        info.audio_formats
            .iter()
            .any(|f| f.audio_type == Some(AudioType::Telephony))
    );
    assert!(
        catplay_plist::to_value(&info)
            .unwrap()
            .as_dictionary()
            .unwrap()
            .get("bluetoothIDs")
            .is_none()
    );
    config.oem_bt_mac = "aa:bb:cc:dd:ee:ff".into();
    config.audio_latencies_ms.telephony.output = 123;
    configure_info(&mut info, &config);
    assert_eq!(info.bluetooth_ids, vec!["AA:BB:CC:DD:EE:FF"]);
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
fn phone_tuning_controls_local_audio_timing_and_advertised_video_rate() {
    let mut config = Config::default();
    config.playback.media_start_ms = 15;
    config.playback.speech_start_ms = 20;
    config.playback.voice_buffer_ms = 40;
    config.playback.max_video_fps = 24;
    let mut info = InfoMessageResponse::default();
    configure_info(&mut info, &config);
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
    configure_info(&mut info, &config);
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
