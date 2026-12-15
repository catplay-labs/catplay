use super::*;

#[tokio::test]
async fn hangup_withdraws_a_microphone_start_blocked_by_the_fifo() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[55; 320]);
    call.on_event(Start);
    h.drive();
    vr_call_init(&mut h).await;
    h.drive();
    audio(&mut h, id::VR_DATA).await;

    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    fill_commands(&h, 8);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    h.drive();
    assert!(link.arbiter().voice().retry.is_some());
    call.on_event(Stop);
    drop(mic);
    tokio::task::yield_now().await;
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    vr_call_end(&mut h).await;
}

#[tokio::test]
async fn offline_hangup_leaves_no_call_to_start_on_connect() {
    let link = CarManager::new(Config::default());
    link.record_phone(1);
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    assert!(link.arbiter().media().blocked);
    drop(mic);
    assert!(!link.arbiter().media().blocked);
    let _peer = Peer::connect(&link).await;
    link.drive_audio().unwrap();
    assert!(!link.arbiter().voice().calls.busy());
}

#[tokio::test]
async fn ch3_startup_keeps_the_packet_crossing_the_delay_threshold() {
    let mut config = Config {
        telephony_mode: TelephonyMode::DuplexCh3Ch5,
        ..Default::default()
    };
    config.playback.telephony_start_ms = 90;
    let mut h = Hu::configured(config).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[71; 1600]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::MEDIA_INIT).await;
    for i in 0..5 {
        h.drive();
        let packet = audio(&mut h, id::MEDIA_DATA).await;
        assert_eq!(packet.timestamp_ms, Some(i * 20));
        assert_eq!(packet.body.len(), 3840);
    }
    assert_eq!(
        h.link
            .audio(Role::Telephony)
            .dropped
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(h.link.audio(Role::Telephony).padded.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn cancelled_recorder_still_releases_preempted_half_duplex_siri() {
    let mut h = Hu::configured(Config::default()).await;
    h.listen(2).await;
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    drop(mic);
    h.drive();
    audio(&mut h, id::MIC_RECORD_END).await;
    audio(&mut h, id::NAVI_TTS_INIT).await;
    h.drive();
    audio(&mut h, id::NAVI_TTS_END).await;
    h.call_done().await;
    assert!(!link.microphone_active());
}
