use super::*;
use std::sync::RwLock;
use std::{
    fs,
    sync::atomic::{AtomicU64, Ordering},
};
use tokio::net::{TcpListener, TcpStream};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = PathBuf::from(format!(
            "/tmp/lycarplay-web-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn state(path: PathBuf) -> (Arc<WebState>, mpsc::Receiver<DiagnosticAction>, Arc<AtomicU64>) {
    let (actions, receiver) = mpsc::channel(8);
    let erased = Arc::new(AtomicU64::new(0));
    let count = erased.clone();
    (
        Arc::new(WebState {
            next_call: watch::Sender::new(TelephonyMode::default()),
            next_hangup_recovery: watch::Sender::new(HangupRecoveryConfig::default()),
            applied_config: Config::default(),
            config: Arc::new(RwLock::new(Config::default())),
            config_path: path,
            ram_only: false,
            diagnostics: Diagnostics::new(),
            hu_sample: Arc::new(|| None),
            erase_pairings: Arc::new(move || {
                let count = count.clone();
                Box::pin(async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(2)
                })
            }),
            actions,
        }),
        receiver,
        erased,
    )
}
fn request(method: &str, path: &str, body: Option<&Value>) -> Vec<u8> {
    let body = body
        .map(|value| serde_json::to_vec(value).unwrap())
        .unwrap_or_default();
    let mut bytes = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    bytes.extend_from_slice(&body);
    bytes
}
async fn exchange(state: Arc<WebState>, request: Vec<u8>) -> Vec<u8> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        handle_client(socket, state).await.unwrap();
    });
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(&request).await.unwrap();
    client.shutdown().await.unwrap();
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).await.unwrap();
    server.await.unwrap();
    bytes
}
fn status(bytes: &[u8]) -> u16 {
    let end = bytes.windows(2).position(|bytes| bytes == b"\r\n").unwrap();
    std::str::from_utf8(&bytes[..end])
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap()
}
fn body(bytes: &[u8]) -> &[u8] {
    &bytes[bytes.windows(4).position(|v| v == b"\r\n\r\n").unwrap() + 4..]
}
fn value(bytes: &[u8]) -> Value {
    serde_json::from_slice(body(bytes)).unwrap()
}

#[tokio::test]
async fn diagnostics_export_is_data_only_and_does_not_enqueue_hardware_actions() {
    let dir = TempDir::new();
    let (state, mut actions, _) = state(dir.0.join("config.toml"));
    state.diagnostics.set_debug(true);
    state.diagnostics.control("HU->MD", 65540, &[0x42]);
    for _ in 0..100 {
        state.diagnostics.control("HU->MD", 65541, &[1; 24]);
    }
    let response = exchange(state.clone(), request("GET", "/carlife/api/diagnostics", None)).await;
    assert_eq!(status(&response), 200);
    assert!(body(&response).len() <= EXPORT_BUDGET);
    let export = value(&response);
    assert_eq!(export["schema_version"], 1);
    assert_eq!(export["timeline_available"], true);
    state.diagnostics.set_debug(false);
    let timeline = exchange(state.clone(), request("GET", "/carlife/api/timeline", None)).await;
    assert_eq!(status(&timeline), 200);
    assert_eq!(value(&timeline)["events"][1]["event"], "capture.stop");
    assert!(
        export["protocol"]["text"]
            .as_str()
            .unwrap()
            .contains("msg_id=65540")
    );
    assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    let response = exchange(state, request("POST", "/carlife/api/diagnostics", Some(&json!({})))).await;
    assert_eq!(status(&response), 404);
}

#[tokio::test]
async fn car_test_marker_is_bounded_and_present_in_status() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    let response = exchange(
        state.clone(),
        request(
            "POST",
            "/carlife/api/diag/mark",
            Some(&json!({"label":"Siri ended; media resumed"})),
        ),
    )
    .await;
    assert_eq!(status(&response), 200);
    assert_eq!(value(&response)["recorded"], true);
    assert!(
        state.diagnostics.status()["log_tail"]
            .as_str()
            .unwrap()
            .contains("Siri ended; media resumed")
    );
    let response = exchange(state.clone(), request("GET", "/carlife/api/status", None)).await;
    assert_eq!(status(&response), 200);
    assert!(
        value(&response)["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| { event["event"] == "car_test_marker" && event["label"] == "Siri ended; media resumed" })
    );
    for label in [String::new(), "x".repeat(241), "line\nbreak".into()] {
        assert_eq!(
            status(
                &exchange(
                    state.clone(),
                    request("POST", "/carlife/api/diag/mark", Some(&json!({"label":label})))
                )
                .await
            ),
            400
        );
    }
}

#[test]
fn headers_reject_smuggling_cross_origin_and_unbounded_requests() {
    let invalid = [
        (
            "POST /carlife/api/status HTTP/1.1\r\nHost: box\r\nOrigin: http://evil\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n",
            403,
        ),
        (
            "POST /carlife/api/status HTTP/1.1\r\nHost: box\r\nOrigin: null\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n",
            403,
        ),
        (
            "POST /carlife/api/status HTTP/1.1\r\nHost: box\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n",
            415,
        ),
        (
            "POST /carlife/api/status HTTP/1.1\r\nHost: box\r\nContent-Type: application/json\r\n\r\n",
            411,
        ),
        (
            "POST /carlife/api/status HTTP/1.1\r\nHost: box\r\nContent-Length: 16385\r\n\r\n",
            413,
        ),
        ("GET / HTTP/1.1\r\nHost: box\r\nTransfer-Encoding: chunked\r\n\r\n", 400),
        ("GET / HTTP/1.1\r\nHost: box\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n", 400),
        ("GET / HTTP/1.1\r\nHost: box\r\nHost: box\r\n\r\n", 400),
        ("GET / HTTP/1.1\r\nHost : box\r\n\r\n", 400),
        ("GET / HTTP/1.1\r\nHost: box\r\nContent-Length: 1\r\n\r\n", 400),
    ];
    for (headers, expected) in invalid {
        assert_eq!(parse_headers(headers).err().unwrap().status, expected, "{headers}");
    }
    assert!(parse_headers("POST /carlife/api/restart HTTP/1.1\r\nHost: BOX:80\r\nOrigin: http://box\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 2\r\n\r\n").is_ok());
    let headers = format!("GET / HTTP/1.1\r\nHost: box\r\n{}\r\n", "X-Test: 1\r\n".repeat(33));
    assert_eq!(parse_headers(&headers).err().unwrap().status, 431);
}

#[tokio::test]
async fn actual_socket_enforces_header_body_and_route_bounds() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    let large = format!("GET / HTTP/1.1\r\nHost: box\r\nX-Large: {}\r\n\r\n", "x".repeat(MAX_HEADERS));
    assert_eq!(status(&exchange(state.clone(), large.into_bytes()).await), 431);
    let incomplete =
        b"POST /carlife/api/status HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 20\r\n\r\n{}";
    assert_eq!(status(&exchange(state.clone(), incomplete.to_vec()).await), 400);
    assert_eq!(
        status(&exchange(state.clone(), request("GET", "/../../etc/passwd", None)).await),
        404
    );
    assert_eq!(
        status(&exchange(state.clone(), request("GET", "/carlife/api/status", None)).await),
        200
    );
    let panel = exchange(state, request("GET", "/carlife/", None)).await;
    assert_eq!(status(&panel), 404);
    assert!(value(&panel)["error"].is_string());
}

#[tokio::test]
async fn debug_is_ram_only_config_is_atomic_and_invalid_mutations_leave_state_unchanged() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    let debug = exchange(
        state.clone(),
        request("POST", "/carlife/api/status", Some(&json!({"debug_mode":true}))),
    )
    .await;
    assert_eq!(status(&debug), 200);
    assert!(state.diagnostics.debug_enabled());
    assert!(!state.config_path.exists());
    let invalid = exchange(
        state.clone(),
        request("POST", "/carlife/api/status", Some(&json!({"debug_mode":false,"unknown":1}))),
    )
    .await;
    assert_eq!(status(&invalid), 400);
    assert!(state.diagnostics.debug_enabled());
    let mut replacement = serde_json::to_value(Config::default()).unwrap();
    replacement["ssid"] = json!("new-hotspot");
    replacement["audio_latencies_ms"]["nav"]["output"] = json!(42);
    let result = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await;
    assert_eq!(status(&result), 200);
    assert_eq!(value(&result)["changed"], true);
    assert_eq!(value(&result)["requires_restart"], true);
    let repeated = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await;
    assert_eq!(value(&repeated)["changed"], false);
    assert_eq!(value(&repeated)["requires_restart"], true);
    assert_eq!(state.config.read().expect("config poisoned").ssid, "new-hotspot");
    assert_eq!(
        state
            .config
            .read()
            .expect("config poisoned")
            .audio_latencies_ms
            .nav
            .output_micros(),
        42000
    );
    let disk = fs::read(&state.config_path).unwrap();
    assert!(!String::from_utf8_lossy(&disk).contains("debug_mode"));
    let result = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await;
    assert_eq!(value(&result)["changed"], false);
    replacement["ssid"] = json!("bad\ninjection");
    assert_eq!(
        status(&exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await),
        400
    );
    assert_eq!(state.config.read().expect("config poisoned").ssid, "new-hotspot");
    assert_eq!(fs::read(&state.config_path).unwrap(), disk);
    replacement["ssid"] = json!("fine");
    replacement["debug_mode"] = json!(true);
    assert_eq!(
        status(&exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await),
        400
    );
}

#[tokio::test]
async fn only_saved_call_modes_are_published_without_restarting() {
    let dir = TempDir::new();
    let (server, _, _) = state(dir.0.join("config.toml"));
    let mut desired = serde_json::to_value(Config::default()).unwrap();
    for mode in [TelephonyMode::DuplexCh3Ch5, TelephonyMode::DownlinkOnly, TelephonyMode::Auto] {
        desired["telephony_mode"] = json!(mode);
        let response = exchange(server.clone(), request("POST", "/carlife/api/config", Some(&desired))).await;
        assert_eq!(status(&response), 200);
        assert_eq!(value(&response)["requires_restart"], false);
        assert_eq!(value(&response)["live_fields"], json!(["telephony_mode", "hangup_recovery"]));
        assert_eq!(*server.next_call.borrow(), mode);
        assert_eq!(server.applied_config.telephony_mode, TelephonyMode::Auto);
    }
    desired["telephony_mode"] = json!("muted");
    desired["ch4_sample_rate"] = json!(0);
    assert_eq!(
        status(&exchange(server.clone(), request("POST", "/carlife/api/config", Some(&desired))).await),
        400
    );
    assert_eq!(*server.next_call.borrow(), TelephonyMode::Auto);
}

#[tokio::test]
async fn hangup_recovery_persists_validates_and_hot_reloads_without_restart() {
    let dir = TempDir::new();
    let path = dir.0.join("config.toml");
    let (server, _, _) = state(path.clone());
    let mut desired = serde_json::to_value(Config::default()).unwrap();
    for (mode, delay_ms) in [("off", 0), ("take", 2500), ("borrow", 5000)] {
        desired["hangup_recovery"] = json!({"mode": mode, "delay_ms": delay_ms});
        let response = exchange(server.clone(), request("POST", "/carlife/api/config", Some(&desired))).await;
        assert_eq!(status(&response), 200);
        let body = value(&response);
        assert_eq!(body["requires_restart"], false);
        assert_eq!(body["live_fields"], json!(["telephony_mode", "hangup_recovery"]));
        assert_eq!(body["config"]["hangup_recovery"]["mode"], mode);
        assert_eq!(body["config"]["hangup_recovery"]["delay_ms"], delay_ms);
        let live = *server.next_hangup_recovery.borrow();
        assert_eq!(live.mode.as_str(), mode);
        assert_eq!(live.delay_ms, delay_ms);
        let loaded = Config::load(&path, false).unwrap();
        assert_eq!(loaded.hangup_recovery, live);
    }
    let before = *server.next_hangup_recovery.borrow();
    desired["hangup_recovery"] = json!({"mode": "take", "delay_ms": 5001});
    assert_eq!(
        status(&exchange(server.clone(), request("POST", "/carlife/api/config", Some(&desired))).await),
        400
    );
    assert_eq!(*server.next_hangup_recovery.borrow(), before);
}

#[tokio::test]
async fn recover_main_audio_route_accepts_take_borrow_and_default_and_removes_borrow_route() {
    let dir = TempDir::new();
    let (server, mut actions, _) = state(dir.0.join("config.toml"));

    for (body, expected) in [
        (json!({"mode": "take"}), MainAudioRecoveryAction::Take),
        (json!({"mode": "borrow"}), MainAudioRecoveryAction::Borrow),
        (json!({}), MainAudioRecoveryAction::Take),
    ] {
        let server_clone = server.clone();
        let req = request("POST", "/carlife/api/diag/recover_main_audio", Some(&body));
        let task = tokio::spawn(async move { exchange(server_clone, req).await });
        match actions.recv().await.expect("DiagnosticAction queued") {
            DiagnosticAction::RecoverMainAudio { mode, reply } => {
                assert_eq!(mode, expected);
                reply.send(Ok(json!({"ok": true, "mode": mode.as_str()}))).unwrap();
            }
            _ => panic!("expected RecoverMainAudio"),
        }
        let response = task.await.unwrap();
        assert_eq!(status(&response), 200);
        assert_eq!(value(&response)["mode"], expected.as_str());
    }

    assert_eq!(
        status(
            &exchange(
                server.clone(),
                request("POST", "/carlife/api/diag/recover_main_audio", Some(&json!({"mode": "off"})))
            )
            .await
        ),
        400
    );
    assert_eq!(
        status(
            &exchange(
                server,
                request("POST", "/carlife/api/diag/borrow_main_audio", Some(&json!({})))
            )
            .await
        ),
        404
    );
}

#[tokio::test]
async fn siri_channel_is_saved_independently_and_applied_only_after_reload() {
    let dir = TempDir::new();
    let path = dir.0.join("config.toml");
    let (mut server, _, _) = state(path.clone());
    for (active, next) in [("auto", "ch4"), ("ch4", "ch5_duplex"), ("ch5_duplex", "ch5"), ("ch5", "auto")] {
        let get = request("GET", "/carlife/api/config", None);
        let get_status = request("GET", "/carlife/api/status", None);
        let mut desired = value(&exchange(server.clone(), get.clone()).await);
        assert_eq!(desired["siri_reply_channel"], active);
        desired["siri_reply_channel"] = json!(next);
        let response = exchange(server.clone(), request("POST", "/carlife/api/config", Some(&desired))).await;
        assert_eq!(status(&response), 200);
        let saved = value(&response);
        assert_eq!(saved["config"], desired);
        assert_eq!(saved["requires_restart"], true);
        assert_eq!(saved["network_requires_system_apply"], false);
        assert_eq!(value(&exchange(server.clone(), get.clone()).await), desired);
        let live = value(&exchange(server.clone(), get_status.clone()).await);
        assert_eq!(live["sections"]["configuration"]["applied_siri_reply_channel"], active);

        let mut invalid = desired.clone();
        invalid["siri_reply_channel"] = json!("ch3");
        let rejected = exchange(server.clone(), request("POST", "/carlife/api/config", Some(&invalid))).await;
        assert_eq!(status(&rejected), 400);
        assert_eq!(value(&exchange(server.clone(), get).await), desired);
        let loaded = Config::load(&path, false).unwrap();
        let mut expected = desired;
        expected["password"] = json!(Config::default().password);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), expected);

        server = state(path.clone()).0;
        Arc::get_mut(&mut server).unwrap().applied_config = loaded.clone();
        *server.config.write().unwrap() = loaded;
        let restarted = value(&exchange(server.clone(), get_status).await);
        assert_eq!(restarted["sections"]["configuration"]["applied_siri_reply_channel"], next);
    }
}

#[tokio::test]
async fn failed_config_write_does_not_publish_memory_state() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.clone()); // A directory cannot be replaced by a config file.
    let mut replacement = serde_json::to_value(Config::default()).unwrap();
    replacement["ssid"] = json!("must-not-be-published");
    let result = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&replacement))).await;
    assert_eq!(status(&result), 500);
    assert_eq!(state.config.read().expect("config poisoned").ssid, Config::default().ssid);
}

#[tokio::test]
async fn restart_is_an_explicit_system_managed_receipt_without_a_process_action() {
    let dir = TempDir::new();
    let (state, _, erased) = state(dir.0.join("config.toml"));
    assert_eq!(
        status(
            &exchange(
                state.clone(),
                request("POST", "/carlife/api/restart", Some(&json!({"shell":"reboot"})))
            )
            .await
        ),
        400
    );
    let response = exchange(state, request("POST", "/carlife/api/restart", Some(&json!({})))).await;
    assert_eq!(status(&response), 200);
    assert_eq!(
        value(&response),
        json!({"requires_restart":true,"managed_by":"system","restart_uri":"/system/api/app/restart"})
    );
    assert_eq!(erased.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn factory_reset_completes_file_and_bluez_actions_before_requiring_system_restart() {
    for erase in [false, true] {
        let dir = TempDir::new();
        let (mut state, _, erased) = state(dir.0.join("config.toml"));
        let config = Config {
            persist_dir: dir.0.join("persist"),
            telephony_mode: crate::config::TelephonyMode::Muted,
            siri_reply_channel: crate::config::SiriReplyChannel::Ch4,
            ..Config::default()
        };
        config.save(&state.config_path, false).unwrap();
        Arc::get_mut(&mut state).unwrap().applied_config = config.clone();
        *Arc::get_mut(&mut state).unwrap().config.write().unwrap() = config.clone();
        fs::create_dir_all(&config.persist_dir).unwrap();
        for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "catplay_last_connect.txt"] {
            fs::write(config.persist_dir.join(name), b"paired").unwrap();
        }
        let response = exchange(
            state.clone(),
            request("POST", "/carlife/api/factory-reset", Some(&json!({"erase_pairings":erase}))),
        )
        .await;
        assert_eq!(status(&response), 200);
        let result = value(&response);
        assert_eq!(result["restored"], true);
        assert_eq!(result["requires_restart"], true);
        assert_eq!(erased.load(Ordering::Relaxed), u64::from(erase));
        assert_eq!(result["bluetooth_pairings_removed"], if erase { 2 } else { 0 });
        let restored = Config::load(&state.config_path, false).unwrap();
        assert_eq!(restored.telephony_mode, Config::default().telephony_mode);
        assert_eq!(restored.siri_reply_channel, crate::config::SiriReplyChannel::Auto);
        for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "catplay_last_connect.txt"] {
            assert_eq!(config.persist_dir.join(name).exists(), !erase);
        }
    }
}
#[tokio::test]
async fn failed_bluez_reset_does_not_report_success_or_overwrite_configuration() {
    let dir = TempDir::new();
    let (mut state, _, _) = state(dir.0.join("config.toml"));
    let config = Config::default();
    config.save(&state.config_path, false).unwrap();
    let before = fs::read(&state.config_path).unwrap();
    Arc::get_mut(&mut state).unwrap().erase_pairings = Arc::new(|| Box::pin(async { Err("BlueZ RemoveDevice test failure".into()) }));
    let response = exchange(
        state.clone(),
        request("POST", "/carlife/api/factory-reset", Some(&json!({"erase_pairings":true}))),
    )
    .await;
    assert_eq!(status(&response), 500);
    assert!(
        value(&response)["error"]
            .as_str()
            .unwrap()
            .contains("BlueZ")
    );
    assert_eq!(fs::read(&state.config_path).unwrap(), before);
}

#[tokio::test]
async fn diagnostics_forward_real_action_results_and_return_unattached_error() {
    let dir = TempDir::new();
    let (state, mut actions, _restart) = state(dir.0.join("config.toml"));
    let hardware = tokio::spawn(async move {
        match actions.recv().await.unwrap() {
            DiagnosticAction::DuplexTest { reply } => reply.send(Err("CarLife is not attached".into())).unwrap(),
            _ => panic!("wrong diagnostic action"),
        }
        match actions.recv().await.unwrap() {
            DiagnosticAction::TestHud { reply } => reply
                .send(Ok(json!({"source":"test-fixture","sent_messages":3})))
                .unwrap(),
            _ => panic!("wrong diagnostic action"),
        }
        match actions.recv().await.unwrap() {
            DiagnosticAction::RecordCh5 { reply } => reply.send(Ok(b"RIFF-test-fixture-WAVE".to_vec())).unwrap(),
            _ => panic!("wrong diagnostic action"),
        }
    });
    let duplex = exchange(state.clone(), request("POST", "/carlife/api/diag/ch4_ch5_duplex", Some(&json!({})))).await;
    assert_eq!(status(&duplex), 409);
    assert!(
        value(&duplex)["error"]
            .as_str()
            .unwrap()
            .contains("CarLife is not attached")
    );
    let hud = exchange(state.clone(), request("POST", "/carlife/api/diag/test_hud", Some(&json!({})))).await;
    assert_eq!(status(&hud), 200);
    assert_eq!(value(&hud)["source"], "test-fixture");
    let wav = exchange(state.clone(), request("GET", "/carlife/api/diag/record_ch5.wav", None)).await;
    assert_eq!(status(&wav), 200);
    assert_eq!(body(&wav), b"RIFF-test-fixture-WAVE");
    assert!(String::from_utf8_lossy(&wav).contains("attachment; filename=\"ch5-5s.wav\""));
    hardware.await.unwrap();
    let result = exchange(state, request("POST", "/carlife/api/diag/test_hud", Some(&json!({})))).await;
    assert_eq!(status(&result), 409);
}

#[tokio::test]
async fn media_mic_and_cancel_forward_separate_actions_on_the_duplex_route() {
    async fn next_action(actions: &mut mpsc::Receiver<DiagnosticAction>) -> DiagnosticAction {
        timeout(Duration::from_secs(2), actions.recv())
            .await
            .unwrap()
            .unwrap()
    }
    const PATH: &str = "/carlife/api/diag/ch4_ch5_duplex";
    let dir = TempDir::new();
    let (state, mut actions, _) = state(dir.0.join("config.toml"));
    let post = |mode: &str, id: &str| {
        let body = json!({"mode":mode,"probe_id":id});
        tokio::spawn(exchange(state.clone(), request("POST", PATH, Some(&body))))
    };
    let probe = post("media_mic", "test-1");
    let DiagnosticAction::AudioProbe { mode, probe_id, reply } = next_action(&mut actions).await else {
        panic!("expected audio probe");
    };
    assert_eq!(mode, AudioProbe::MediaMic);
    assert_eq!(probe_id, "test-1");
    reply
        .send(Ok(json!({"mode":mode,"written_packets":42})))
        .unwrap();
    let response = probe.await.unwrap();
    assert_eq!(status(&response), 200);
    assert_eq!(value(&response), json!({"mode":"media_mic","written_packets":42}));

    let probe = post("media_mic", "current");
    let DiagnosticAction::AudioProbe {
        probe_id, reply: running, ..
    } = next_action(&mut actions).await
    else {
        panic!("expected running probe");
    };
    assert_eq!(probe_id, "current");
    let stale = post("cancel", "previous");
    let DiagnosticAction::CancelProbe { probe_id, reply } = next_action(&mut actions).await else {
        panic!("expected stale stop action");
    };
    assert_eq!(probe_id, "previous");
    reply.send(Err("probe ID mismatch".into())).unwrap();
    assert_eq!(status(&stale.await.unwrap()), 409);

    let cancel = post("cancel", "current");
    let DiagnosticAction::CancelProbe { probe_id, reply } = next_action(&mut actions).await else {
        panic!("expected explicit stop action");
    };
    assert_eq!(probe_id, "current");
    reply.send(Ok(json!({"stop_requested":true}))).unwrap();
    let cancel = cancel.await.unwrap();
    running.send(Err("probe interrupted".into())).unwrap();
    assert_eq!(status(&cancel), 200);
    assert_eq!(value(&cancel)["stop_requested"], true);
    let interrupted = probe.await.unwrap();
    assert_eq!(status(&interrupted), 409);
    assert!(
        value(&interrupted)["error"]
            .as_str()
            .unwrap()
            .contains("probe interrupted")
    );
}

#[tokio::test]
async fn invalid_probe_requests_never_start_a_hardware_test() {
    let dir = TempDir::new();
    let (state, mut actions, _) = state(dir.0.join("config.toml"));
    for body in [
        json!({"mode":"release_vr","probe_id":"id"}),
        json!({"mode":"tts_first","probe_id":"id"}),
        json!({"mode":"unknown","probe_id":"id"}),
        json!({"mode":null,"probe_id":"id"}),
        json!({"mode":{"media_mic":null},"probe_id":"id"}),
        json!({"mode":"media_mic","probe_id":"id","other":1}),
        json!({"mode":"cancel","probe_id":"id","other":1}),
        json!({"probe_id":"id"}),
        json!({"mode":"media_mic"}),
        json!({"mode":"cancel"}),
        json!({"mode":"media_mic","probe_id":null}),
        json!({"mode":"media_mic","probe_id":1}),
        json!({"mode":"cancel","probe_id":""}),
        json!({"mode":"media_mic","probe_id":"  "}),
        json!({"mode":"cancel","probe_id":"x".repeat(65)}),
        json!({"other":"media_mic"}),
        json!([]),
    ] {
        let result = exchange(state.clone(), request("POST", "/carlife/api/diag/ch4_ch5_duplex", Some(&body))).await;
        assert_eq!(status(&result), 400, "unexpected response for {body}");
    }
    assert!(matches!(actions.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn action_queue_and_reply_deadline_are_bounded() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    for _ in 0..8 {
        let (reply, _rx) = oneshot::channel();
        enqueue(&state, DiagnosticAction::TestHud { reply }).unwrap();
    }
    let (reply, _rx) = oneshot::channel();
    assert_eq!(
        enqueue(&state, DiagnosticAction::TestHud { reply })
            .err()
            .unwrap()
            .status,
        503
    );
    let (sender, receiver) = oneshot::channel::<AppResult<Value>>();
    let started = Instant::now();
    let result = action_reply(receiver).await;
    assert_eq!(result.err().unwrap().status, 504);
    assert!(started.elapsed() >= ACTION_TIMEOUT);
    assert!(sender.is_closed());
}
use std::time::Instant;

#[tokio::test]
async fn incomplete_request_times_out_instead_of_holding_a_client_slot() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        handle_client(socket, state).await.unwrap();
    });
    let mut client = TcpStream::connect(addr).await.unwrap();
    client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    let mut bytes = Vec::new();
    let started = Instant::now();
    client.read_to_end(&mut bytes).await.unwrap();
    server.await.unwrap();
    assert_eq!(status(&bytes), 408);
    assert!(started.elapsed() >= READ_TIMEOUT);
}

#[tokio::test]
async fn server_limits_concurrent_clients_to_four() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, receiver) = watch::channel(false);
    let server = tokio::spawn(serve(listener, state, receiver));
    let mut held = Vec::new();
    for _ in 0..4 {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        socket.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        held.push(socket);
        tokio::task::yield_now().await;
    }
    let mut fifth = TcpStream::connect(addr).await.unwrap();
    let mut response = Vec::new();
    timeout(Duration::from_secs(1), fifth.read_to_end(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status(&response), 503);
    shutdown.send(true).unwrap();
    server.await.unwrap().unwrap();
    drop(held);
}

#[tokio::test]
async fn static_pages_and_system_archives_are_not_served_by_the_application() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    for path in [
        "/carlife/",
        "/carlife/assets/common.js",
        "/carlife/api/diag/bundle.tar.gz",
        "/system/api/diagnostics/bundle.tar.gz",
    ] {
        let response = exchange(state.clone(), request("GET", path, None)).await;
        assert_eq!(status(&response), 404, "{path}");
        assert!(value(&response)["error"].is_string());
    }
    let response = exchange(state, request("GET", "/carlife/api/status", None)).await;
    assert_eq!(status(&response), 200);
}

#[tokio::test]
async fn carlife_settings_do_not_echo_or_reset_the_saved_wifi_password() {
    let dir = TempDir::new();
    let (state, _, _) = state(dir.0.join("config.toml"));
    let password = "private-wifi-sentinel";
    state.config.write().unwrap().password = password.into();
    let mut desired = value(&exchange(state.clone(), request("GET", "/carlife/api/config", None)).await);
    assert!(desired.get("password").is_none());
    desired["siri_reply_channel"] = json!("ch4");
    let saved = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&desired))).await;
    assert_eq!(status(&saved), 200);
    assert_eq!(value(&saved)["config"], desired);
    assert!(!value(&saved).to_string().contains(password));
    assert_eq!(Config::load(&state.config_path, false).unwrap().password, password);
}

#[tokio::test]
async fn saved_network_request_reports_current_network_and_requires_system_apply() {
    let dir = TempDir::new();
    let (state, _, _) = state(dir.0.join("config.toml"));
    let mut desired = serde_json::to_value(Config::default()).unwrap();
    desired["ssid"] = json!("Pending-network");
    let response = exchange(state.clone(), request("POST", "/carlife/api/config", Some(&desired))).await;
    assert_eq!(status(&response), 200);
    let reply = value(&response);
    assert_eq!(reply["network_requires_system_apply"], true);
    assert_eq!(reply["requires_restart"], false);
    assert_eq!(reply["applied_network"]["ssid"], Config::default().ssid);
    assert_eq!(reply["config"]["ssid"], "Pending-network");
    assert_eq!(state.applied_config.ssid, Config::default().ssid);
    assert!(reply["applied_network"].get("password").is_none());
}

#[tokio::test]
async fn factory_reset_erases_applied_pairing_files_when_directory_change_is_pending() {
    let dir = TempDir::new();
    let (mut state, _, erased) = state(dir.0.join("config.toml"));
    let applied = Config {
        persist_dir: dir.0.join("applied"),
        ..Config::default()
    };
    let desired = Config {
        persist_dir: dir.0.join("desired"),
        ..applied.clone()
    };
    desired.save(&state.config_path, false).unwrap();
    Arc::get_mut(&mut state).unwrap().applied_config = applied.clone();
    *state.config.write().unwrap() = desired.clone();
    for config in [&applied, &desired] {
        fs::create_dir_all(&config.persist_dir).unwrap();
        for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "catplay_last_connect.txt"] {
            fs::write(config.persist_dir.join(name), b"paired").unwrap();
        }
    }
    let response = exchange(
        state.clone(),
        request("POST", "/carlife/api/factory-reset", Some(&json!({"erase_pairings":true}))),
    )
    .await;
    assert_eq!(status(&response), 200);
    assert_eq!(erased.load(Ordering::Relaxed), 1);
    for config in [&applied, &desired] {
        for name in ["homekit_rx_db.bin", "homekit_tx_db.bin", "catplay_last_connect.txt"] {
            assert!(!config.persist_dir.join(name).exists());
        }
    }
    assert_eq!(Config::load(&state.config_path, false).unwrap().persist_dir, desired.persist_dir);
}

#[tokio::test]
async fn hu_sample_requires_explicit_post_and_never_enters_status_or_bundle() {
    let dir = TempDir::new();
    let (mut state, mut actions, _) = state(dir.0.join("config.toml"));
    let path = "/carlife/api/diag/hu-sample.json";
    let post = request("POST", path, Some(&json!({})));
    assert_eq!(status(&exchange(state.clone(), post.clone()).await), 409);
    Arc::get_mut(&mut state).unwrap().hu_sample = Arc::new(|| Some(json!({"frames":[{"payload_hex":"1234abcd"}]})));
    let result = exchange(state.clone(), post).await;
    assert_eq!(status(&result), 200);
    assert_eq!(value(&result)["frames"][0]["payload_hex"], "1234abcd");
    assert!(String::from_utf8_lossy(&result).contains("attachment; filename=\"hu-sample.json\""));
    assert_eq!(status(&exchange(state.clone(), request("GET", path, None)).await), 404);
    for url in ["/carlife/api/status", "/carlife/api/diagnostics"] {
        let data = exchange(state.clone(), request("GET", url, None)).await;
        assert_eq!(status(&data), 200);
        assert!(!String::from_utf8_lossy(&data).contains("1234abcd"));
    }
    assert!(actions.try_recv().is_err());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
}

#[tokio::test]
async fn new_capture_replaces_previous_timeline_even_if_stop_was_coalesced() {
    let dir = TempDir::new();
    let (state, _actions, _restart) = state(dir.0.join("config.toml"));
    for id in [41, 41, 42] {
        let response = exchange(
            state.clone(),
            request("POST", "/carlife/api/status", Some(&json!({"debug_mode":true,"capture_id":id}))),
        )
        .await;
        assert_eq!(status(&response), 200);
        let snapshot = state.diagnostics.timeline_snapshot();
        assert_eq!(snapshot["capture_id"], id);
        if id == 42 {
            assert_eq!(snapshot["last_seq"], 1);
        }
        state.diagnostics.timeline("app", "test", || json!({}));
    }
}
