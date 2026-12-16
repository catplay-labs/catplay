use super::*;
use std::fs;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
static NEXT: AtomicUsize = AtomicUsize::new(0);
fn state() -> (Arc<State>, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "p2l-diag-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(root.join("run/logs")).unwrap();
    let config = Config {
        runtime: root.join("run"),
        diagnostics: root.join("persist"),
        dmesg: "/nonexistent/dmesg".into(),
        app_socket: root.join("app.sock"),
        ..Config::default()
    };
    (
        Arc::new(State {
            config,
            session: Default::default(),
            debug_update: Default::default(),
            action: Default::default(),
            archive: Default::default(),
            business: Mutex::new((None, None)),
            lease: Mutex::new(None),
        }),
        root,
    )
}
fn entries(bytes: Vec<u8>) -> Vec<(String, Vec<u8>)> {
    let decoder = flate2::read::GzDecoder::new(bytes.as_slice());
    let mut archive = tar::Archive::new(decoder);
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (name, bytes)
        })
        .collect()
}
#[test]
fn archive_is_valid_offline_and_lists_missing_sources() {
    let (state, root) = state();
    fs::write(
        root.join("run/app.log"),
        "normal connection event\npin=123456\nlink_key=abcdef\nvideo_frame=raw\n",
    )
    .unwrap();
    let mut bytes = Vec::new();
    write_archive(&mut bytes, &state).unwrap();
    let files = entries(bytes);
    let log = &files.iter().find(|(name, _)| name == "app.log").unwrap().1;
    let log = String::from_utf8_lossy(log);
    assert!(log.contains("normal connection event"), "log={log}");
    assert!(!log.contains("123456"));
    assert!(!log.contains("abcdef"));
    assert!(!log.contains("video_frame"));
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    let sources = manifest["sources"].as_array().unwrap();
    assert!(
        sources
            .iter()
            .any(|s| s["name"] == "carlife-status.json" && s["available"] == false && s["error"].is_string())
    );
    assert!(
        sources
            .iter()
            .any(|s| s["name"] == "kernel.log" && s["available"] == false && s["error"].is_string())
    );
    assert!(
        sources
            .iter()
            .any(|s| s["name"] == "carlife-diagnostics.json" && s["available"] == false && s["error"].is_string())
    );
    assert!(
        !files
            .iter()
            .any(|(name, _)| name == "carlife-diagnostics.json")
    );
    fs::remove_dir_all(root).unwrap();
}

fn receive_export_request(socket: &mut std::os::unix::net::UnixStream) {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut header = Vec::new();
    let mut byte = [0];
    while !header.ends_with(b"\r\n\r\n") {
        assert!(header.len() < 8192);
        socket.read_exact(&mut byte).unwrap();
        header.push(byte[0]);
    }
    let header = String::from_utf8(header).unwrap();
    assert!(header.starts_with("GET /carlife/api/diagnostics HTTP/1.1\r\n"));
    assert!(header.contains("Content-Length: 0\r\n"));
}

#[test]
fn archive_requests_live_context_once_and_status_does_not_sample_it() {
    use std::os::unix::net::UnixListener;
    let (state, root) = state();
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let status = session_status(&state);
    let listed = status["sources"].as_array().unwrap();
    let live = listed
        .iter()
        .find(|source| source["name"] == "carlife-diagnostics.json")
        .unwrap();
    assert_eq!(live["deferred"], true);
    assert!(
        live["error"]
            .as_str()
            .unwrap()
            .contains("only during user-requested")
    );
    business_status(&state);
    logs(&state.config, "/system/api/logs");
    assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    listener.set_nonblocking(false).unwrap();
    let peer_listener = listener.try_clone().unwrap();
    let raw = format!(
        "12 HU->MD msg_id=98376 payload_bytes=256 captured_bytes=256 hex={}\n",
        "ab".repeat(256)
    );
    let trace = format!(
        "42 WARN openlife_md::session: carlife.command_dropped bytes=256 body={}\n43 INFO openlife_trace: [HU->MD 接收] 协议版本",
        "cd".repeat(256)
    );
    let expected = (raw.clone(), trace.clone());
    let peer = std::thread::spawn(move || {
        let (mut socket, _) = peer_listener.accept().unwrap();
        receive_export_request(&mut socket);
        let body = serde_json::to_vec(&json!({
            "schema_version":1,
            "status":{"ready":true,"authentication":"AUTH_SENTINEL","password":"PASS_SENTINEL","private_key":"KEY_SENTINEL"},
            "log":{"text":format!("older car marker\nPIN=123456\nraw_audio=RAW_SENTINEL\nvideo_frame=VIDEO_SENTINEL\npcm=PCM_SENTINEL\n{trace}\n"),"omitted_records":3},
            "protocol":{"text":raw,"omitted_records":0},
        })).unwrap();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .unwrap();
        socket.write_all(&body).unwrap();
    });
    let mut bytes = Vec::new();
    write_archive(&mut bytes, &state).unwrap();
    peer.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(listener.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    let files = entries(bytes);
    let body = &files
        .iter()
        .find(|(name, _)| name == "carlife-diagnostics.json")
        .unwrap()
        .1;
    let value: Value = serde_json::from_slice(body).unwrap();
    assert_eq!(value["status"]["ready"], true);
    assert!(
        value["log"]["text"]
            .as_str()
            .unwrap()
            .contains("older car marker")
    );
    assert_eq!(value["protocol"]["text"], expected.0);
    assert!(value["log"]["text"].as_str().unwrap().contains(&expected.1));
    let text = String::from_utf8_lossy(body);
    for secret in [
        "AUTH_SENTINEL",
        "PASS_SENTINEL",
        "KEY_SENTINEL",
        "123456",
        "RAW_SENTINEL",
        "VIDEO_SENTINEL",
        "PCM_SENTINEL",
    ] {
        assert!(!text.contains(secret), "archive contains {secret}");
    }
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    let listed_names = listed
        .iter()
        .map(|source| source["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    let bundled_names = manifest["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(listed_names, bundled_names);
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "carlife-diagnostics.json" && s["available"] == true && s["truncated"] == true)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn hung_live_export_times_out_and_preserves_system_archive() {
    use std::{os::unix::net::UnixListener, sync::mpsc};
    let (mut state, root) = state();
    Arc::get_mut(&mut state).unwrap().config.proxy_timeout = Duration::from_millis(40);
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let (release, held) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        receive_export_request(&mut socket);
        held.recv_timeout(Duration::from_secs(2)).unwrap();
    });
    fs::write(root.join("run/app.log"), "system archive remains readable\n").unwrap();
    let start = Instant::now();
    let mut bytes = Vec::new();
    write_archive(&mut bytes, &state).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
    peer.join().unwrap();
    let files = entries(bytes);
    assert!(files.iter().any(|(name, _)| name == "app.log"));
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "carlife-diagnostics.json"
                && s["available"] == false
                && s["error"].as_str().unwrap().contains("deadline"))
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn live_export_rejects_response_above_source_budget_without_slicing_json() {
    use std::os::unix::net::UnixListener;
    let (state, root) = state();
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let peer = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        receive_export_request(&mut socket);
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            SOURCE_BUDGET + 1
        )
        .unwrap();
    });
    let error = app_diagnostics(&state.config, SOURCE_BUDGET).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("excessive CarLife Content-Length")
    );
    peer.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn archive_budgets_truncate_inputs_without_breaking_tar() {
    let (state, root) = state();
    let bytes = vec![b'x'; SOURCE_BUDGET * 2];
    for source in sources(&state.config)
        .into_iter()
        .filter(|s| s.name.ends_with(".log") || s.name.ends_with(".log.1"))
    {
        if let Some(path) = source.path {
            fs::write(path, &bytes).unwrap();
        }
    }
    let mut output = Vec::new();
    write_archive(&mut output, &state).unwrap();
    assert!(output.len() < ARCHIVE_OUTPUT_BUDGET);
    let files = entries(output);
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(manifest["input_bytes"], BUNDLE_INPUT_BUDGET);
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["truncated"] == true)
    );
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["error"] == "total archive input budget exhausted")
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn snapshot_redacts_sensitive_fields_and_rejects_oversize() {
    let (state, root) = state();
    let path = root.join("run/carlife-status.json");
    fs::write(
        &path,
        br#"{"schema_version":1,"status":{"pin":"123456","paired_key":"abcdef","ready":true},"boot_handshake_tail":"password=bad"}"#,
    )
    .unwrap();
    let value = snapshot(&state.config).unwrap();
    assert_eq!(value["status"]["pin"], "[redacted]");
    assert_eq!(value["status"]["ready"], true);
    assert!(!value.to_string().contains("123456"));
    assert!(!value.to_string().contains("bad"));
    fs::write(&path, vec![b'x'; SOURCE_BUDGET + 1]).unwrap();
    assert!(
        snapshot(&state.config)
            .unwrap_err()
            .to_string()
            .contains("128 KiB")
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn archive_uses_owner_exit_records_without_creating_history_or_collecting_keys() {
    let (state, root) = state();
    fs::create_dir_all(&state.config.diagnostics).unwrap();
    fs::create_dir_all(root.join("system")).unwrap();
    fs::write(root.join("system/host-key"), "DO_NOT_ARCHIVE_PRIVATE_MATERIAL").unwrap();
    for (name, code) in [("app-last-exit.json", 137), ("app-previous-exit.json", 139)] {
        fs::write(
            state.config.diagnostics.join(name),
            serde_json::to_vec(&json!({"last_exit":code,"pid":123,"boot_id":"fixture-boot","pin":"123456"})).unwrap(),
        )
        .unwrap();
    }
    let mut output = Vec::new();
    write_archive(&mut output, &state).unwrap();
    let files = entries(output);
    for (name, code) in [("app-last-exit.json", 137), ("app-previous-exit.json", 139)] {
        let record = &files
            .iter()
            .find(|(file, _)| file == &format!("history/{name}"))
            .unwrap()
            .1;
        let value: Value = serde_json::from_slice(record).unwrap();
        assert_eq!(value["last_exit"], code);
        assert!(!String::from_utf8_lossy(record).contains("123456"));
    }
    assert!(
        !files
            .iter()
            .any(|(name, bytes)| name.contains("host-key") || String::from_utf8_lossy(bytes).contains("DO_NOT_ARCHIVE_PRIVATE_MATERIAL"))
    );
    assert_eq!(
        fs::read_dir(&state.config.diagnostics).unwrap().count(),
        2,
        "reading a bundle must not write new abnormal-exit records"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_remains_valid_when_redaction_expands_many_short_lines() {
    let (state, root) = state();
    let input = "pin\n".repeat(SOURCE_BUDGET / 4);
    for source in sources(&state.config)
        .into_iter()
        .filter(|s| s.name.ends_with(".log"))
    {
        if let Some(path) = source.path {
            fs::write(path, &input).unwrap();
        }
    }
    let mut output = Vec::new();
    write_archive(&mut output, &state).unwrap();
    assert!(output.len() < ARCHIVE_OUTPUT_BUDGET);
    let files = entries(output);
    let total: usize = files.iter().map(|(_, data)| data.len()).sum();
    assert!(total < BUNDLE_INPUT_BUDGET + 128 * 1024);
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["truncated"] == true)
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn archive_refuses_symlink_sources_and_reports_reason() {
    let (state, root) = state();
    fs::write(root.join("secret"), "sensitive content").unwrap();
    std::os::unix::fs::symlink(root.join("secret"), root.join("run/app.log")).unwrap();
    let mut output = Vec::new();
    write_archive(&mut output, &state).unwrap();
    let files = entries(output);
    assert!(!files.iter().any(|(name, _)| name == "app.log"));
    let manifest: Value = serde_json::from_slice(
        &files
            .iter()
            .find(|(name, _)| name == "manifest.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert!(
        manifest["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "app.log" && s["available"] == false && s["error"].is_string())
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_does_not_hold_session_mutex_during_network_writes() {
    let (state, root) = state();
    let mut x = 0x12345678u32;
    let mut events = Vec::new();
    for i in 0..128 {
        let mut label = String::new();
        for _ in 0..235 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            label.push((33 + (x % 90) as u8) as char);
        }
        events.push(json!({"at_ms":i,"event":"marker","label":label}));
    }
    state.session.lock().unwrap().events = events;
    struct Writer {
        state: Arc<State>,
        locked_writes: Arc<AtomicUsize>,
    }
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            match self.state.session.try_lock() {
                Ok(_) => (),
                Err(std::sync::TryLockError::WouldBlock) => {
                    self.locked_writes.fetch_add(1, Ordering::Relaxed);
                }
                Err(error) => panic!("session mutex: {error:?}"),
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    write_archive(
        Writer {
            state: state.clone(),
            locked_writes: count.clone(),
        },
        &state,
    )
    .unwrap();
    eprintln!("archive writes under session mutex: {}", count.load(Ordering::Relaxed));
    assert_eq!(count.load(Ordering::Relaxed), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn final_lease_off_waits_for_renewed_in_flight_legacy_enable() {
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    let (state, root) = state();
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let (seen_tx, seen_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let mut modes = Vec::new();
        for index in 0..4 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut header = Vec::new();
            let mut byte = [0u8; 1];
            while !header.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
            }
            let header = String::from_utf8(header).unwrap();
            let length = header
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut body = vec![0; length];
            socket.read_exact(&mut body).unwrap();
            modes.push(
                serde_json::from_slice::<Value>(&body).unwrap()["debug_mode"]
                    .as_bool()
                    .unwrap(),
            );
            if index == 2 {
                seen_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        }
        modes
    });
    let set_mode = |enabled: bool| {
        let mut session = state.session.lock().unwrap();
        session.active = enabled;
        session.detailed = enabled;
        session.deadline = enabled.then(|| Instant::now() + Duration::from_secs(5));
    };
    set_mode(true);
    assert!(apply_app_debug(&state).1.is_ok());
    set_mode(false);
    assert!(apply_app_debug(&state).1.is_ok());
    let (lease_tx, _lease_rx) = mpsc::sync_channel(1);
    *state.lease.lock().unwrap() = Some(lease_tx);
    set_mode(true);
    let writer_state = state.clone();
    let writer = std::thread::spawn(move || apply_app_debug(&writer_state).1.unwrap());
    seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    set_mode(false);
    let close_state = state.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let closer = std::thread::spawn(move || done_tx.send(finish_lease(&close_state)).unwrap());
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    release_tx.send(()).unwrap();
    writer.join().unwrap();
    assert!(done_rx.recv_timeout(Duration::from_secs(1)).unwrap());
    closer.join().unwrap();
    assert_eq!(peer.join().unwrap(), vec![true, false, true, false]);
    assert!(state.lease.lock().unwrap().is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn restarted_detailed_session_reenables_after_an_in_flight_legacy_off() {
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    let (state, root) = state();
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let (seen_tx, seen_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let mut modes = Vec::new();
        for index in 0..4 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut header = Vec::new();
            let mut byte = [0u8; 1];
            while !header.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
            }
            let header = String::from_utf8(header).unwrap();
            let length = header
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut body = vec![0; length];
            socket.read_exact(&mut body).unwrap();
            let mode = serde_json::from_slice::<Value>(&body).unwrap()["debug_mode"]
                .as_bool()
                .unwrap();
            modes.push(mode);
            if index == 1 {
                seen_tx.send(index).unwrap();
                release_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
            if index != 1 {
                seen_tx.send(index).unwrap();
            }
        }
        modes
    });
    action(&state, "/system/api/diagnostics/start", &json!({"detailed":true})).unwrap();
    assert_eq!(seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 0);
    // Model the timer remaining asleep until the coalesced restart notification.
    std::thread::sleep(Duration::from_millis(50));
    {
        let mut session = state.session.lock().unwrap();
        session.active = false;
        session.detailed = false;
        session.deadline = None;
    }
    let writer_state = state.clone();
    let off = std::thread::spawn(move || apply_app_debug(&writer_state).1.unwrap());
    assert_eq!(seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
    action(&state, "/system/api/diagnostics/start", &json!({"detailed":true})).unwrap();
    release_tx.send(()).unwrap();
    off.join().unwrap();
    assert_eq!(
        seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        2,
        "restart must reapply enable after the pending off"
    );
    action(&state, "/system/api/diagnostics/stop", &json!({})).unwrap();
    assert_eq!(seen_rx.recv_timeout(Duration::from_secs(1)).unwrap(), 3);
    assert_eq!(peer.join().unwrap(), vec![true, false, true, false]);
    let end = Instant::now() + Duration::from_secs(1);
    while state.lease.lock().unwrap().is_some() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bundle_includes_the_advertised_timeline_and_reports_omissions() {
    use std::os::unix::net::UnixListener;
    let (state, root) = state();
    state.session.lock().unwrap().capture_id = Some(42);
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let server = std::thread::spawn(move || {
        for (path, body) in [
            (
                "diagnostics",
                json!({"schema_version":1,"status":{"debug_mode":true},"timeline_available":true}),
            ),
            ("status", json!({})),
            ("diagnostics", json!({"schema_version":1,"status":{},"timeline_available":true})),
            (
                "timeline",
                json!({"schema_version":1,"capture_id":42,"stop_us":18000,"omitted_records":3,"events":[{"seq":4,"at_us":17000,"event":"MODULE_STATUS","fields":{"modules":[[2,1]]}}]}),
            ),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                socket.read_exact(&mut b).unwrap();
                request.push(b[0]);
            }
            if path == "status" {
                let request = String::from_utf8(request).unwrap();
                assert!(request.starts_with("POST /carlife/api/status "));
                let len = request
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let mut data = vec![0; len];
                socket.read_exact(&mut data).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&data).unwrap(),
                    json!({"debug_mode":false,"capture_id":42})
                );
            } else {
                assert!(request.starts_with(format!("GET /carlife/api/{path} HTTP/1.1").as_bytes()));
            }
            let body = body.to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut bytes = Vec::new();
    write_archive(&mut bytes, &state).unwrap();
    server.join().unwrap();
    let files = entries(bytes);
    let read = |name: &str| serde_json::from_slice::<Value>(&files.iter().find(|(n, _)| n == name).unwrap().1).unwrap();
    let timeline = read("carlife-timeline.json");
    assert_eq!(timeline["events"][0]["fields"]["modules"], json!([[2, 1]]));
    assert!(
        read("manifest.json")["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "carlife-timeline.json" && s["truncated"] == true)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ordinary_bundle_excludes_the_previous_detailed_timeline() {
    use std::os::unix::net::UnixListener;
    let (state, root) = state();
    action(&state, "/system/api/diagnostics/start", &json!({"detailed":false})).unwrap();
    let listener = UnixListener::bind(&state.config.app_socket).unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        receive_export_request(&mut socket);
        let body = json!({"schema_version":1,"status":{},"timeline_available":true}).to_string();
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut bytes = Vec::new();
    write_archive(&mut bytes, &state).unwrap();
    server.join().unwrap();
    let files = entries(bytes);
    assert!(files.iter().any(|(n, _)| n == "carlife-diagnostics.json"));
    assert!(!files.iter().any(|(n, _)| n == "carlife-timeline.json"));
    fs::remove_dir_all(root).unwrap();
}
