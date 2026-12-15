use super::*;
use std::sync::mpsc;
fn app_body(stream: &mut std::os::unix::net::UnixStream) -> Value {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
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
    stream.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}
fn app_ok(stream: &mut std::os::unix::net::UnixStream) {
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
        .unwrap();
}
#[test]
fn proxy_forwards_stop_while_an_audio_probe_is_waiting_for_its_reply() {
    const PATH: &str = "/carlife/api/diag/ch4_ch5_duplex";
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    let (started, ready) = mpsc::channel();
    let app = thread::spawn(move || {
        let (mut probe, _) = listener.accept().unwrap();
        assert_eq!(app_body(&mut probe), json!({"mode":"release_vr","probe_id":"test-2"}));
        started.send(()).unwrap();
        let (mut stop, _) = listener.accept().unwrap();
        assert_eq!(app_body(&mut stop), json!({"mode":"cancel","probe_id":"test-2"}));
        app_ok(&mut stop);
        probe
            .write_all(b"HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}")
            .unwrap();
    });
    let address = fixture.address;
    let client = thread::spawn(move || request(address, "POST", PATH, Some(json!({"mode":"release_vr","probe_id":"test-2"})), true));
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        fixture
            .post(PATH, json!({"mode":"cancel","probe_id":"test-2"}))
            .0,
        200
    );
    assert_eq!(client.join().unwrap().0, 409);
    app.join().unwrap();
}

#[test]
fn legacy_debug_and_stop_share_one_serialized_mode_writer() {
    let fixture = Fixture::new(None);
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    let (seen_tx, seen_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let applied = calls.clone();
    let app = thread::spawn(move || {
        let (mut first, _) = listener.accept().unwrap();
        let body = app_body(&mut first);
        seen_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let concurrent = match listener.accept() {
            Ok((mut extra, _)) => {
                let value = app_body(&mut extra);
                applied
                    .lock()
                    .unwrap()
                    .push(value["debug_mode"].as_bool().unwrap());
                app_ok(&mut extra);
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("mock app accept: {error:?}"),
        };
        applied
            .lock()
            .unwrap()
            .push(body["debug_mode"].as_bool().unwrap());
        app_ok(&mut first);
        while !done.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let body = app_body(&mut stream);
                    applied
                        .lock()
                        .unwrap()
                        .push(body["debug_mode"].as_bool().unwrap());
                    app_ok(&mut stream);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(1)),
                Err(error) => panic!("mock app accept: {error:?}"),
            }
        }
        concurrent
    });
    let address = fixture.address;
    let legacy = thread::spawn(move || request(address, "POST", "/carlife/api/status", Some(json!({"debug_mode":true})), true));
    seen_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(fixture.post("/system/api/diagnostics/stop", json!({})).0, 200);
    release_tx.send(()).unwrap();
    assert_eq!(legacy.join().unwrap().0, 200);
    let end = Instant::now() + Duration::from_secs(1);
    while calls.lock().unwrap().last() != Some(&false) {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
    thread::sleep(Duration::from_millis(100));
    finished.store(true, Ordering::Relaxed);
    assert!(!app.join().unwrap(), "debug writers must not race independent upstream requests");
    let values = calls.lock().unwrap();
    let first_off = values.iter().position(|enabled| !*enabled).unwrap();
    assert!(values[first_off..].iter().all(|enabled| !*enabled));
}
#[test]
fn proxy_socket_is_not_inherited_by_a_long_running_helper() {
    let fixture = Fixture::new(None);
    fs::write(
        fixture.root.join("device"),
        "#!/bin/sh\nprintf ready > \"$0.started\"\nsleep 3\nprintf '%s\\n' '{\"ok\":true}'\n",
    )
    .unwrap();
    let listener = UnixListener::bind(fixture.root.join("app.sock")).unwrap();
    let address = fixture.address;
    let client = thread::spawn(move || request(address, "GET", "/carlife/api/status", None, true));
    let (mut upstream, _) = listener.accept().unwrap();
    upstream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut buffer = [0; 4096];
    upstream.read(&mut buffer).unwrap();
    let address = fixture.address;
    let helper = thread::spawn(move || request(address, "POST", "/system/api/reset-app", Some(json!({"confirm":true})), true));
    let end = Instant::now() + Duration::from_millis(900);
    while !fixture.root.join("device.started").exists() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(client.join().unwrap().0, 504);
    assert_eq!(
        upstream.read(&mut buffer).unwrap(),
        0,
        "proxy must reach EOF while unrelated helper is still running"
    );
    assert_eq!(helper.join().unwrap().0, 202);
}
