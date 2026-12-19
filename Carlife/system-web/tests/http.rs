use catplay_system_web::{Config, Server};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
static NEXT: AtomicUsize = AtomicUsize::new(0);
// Each fixture starts the complete bounded service; serialize fixtures while tests
// exercise concurrent HTTP clients inside one real service instance.
static FIXTURES: Mutex<()> = Mutex::new(());
struct Fixture {
    _guard: std::sync::MutexGuard<'static, ()>,
    root: PathBuf,
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(app: Option<&str>) -> Self {
        let guard = FIXTURES.lock().unwrap();
        let root = std::env::temp_dir().join(format!("p2l-http-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::create_dir_all(root.join("run/logs")).unwrap();
        for name in ["system.html", "carlife.html", "diagnostics.html"] {
            fs::write(root.join("assets").join(name), format!("<!doctype html><title>{name}</title>")).unwrap();
        }
        for (name, source) in [
            ("device", include_str!("fixtures/device-helper.sh")),
            ("app", app.unwrap_or(include_str!("fixtures/app-helper.sh"))),
            ("reboot", include_str!("fixtures/reboot.sh")),
        ] {
            let path = root.join(name);
            fs::write(&path, source).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let config = Config {
            assets: root.join("assets"),
            runtime: root.join("run"),
            diagnostics: root.join("history"),
            device_helper: root.join("device"),
            app_helper: root.join("app"),
            reboot: root.join("reboot"),
            dmesg: root.join("no-dmesg"),
            app_socket: root.join("app.sock"),
            helper_timeout: Duration::from_secs(1),
            proxy_timeout: Duration::from_millis(200),
            detailed_timeout: Duration::from_millis(350),
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let server = Server::new(config).unwrap();
        let handle = thread::spawn(move || server.serve(listener, shutdown).unwrap());
        Self {
            _guard: guard,
            root,
            address,
            stop,
            server: Some(handle),
        }
    }
    fn get(&self, path: &str) -> (u16, Vec<u8>) {
        request(self.address, "GET", path, None, true)
    }
    fn post(&self, path: &str, body: Value) -> (u16, Vec<u8>) {
        request(self.address, "POST", path, Some(body), true)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        match TcpStream::connect(self.address) {
            Ok(socket) => drop(socket),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                eprintln!("fixture listener already closed during requested shutdown: {error:?}");
            }
            Err(error) => panic!("wake fixture server during shutdown: {error:?}"),
        }
        self.server.take().unwrap().join().unwrap();
        thread::sleep(Duration::from_millis(300));
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn request(address: SocketAddr, method: &str, path: &str, body: Option<Value>, control: bool) -> (u16, Vec<u8>) {
    let body = body.map(|v| v.to_string()).unwrap_or_default();
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n{}\r\n{body}",
        body.len(),
        if control { "X-P2L-Control: 1\r\n" } else { "" }
    );
    raw_request(address, raw.as_bytes())
}
fn raw_request(address: SocketAddr, raw: &[u8]) -> (u16, Vec<u8>) {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    socket.write_all(raw).unwrap();
    let mut bytes = Vec::new();
    socket.read_to_end(&mut bytes).unwrap();
    let boundary = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP header boundary");
    let status = std::str::from_utf8(&bytes[..boundary])
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, bytes[boundary + 4..].to_vec())
}
fn unpack(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            let mut body = Vec::new();
            entry.read_to_end(&mut body).unwrap();
            (name, body)
        })
        .collect()
}
#[test]
fn absent_app_keeps_pages_status_logs_and_valid_archive_available() {
    let fixture = Fixture::new(None);
    fs::write(
        fixture.root.join("run/app.log"),
        "lifecycle ready\nPIN=123456\npassword=private-value\n",
    )
    .unwrap();
    assert_eq!(fixture.get("/").0, 200);
    assert_eq!(fixture.get("/carlife/").0, 200);
    assert_eq!(fixture.get("/system/diagnostics/").0, 200);
    assert_eq!(fixture.get("/carlife/api/status").0, 503);
    let (status, body) = fixture.get("/system/api/status");
    assert_eq!(status, 200);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["device"]["device_id"], "fixed-test-id");
    assert!(value["carlife_snapshot"].is_null());
    assert!(value["snapshot_error"].is_string());
    let (_, body) = fixture.get("/system/api/logs");
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains("lifecycle ready"));
    assert!(text.contains("unavailable"));
    assert!(!text.contains("123456"));
    assert!(!text.contains("private-value"));
    let (status, body) = fixture.get("/system/api/diagnostics/bundle.tar.gz");
    assert_eq!(status, 200);
    let files = unpack(&body);
    assert!(files.iter().any(|(name, _)| name == "manifest.json"));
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
            .any(|s| s["available"] == false && s["error"].is_string())
    );
}
#[test]
fn wifi_password_is_write_only_and_reaches_the_device_on_stdin() {
    let fixture = Fixture::new(None);
    let path = "/system/api/wifi-password";
    let input = fixture.root.join("device.stdin");
    let password = "  A#=\"\\$ ";
    let update = json!({"password":password});
    assert_eq!(request(fixture.address, "POST", path, Some(update.clone()), false).0, 403);
    assert_eq!(fixture.get(path).0, 404);
    for value in [
        json!(null),
        json!(12345678),
        json!("short!!"),
        json!("        "),
        json!("a".repeat(64)),
        json!("12345678\n"),
        json!("中文密码"),
    ] {
        assert_eq!(fixture.post(path, json!({"password":value})).0, 400);
    }
    assert!(!input.exists());
    for valid in [password, "12345678", &"x".repeat(63)] {
        let (status, body) = fixture.post(path, json!({"password":valid}));
        assert_eq!(status, 200);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"ok":true}));
        assert_eq!(fs::read(&input).unwrap(), valid.as_bytes());
    }
    assert_eq!(
        fs::read_to_string(fixture.root.join("device.args")).unwrap(),
        "set-wifi-password\n".repeat(3)
    );
    fs::write(fixture.root.join("device.reject"), "").unwrap();
    let (status, body) = fixture.post(path, update);
    assert_eq!(status, 503);
    assert!(!String::from_utf8(body).unwrap().contains(password));
    assert!(!fixture.root.join("reboot.called").exists());
}

#[test]
fn controlled_posts_validate_input_and_propagate_name_helper_errors() {
    let fixture = Fixture::new(None);
    assert_eq!(
        request(fixture.address, "POST", "/system/api/name", Some(json!({"name":"New Name"})), false).0,
        403
    );
    for name in ["", " ", "中文", "bad\nname", "abcdefghijklmnopqrstuvwxyz123456789"] {
        assert_eq!(fixture.post("/system/api/name", json!({"name":name})).0, 400);
    }
    assert_eq!(fixture.post("/system/api/name", json!({"name":"Reject"})).0, 503);
    let (status, body) = fixture.post("/system/api/name", json!({"name":"New Name"}));
    assert_eq!(status, 200);
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["current_name"], "LynxAir-1234");
    assert_eq!(value["name_requires_reboot"], true);
    assert_eq!(fixture.post("/system/api/app/stop", json!({})).0, 202);
    assert_eq!(fixture.post("/system/api/factory-reset", json!({})).0, 400);
    assert!(!fixture.root.join("reboot.called").exists());
    assert_eq!(
        fixture
            .post("/system/api/reset-app", json!({"confirm":true}))
            .0,
        202
    );
    assert!(!fixture.root.join("reboot.called").exists());
    assert_eq!(fixture.get("/assets/../../device").0, 404);
    let (status, _) = raw_request(
        fixture.address,
        b"POST /system/api/name HTTP/1.1\r\nHost: localhost\r\nContent-Length: 16385\r\nX-P2L-Control: 1\r\n\r\n",
    );
    assert_eq!(status, 413);
    assert_eq!(
        raw_request(
            fixture.address,
            b"POST /system/api/name HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n"
        )
        .0,
        400
    );
    assert_eq!(
        raw_request(
            fixture.address,
            b"POST /system/api/name HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
        )
        .0,
        400
    );
}
#[test]
fn hung_app_proxy_is_bounded_and_does_not_occupy_system_workers() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let end = done.clone();
    let (ready, active) = std::sync::mpsc::channel();
    let app = thread::spawn(move || {
        let mut held = Vec::new();
        while !end.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => {
                    held.push(s);
                    if held.len() == 2 {
                        ready.send(()).unwrap();
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("accept app fixture: {e:?}"),
            }
        }
    });
    let mut requests = Vec::new();
    for _ in 0..4 {
        let address = fixture.address;
        requests.push(thread::spawn(move || request(address, "GET", "/carlife/api/status", None, true).0));
    }
    // Both proxy workers must be waiting on the app before timing the system route.
    active
        .recv_timeout(Duration::from_secs(2))
        .expect("proxy workers did not connect");
    let start = Instant::now();
    assert_eq!(fixture.get("/").0, 200);
    assert!(start.elapsed() < Duration::from_millis(150));
    for request in requests {
        assert!([503, 504].contains(&request.join().unwrap()));
    }
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(fixture.get("/system/diagnostics/").0, 200);
    done.store(true, Ordering::Relaxed);
    app.join().unwrap();
}
#[test]
fn hung_helper_times_out_without_renaming_or_rebooting() {
    let fixture = Fixture::new(Some("#!/bin/sh\nsleep 3\n"));
    let start = Instant::now();
    assert_eq!(fixture.post("/system/api/app/start", json!({})).0, 503);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(fixture.get("/").0, 200);
    assert!(!fixture.root.join("reboot.called").exists());
}
#[test]
fn factory_reset_queues_marker_then_acknowledges_and_invokes_reboot() {
    let fixture = Fixture::new(None);
    assert_eq!(
        fixture
            .post("/system/api/factory-reset", json!({"confirm":true}))
            .0,
        202
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    while !fixture.root.join("reboot.called").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    let args = fs::read_to_string(fixture.root.join("device.args")).unwrap();
    assert!(args.contains("request-factory-reset"));
}
#[test]
fn diagnostic_sessions_reject_duplicates_and_expire_detailed_logging() {
    let fixture = Fixture::new(None);
    assert_eq!(
        fixture
            .post("/system/api/diagnostics/start", json!({"detailed":true}))
            .0,
        200
    );
    assert_eq!(
        fixture
            .post("/system/api/diagnostics/start", json!({"detailed":true}))
            .0,
        409
    );
    assert_eq!(
        fixture
            .post("/system/api/diagnostics/mark", json!({"label":"repro step"}))
            .0,
        200
    );
    thread::sleep(Duration::from_millis(500));
    let (_, body) = fixture.get("/system/api/diagnostics/status");
    let session: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(session["active"], false);
    assert_eq!(session["detailed"], false);
    assert_eq!(
        fixture
            .post("/system/api/diagnostics/mark", json!({"label":"late"}))
            .0,
        409
    );
    assert_eq!(fixture.post("/system/api/diagnostics/stop", json!({})).0, 200);
    assert_eq!(fixture.post("/system/api/diagnostics/stop", json!({})).0, 200);
}
#[test]
fn system_caches_requested_app_api_and_keeps_last_success_after_disconnect() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let end = done.clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let app = thread::spawn(move || {
        while !end.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    socket
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut bytes = [0; 4096];
                    let n = socket.read(&mut bytes).unwrap();
                    let text = String::from_utf8_lossy(&bytes[..n]).into_owned();
                    recorded.lock().unwrap().push(text);
                    let body = b"{\"ready\":true,\"pin\":\"123456\"}";
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    )
                    .unwrap();
                    socket.write_all(body).unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("accept live app fixture: {e:?}"),
            }
        }
    });
    assert_eq!(fixture.get("/carlife/api/status").0, 200);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let (_, body) = fixture.get("/system/api/status");
        let status: Value = serde_json::from_slice(&body).unwrap();
        if status["carlife_snapshot"]["status"]["ready"] == true {
            assert!(!String::from_utf8_lossy(&body).contains("123456"));
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(50));
    }
    done.store(true, Ordering::Relaxed);
    app.join().unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.starts_with("GET /carlife/api/status"))
    );
    let (_, body) = fixture.get("/system/api/status");
    let status: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["carlife_snapshot"]["status"]["ready"], true);
}
#[test]
fn detailed_session_sends_off_to_existing_app_api_after_timeout() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let finished = stop.clone();
    let calls = Arc::new(Mutex::new(Vec::<bool>::new()));
    let recorded = calls.clone();
    let app = thread::spawn(move || {
        while !finished.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let mut byte = [0];
                    while !bytes.ends_with(b"\r\n\r\n") {
                        stream.read_exact(&mut byte).unwrap();
                        bytes.push(byte[0]);
                    }
                    let text = String::from_utf8(bytes).unwrap();
                    let length = text
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).unwrap();
                    if text.starts_with("POST") {
                        let value: Value = serde_json::from_slice(&body).unwrap();
                        recorded
                            .lock()
                            .unwrap()
                            .push(value["debug_mode"].as_bool().unwrap());
                    }
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
                        .unwrap();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("accept detailed-mode fixture: {error:?}"),
            }
        }
    });
    assert_eq!(
        fixture
            .post("/system/api/diagnostics/start", json!({"detailed":true}))
            .0,
        200
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let calls = calls.lock().unwrap();
        if let Some(index) = calls.iter().position(|value| *value) {
            if calls[index + 1..].contains(&false) {
                break;
            }
        }
        drop(calls);
        assert!(Instant::now() < deadline, "expected true then false app detailed-mode calls");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        fixture
            .post("/carlife/api/status", json!({"debug_mode":true,"capture_id":42}))
            .0,
        400
    );
    // The retained legacy toggle is also bounded by a system-owned session.
    assert_eq!(
        fixture
            .post("/carlife/api/status", json!({"debug_mode":true}))
            .0,
        200
    );
    let (_, body) = fixture.get("/system/api/diagnostics/status");
    let status: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["active"], true);
    assert_eq!(status["detailed"], true);
    let before = calls.lock().unwrap().len();
    assert_eq!(fixture.post("/system/api/diagnostics/stop", json!({})).0, 200);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let values = calls.lock().unwrap();
        if values.len() > before && values.last() == Some(&false) {
            break;
        }
        drop(values);
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::Relaxed);
    app.join().unwrap();
}
#[test]
fn proxy_rejects_html_even_when_app_returns_it_on_a_json_route() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let finished = stop.clone();
    let app = thread::spawn(move || {
        while !finished.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut bytes = [0; 4096];
                    stream.read(&mut bytes).unwrap();
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\n\r\n<h1>app</h1>\n")
                        .unwrap();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(e) => panic!("accept HTML fixture: {e:?}"),
            }
        }
    });
    assert_eq!(fixture.get("/carlife/api/status").0, 503);
    assert_eq!(fixture.get("/carlife/").0, 200);
    stop.store(true, Ordering::Relaxed);
    app.join().unwrap();
}
#[test]
fn idle_server_never_samples_and_proxy_timeouts_release_connections() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let end = stopped.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let hang = Arc::new(AtomicBool::new(false));
    let hanging = hang.clone();
    let held = Arc::new(Mutex::new(Vec::new()));
    let streams = held.clone();
    let app = thread::spawn(move || {
        while !end.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    socket
                        .set_read_timeout(Some(Duration::from_secs(1)))
                        .unwrap();
                    let mut bytes = [0; 4096];
                    socket.read(&mut bytes).unwrap();
                    requests.fetch_add(1, Ordering::Relaxed);
                    if hanging.load(Ordering::Relaxed) {
                        streams.lock().unwrap().push(socket);
                    } else {
                        socket
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
                            .unwrap();
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("accept idle-count fixture: {error:?}"),
            }
        }
    });
    thread::sleep(Duration::from_millis(250));
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert!(!fixture.root.join("app.args").exists());
    assert!(!fixture.root.join("device.args").exists());
    assert_eq!(fixture.get("/").0, 200);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert!(!fixture.root.join("app.args").exists());
    assert_eq!(fixture.get("/system/api/status").0, 200);
    let helper_calls = fs::read_to_string(fixture.root.join("app.args")).unwrap();
    assert_eq!(helper_calls, "status\n");
    thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read_to_string(fixture.root.join("app.args")).unwrap(), helper_calls);
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert_eq!(fixture.get("/carlife/api/status").0, 200);
    assert_eq!(count.load(Ordering::Relaxed), 1);
    thread::sleep(Duration::from_millis(250));
    assert_eq!(count.load(Ordering::Relaxed), 1);
    hang.store(true, Ordering::Relaxed);
    assert_eq!(fixture.get("/carlife/api/status").0, 504);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(count.load(Ordering::Relaxed), 2);
    let mut client = TcpStream::connect(fixture.address).unwrap();
    client
        .write_all(b"GET /carlife/api/status HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while count.load(Ordering::Relaxed) != 3 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    client.shutdown(std::net::Shutdown::Both).unwrap();
    drop(client);
    thread::sleep(Duration::from_millis(350));
    assert_eq!(count.load(Ordering::Relaxed), 3);
    for socket in held.lock().unwrap().iter_mut() {
        socket.set_nonblocking(true).unwrap();
        let mut byte = [0];
        assert_eq!(
            socket.read(&mut byte).unwrap(),
            0,
            "upstream connection must close after the finite proxy request"
        );
    }
    stopped.store(true, Ordering::Relaxed);
    app.join().unwrap();
}

#[test]
fn reset_app_waits_for_safe_stop_beyond_normal_helper_timeout() {
    let fixture = Fixture::new(None);
    let device = fixture.root.join("device");
    let original = fs::read_to_string(&device).unwrap();
    fs::write(
        &device,
        original.replacen("#!/bin/sh", "#!/bin/sh\nif [ \"$1\" = reset-app ]; then sleep 2.2; fi", 1),
    )
    .unwrap();
    let (code, data) = fixture.post("/system/api/reset-app", json!({"confirm":true}));
    assert_eq!(code, 202);
    assert_eq!(serde_json::from_slice::<Value>(&data).unwrap()["ok"], true);
}

#[path = "cases/regressions.rs"]
mod regressions;

#[test]
fn reading_a_manual_stop_never_creates_an_abnormal_exit_record() {
    let fixture = Fixture::new(Some(
        "#!/bin/sh\nprintf '%s\n' '{\"ok\":true,\"state\":\"stopped\",\"pid\":0,\"last_exit\":1,\"crash_count\":0}'\n",
    ));
    let (code, body) = fixture.get("/system/api/status");
    assert_eq!(code, 200);
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["app"]["crash_count"], 0);
    assert!(
        !fixture.root.join("history").exists(),
        "status reads must not write their own interpretation of process exits"
    );
}
