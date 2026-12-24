use super::*;
use crate::diagnostics::Diagnostics;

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

struct UnusedMfi;
impl catplay_mfi::MfiDevice for UnusedMfi {
    fn protocol_major(&self) -> catplay_mfi::MfiResult<u8> {
        unreachable!()
    }
    fn read_certificate(&self) -> catplay_mfi::MfiResult<Vec<u8>> {
        unreachable!()
    }
    fn generate_challenge_response(&self, _: &[u8]) -> catplay_mfi::MfiResult<Vec<u8>> {
        unreachable!()
    }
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

#[derive(Default)]
struct MockSession {
    calls: std::sync::Mutex<Vec<catplay_carplay::modes::Resource>>,
    hid_reports: std::sync::Mutex<Vec<(String, Vec<u8>)>>,
    fail_on_call: usize,
    gate: tokio::sync::Mutex<()>,
    notify: tokio::sync::Notify,
}

impl MockSession {
    fn new(fail_on_call: usize) -> Arc<Self> {
        Arc::new(Self {
            fail_on_call,
            ..Default::default()
        })
    }

    fn take_calls(&self) -> Vec<catplay_carplay::modes::Resource> {
        self.calls.lock().unwrap().clone()
    }

    fn hid_reports(&self) -> Vec<(String, Vec<u8>)> {
        self.hid_reports.lock().unwrap().clone()
    }
}

#[async_trait]
impl catplay_carplay::carplay_rx::AirPlayReceiverHandle for MockSession {
    fn media_clock(&self) -> catplay_carplay::clock::MediaClockBox {
        unreachable!()
    }
    fn send_command(&self, command: catplay_carplay::msg::Command) -> RtspResult<catplay_carplay::rtsp_frame::RtspFuture> {
        if let catplay_carplay::msg::Command::HidSendReport(report) = command {
            self.hid_reports
                .lock()
                .unwrap()
                .push((report.uuid, report.hid_report.to_vec()));
            self.notify.notify_waiters();
        }
        let (queue, drain) = catplay_carplay::rtsp_frame::RtspQueue::new();
        drain.feed(catplay_carplay::rtsp_frame::RtspResponse::new(
            None,
            catplay_carplay::rtsp_frame::HttpStatus::Ok,
        ));
        Ok(queue.request(catplay_carplay::rtsp_frame::RtspRequest::new(
            catplay_carplay::rtsp_frame::RtspMethod::Post,
            "/command",
        )))
    }
    fn send_command_and_forget(&self, _: catplay_carplay::msg::Command) {}
    fn send_hid_report(&self, _: std::time::Instant, _: &catplay_carplay::msg::HidDevice, _: &[u8]) {}
    fn send_iap2(&self, _: catplay_csm::decoder::CsmPacketBox) {}
    fn request_keyframe(&self) {}
    fn request_display_keyframe(&self, _: &str) {}
    fn request_ui(&self, _: &str) {}
    fn close(&self, _: RtspError) {}
    fn iface(&self) -> &str {
        "wlan0"
    }
    fn is_wireless(&self) -> bool {
        true
    }
    fn is_car(&self) -> bool {
        true
    }
    fn is_mirroring(&self) -> bool {
        false
    }
    async fn change_modes(&self, _: ChangeModes) -> RtspResult<AirPlayModeState> {
        unreachable!()
    }
    async fn change_resource_mode(&self, resource: catplay_carplay::modes::Resource) -> RtspResult<AirPlayModeState> {
        let _guard = self.gate.lock().await;
        let idx = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(resource);
            calls.len()
        };
        self.notify.notify_waiters();
        if self.fail_on_call == idx {
            return Err(RtspError::Closed);
        }
        Ok(AirPlayModeState::default())
    }
    async fn change_app_state(&self, _: AppState) -> RtspResult<AirPlayModeState> {
        unreachable!()
    }
}

fn mode_state(phone_call: EntityEnum, speech_entity: EntityEnum, speech_mode: SpeechMode) -> AirPlayModeState {
    let mut state = AirPlayModeState::default();
    state.screen = catplay_carplay::modes::ResourceState::ControllerHas;
    state.main_audio = catplay_carplay::modes::ResourceState::ControllerHas;
    state.phone_call = phone_call;
    state.speech = catplay_carplay::modes::SpeechState {
        entity: speech_entity,
        mode: speech_mode,
    };
    state
}

fn car_with_receiver(diagnostics: Arc<Diagnostics>, session: Arc<MockSession>) -> (crate::proxy_rpc::car_manager::CarManager, Receiver) {
    let monitor = Monitor::new(diagnostics);
    let link = crate::proxy_rpc::car_manager::CarManager::new(Config::default());
    link.0.ready.store(true, std::sync::atomic::Ordering::Release);
    link.0.video_ready.store(true, std::sync::atomic::Ordering::Release);
    link.start_control(monitor.clone());
    let mut receiver = Receiver::new(monitor, Arc::new(UnusedMfi), Arc::new(Config::default()), link.control());
    receiver.init(session).unwrap();
    (link, receiver)
}

#[tokio::test(flavor = "current_thread")]
async fn phone_hangup_waits_100ms_and_borrows_once_without_take_or_play() {
    use catplay_carplay::modes::{ResourceID, ResourceTransferType};
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    let session = MockSession::new(0);
    let (link, mut receiver) = car_with_receiver(diagnostics.clone(), session.clone());
    receiver.on_initial_setup().await.unwrap();
    receiver.on_record().await.unwrap();

    // 1. Repeated idle and standalone Siri never trigger hangup recovery.
    for state in [
        mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None),
        mode_state(EntityEnum::None, EntityEnum::Controller, SpeechMode::Speaking),
        mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None),
    ] {
        receiver.on_modes(&state).await;
    }
    tokio::time::sleep(Duration::from_millis(140)).await;
    assert!(session.take_calls().is_empty());

    // 2. Real hangup (true -> false) waits ~100ms non-blockingly, then sends Borrow(UserInitiated, Anytime) -> Unborrow once.
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::timeout(
        Duration::from_millis(50),
        receiver.on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None)),
    )
    .await
    .expect("on_modes must not block for 100ms hangup delay");
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(session.take_calls().is_empty(), "must wait 100ms before Borrow");

    tokio::time::timeout(Duration::from_millis(300), async {
        while session.take_calls().len() < 2 {
            session.notify.notified().await;
        }
    })
    .await
    .expect("borrow_audio and unborrow_audio completed after 100ms");

    // Repeated idle after hangup does not re-trigger.
    receiver
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::sleep(Duration::from_millis(140)).await;

    let calls = session.take_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].resource_id, ResourceID::MainAudio);
    assert_eq!(calls[0].transfer_type, ResourceTransferType::Borrow);
    assert_eq!(calls[0].transfer_priority, Some(ResourceTransferPriority::UserInitiated));
    assert_eq!(calls[0].unborrow_constraint, Some(ResourceConstraint::Anytime));
    assert_eq!(calls[1].resource_id, ResourceID::MainAudio);
    assert_eq!(calls[1].transfer_type, ResourceTransferType::Unborrow);
    assert!(session.hid_reports().is_empty(), "hangup Borrow must not send HID Play");

    // Timeline distinguishes auto hangup source and borrow/unborrow steps.
    let tl = diagnostics.timeline_snapshot()["events"].clone();
    let events = tl.as_array().unwrap();
    assert!(events.iter().any(|e| {
        e["event"] == "main_audio.recovery"
            && e["fields"]["source"] == "hangup"
            && e["fields"]["step"] == "borrow_audio"
            && e["fields"]["ok"] == true
    }));
    assert!(events.iter().any(|e| {
        e["event"] == "main_audio.recovery"
            && e["fields"]["source"] == "hangup"
            && e["fields"]["step"] == "unborrow_audio"
            && e["fields"]["ok"] == true
    }));
    drop(link);
}

#[tokio::test(flavor = "current_thread")]
async fn new_call_or_disconnect_during_hangup_delay_cancels_auto_borrow() {
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    let session = MockSession::new(0);
    let (link, mut receiver) = car_with_receiver(diagnostics.clone(), session.clone());
    receiver.on_initial_setup().await.unwrap();
    receiver.on_record().await.unwrap();

    // New call starts within 100ms after hangup -> old auto-borrow cancelled.
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    receiver
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(session.take_calls().is_empty(), "new call must cancel pending hangup Borrow");

    // Disconnect within 100ms after hangup -> old auto-borrow cancelled.
    receiver
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    link.release_phone(1);
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert!(session.take_calls().is_empty(), "disconnect must cancel pending hangup Borrow");
}

#[tokio::test(flavor = "current_thread")]
async fn new_call_after_borrow_issued_still_unborrows_and_finished_task_never_logs_cancelled() {
    use catplay_carplay::modes::ResourceTransferType;
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    let session = MockSession::new(0);
    let (link, mut receiver) = car_with_receiver(diagnostics.clone(), session.clone());
    receiver.on_initial_setup().await.unwrap();
    receiver.on_record().await.unwrap();

    // Hold gate while 100ms elapses and borrow_audio enters flight.
    let guard = session.gate.lock().await;
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    receiver
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::sleep(Duration::from_millis(130)).await;
    // New call arrives while borrow_audio is in flight -> must NOT abort paired unborrow_audio.
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    drop(guard);

    tokio::time::timeout(Duration::from_secs(1), async {
        while session.take_calls().len() < 2 {
            session.notify.notified().await;
        }
    })
    .await
    .expect("in-flight borrow must complete its paired unborrow");
    let calls = session.take_calls();
    assert_eq!(calls[0].transfer_type, ResourceTransferType::Borrow);
    assert_eq!(calls[1].transfer_type, ResourceTransferType::Unborrow);

    // Wait for handle to finish, then start another call -> must NOT log bogus cancelled.
    tokio::time::sleep(Duration::from_millis(20)).await;
    receiver
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while session.take_calls().len() < 4 {
            session.notify.notified().await;
        }
    })
    .await
    .expect("second hangup borrow/unborrow completed");
    tokio::time::sleep(Duration::from_millis(20)).await;
    receiver
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    let tl = diagnostics.timeline_snapshot()["events"].clone();
    let events = tl.as_array().unwrap();
    assert!(
        !events.iter().any(|e| e["event"] == "main_audio.recovery" && e["fields"]["step"] == "cancelled"),
        "finished or in-flight task must not log cancelled: {events:?}"
    );
    drop(link);
}

#[tokio::test(flavor = "current_thread")]
async fn phone_switch_and_disconnect_do_not_trigger_hangup_recovery() {
    let diagnostics = Diagnostics::new();
    let session1 = MockSession::new(0);
    let (link, mut receiver1) = car_with_receiver(diagnostics.clone(), session1.clone());
    receiver1.on_initial_setup().await.unwrap();
    receiver1.on_record().await.unwrap();

    // Phone 1 is in an active call, then disconnects without ever sending phone_call=None.
    receiver1
        .on_modes(&mode_state(EntityEnum::Controller, EntityEnum::None, SpeechMode::None))
        .await;
    receiver1.shutdown().await;
    tokio::task::yield_now().await;
    assert!(session1.take_calls().is_empty());

    // Phone 2 connects and starts with idle phone_call=None.
    let session2 = MockSession::new(0);
    let mut receiver2 = Receiver::new(
        Monitor::new(diagnostics),
        Arc::new(UnusedMfi),
        Arc::new(Config::default()),
        link.control(),
    );
    receiver2.init(session2.clone()).unwrap();
    receiver2.on_initial_setup().await.unwrap();
    receiver2.on_record().await.unwrap();
    receiver2
        .on_modes(&mode_state(EntityEnum::None, EntityEnum::None, SpeechMode::None))
        .await;
    tokio::task::yield_now().await;
    assert!(session2.take_calls().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn manual_take_and_borrow_recovery_are_serialized_and_complete_after_http_drop() {
    let diagnostics = Diagnostics::new();
    let monitor = Monitor::new(diagnostics.clone());
    let session = MockSession::new(0);
    let (link, mut receiver) = car_with_receiver(diagnostics.clone(), session.clone());
    receiver.on_initial_setup().await.unwrap();
    receiver.on_record().await.unwrap();

    // Hold the gate so manual Borrow holds the lock while Take is rejected cleanly.
    let guard = session.gate.lock().await;
    let first = link.diagnostic_borrow_main_audio(&monitor);
    tokio::pin!(first);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut first).await.is_err());

    let busy = link.diagnostic_recover_main_audio(&monitor).await.unwrap_err();
    assert!(busy.to_string().contains("已有 CarPlay 主音频恢复正在运行"), "{busy}");
    drop(guard);

    first.await.expect("manual borrow/unborrow completed");
    let calls = session.take_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].transfer_type, catplay_carplay::modes::ResourceTransferType::Borrow);
    assert_eq!(calls[1].transfer_type, catplay_carplay::modes::ResourceTransferType::Unborrow);

    // Dropping the HTTP waiter mid-flight does not abort untake_audio.
    let guard = session.gate.lock().await;
    let manual = link.diagnostic_recover_main_audio(&monitor);
    assert!(tokio::time::timeout(Duration::from_millis(50), manual).await.is_err());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(1), async {
        while session.take_calls().len() < 4 {
            session.notify.notified().await;
        }
    })
    .await
    .expect("manual take/untake completed even after HTTP waiter dropped");
}

#[tokio::test(flavor = "current_thread")]
async fn recovery_logs_errors_with_context_for_borrow_and_take() {
    let diagnostics = Diagnostics::new();
    let monitor = Monitor::new(diagnostics.clone());
    let session = MockSession::new(1);
    let (link, mut receiver) = car_with_receiver(diagnostics.clone(), session.clone());
    receiver.on_initial_setup().await.unwrap();
    receiver.on_record().await.unwrap();

    let err = link.diagnostic_borrow_main_audio(&monitor).await.unwrap_err();
    assert!(err.to_string().contains("BorrowMainAudio"), "{err}");
    let log_text = diagnostics.export()["log"]["text"].as_str().unwrap_or("").to_string();
    assert!(log_text.contains("BorrowMainAudio MainAudio (manual)"), "{log_text}");

    // Failed untake_audio via manual action logs manual context.
    let session2 = MockSession::new(2);
    let (link2, mut receiver2) = car_with_receiver(diagnostics.clone(), session2.clone());
    receiver2.on_initial_setup().await.unwrap();
    receiver2.on_record().await.unwrap();
    let err = link2.diagnostic_recover_main_audio(&monitor).await.unwrap_err();
    assert!(err.to_string().contains("UntakeMainAudio"), "{err}");
    let log_text = diagnostics.export()["log"]["text"].as_str().unwrap_or("").to_string();
    assert!(log_text.contains("UntakeMainAudio MainAudio (manual)"), "{log_text}");
}
