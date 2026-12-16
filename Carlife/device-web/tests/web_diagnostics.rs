use super::*;
use std::collections::VecDeque;

#[test]
fn framed_ring_wraps_and_never_grows_backing_or_metadata() {
    let budget = 512;
    let mut ring = ByteRing::new(budget);
    let pointer = ring.bytes.as_ptr();
    let mut expected = VecDeque::<Vec<u8>>::new();
    let mut used = 0;
    for n in 0..10000 {
        let bytes = vec![(n % 255) as u8; n % 127];
        while used + FRAME + bytes.len() > ring.bytes.len() {
            used -= expected.pop_front().unwrap().len() + FRAME;
        }
        used += bytes.len() + FRAME;
        expected.push_back(bytes.clone());
        ring.push(&bytes);
        assert_eq!(ring.bytes.as_ptr(), pointer);
        assert_eq!(ring.used, used);
        assert_eq!(ring.bytes.len() + size_of::<ByteRing>(), budget);
        let mut actual = Vec::new();
        ring.for_each(|a, b| {
            let mut item = a.to_vec();
            item.extend_from_slice(b);
            actual.push(item);
        });
        assert_eq!(actual, expected.iter().cloned().collect::<Vec<_>>());
    }
    ring.push(&[0x7f; 2048]);
    assert_eq!(ring.used, ring.bytes.len());
    assert_eq!(ring.records, 1);
    assert_eq!(ring.truncated, 1);
}

#[test]
fn debug_toggle_allocates_exact_budgets_and_releases_protocol() {
    let diagnostics = Diagnostics::new();
    diagnostics.record(log::Level::Info, "test", "hidden");
    diagnostics.control("rx", 123, &[0xaa, 0x01]);
    assert_eq!(diagnostics.status()["rings"]["log"]["records"], 0);
    diagnostics.record(log::Level::Warn, "test", "warning retained");
    assert!(
        diagnostics.status()["log_tail"]
            .as_str()
            .unwrap()
            .contains("warning retained")
    );
    for _ in 0..20 {
        diagnostics.set_debug(true);
        diagnostics.control("rx", 425985, &[0xaa, 0x01, 0xff]);
        let inner = diagnostics.inner.lock().unwrap();
        assert_eq!(inner.log.bytes.len() + size_of::<ByteRing>(), DEBUG_LOG_BUDGET);
        assert_eq!(
            inner.protocol.as_ref().unwrap().bytes.len() + size_of::<ByteRing>(),
            PROTOCOL_BUDGET
        );
        assert!(
            String::from_utf8(inner.protocol.as_ref().unwrap().text(1024))
                .unwrap()
                .contains("hex=aa01ff")
        );
        drop(inner);
        diagnostics.set_debug(false);
        let inner = diagnostics.inner.lock().unwrap();
        assert_eq!(inner.log.bytes.len() + size_of::<ByteRing>(), NORMAL_LOG_BUDGET);
        assert!(inner.protocol.is_none());
    }
    assert!(!Diagnostics::new().debug_enabled());
}

#[test]
fn controls_touches_and_sections_have_real_bounds() {
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    diagnostics.control("rx", 1, &vec![0xaa; PROTOCOL_BUDGET]);
    let status = diagnostics.status();
    assert!(status["rings"]["protocol"]["used_bytes"].as_u64().unwrap() <= PROTOCOL_BUDGET as u64);
    assert_eq!(status["rings"]["protocol"]["truncated"], 1);
    for n in 0..40 {
        diagnostics.touch(425985, &[n], json!({"x":n,"y":n + 1}));
    }
    let status = diagnostics.status();
    let touch = status["touch"].as_array().unwrap();
    assert_eq!(touch.len(), 30);
    assert_eq!(touch[0]["raw_hex"], "0a");
    assert_eq!(touch[29]["parsed"]["x"], 39);
    diagnostics.touch(999, b"not touch", json!({}));
    assert_eq!(diagnostics.status()["touch"].as_array().unwrap().len(), 30);
    for n in 0..MAX_SECTIONS + 5 {
        diagnostics.set_status(&format!("section{n}"), json!({"n":n}));
    }
    diagnostics.set_status("section0", json!({"n":999}));
    diagnostics.set_status("oversized", json!({"payload":"x".repeat(MAX_SECTION_BYTES + 1)}));
    let status = diagnostics.status();
    assert_eq!(status["sections"].as_object().unwrap().len(), MAX_SECTIONS);
    assert_eq!(status["sections"]["section0"]["n"], 999);
    assert!(serde_json::to_vec(&status).unwrap().len() < 64 * 1024);
    diagnostics.snapshot("boot_usb", &vec![b'a'; SNAPSHOT_BUDGET * 2]);
    assert!(
        diagnostics.status()["rings"]["snapshots"]["used_bytes"]
            .as_u64()
            .unwrap()
            < SNAPSHOT_BUDGET as u64
    );
}

#[test]
fn diagnostic_data_and_snapshots_exclude_pairing_secrets() {
    let diagnostics = Diagnostics::new();
    let mut config = crate::config::Config::default();
    config.password = "PRIVATE_WIFI_SENTINEL".into();
    config.persist_dir = "/tmp/never-traverse-this-directory".into();
    diagnostics.event(json!({"state":"ready","link_key":"PRIVATE_LINK_SENTINEL","nested":{"private_key":"PRIVATE_HAP_SENTINEL"}}));
    diagnostics.snapshot("homekit.bin", b"PRIVATE_PAIRING_SENTINEL");
    diagnostics.snapshot("boot_usb", b"no USB mutation performed");
    diagnostics.set_status("wireless", json!({"password":"PRIVATE_STATUS_SENTINEL","stage":"ready"}));
    let config = encode(serde_json::to_value(&config).unwrap(), 16 * 1024).unwrap();
    let inner = diagnostics.inner.lock().unwrap();
    let snapshots = inner.snapshots.text(SNAPSHOT_BUDGET);
    drop(inner);
    let all = [
        config,
        serde_json::to_vec(&diagnostics.status()).unwrap(),
        serde_json::to_vec(&diagnostics.export()).unwrap(),
        snapshots,
    ]
    .concat();
    let all = String::from_utf8_lossy(&all);
    for secret in [
        "PRIVATE_WIFI_SENTINEL",
        "PRIVATE_LINK_SENTINEL",
        "PRIVATE_HAP_SENTINEL",
        "PRIVATE_PAIRING_SENTINEL",
        "PRIVATE_STATUS_SENTINEL",
    ] {
        assert!(!all.contains(secret), "diagnostic data contains {secret}");
    }
    assert!(all.contains("[redacted]"));
}

#[test]
fn fully_populated_status_fits_http_budget_even_with_escaped_log_bytes() {
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    for n in 0..MAX_SECTIONS {
        diagnostics.set_status(&format!("section{n}"), json!({"text":"s".repeat(1000)}));
    }
    for _ in 0..30 {
        diagnostics.touch(425998, &[0xff; 128], json!({"x":10,"y":20,"details":"t".repeat(300)}));
    }
    for _ in 0..20 {
        diagnostics.event(json!({"event":"e".repeat(700)}));
    }
    diagnostics.record(log::Level::Error, "test", &"\0".repeat(4096));
    for _ in 0..50 {
        diagnostics.control(&"\0".repeat(32), 1, &[]);
    }
    assert!(serde_json::to_vec(&diagnostics.status()).unwrap().len() < 64 * 1024);
    for _ in 0..200 {
        diagnostics.record(log::Level::Error, "test", &"\0".repeat(4096));
        diagnostics.control(&"\0".repeat(32), 1, &[]);
    }
    let export = diagnostics.export();
    let body_bytes = serde_json::to_vec(&export).unwrap().len();
    eprintln!("bounded context export with saturated escaped rings/status: {body_bytes} bytes (cap {EXPORT_BUDGET})");
    assert!(body_bytes <= EXPORT_BUDGET);
    for (name, budget) in [("log", EXPORT_LOG_BUDGET), ("protocol", EXPORT_PROTOCOL_BUDGET)] {
        let encoded = serde_json::to_vec(export[name]["text"].as_str().unwrap()).unwrap();
        assert!(encoded.len() <= budget + 2);
        assert!(export[name]["omitted_records"].as_u64().unwrap() > 0);
    }
}

#[test]
fn export_retains_context_older_than_status_tails_without_duplicating_them() {
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    diagnostics.record(log::Level::Warn, "test", "older car marker");
    diagnostics.record(
        log::Level::Info,
        "catplay_rcs::transport",
        "RCS iAP2 listener bound=127.0.0.1:1234 expected_peer=127.0.0.2",
    );
    diagnostics.record(
        log::Level::Warn,
        "catplay_rcs::transport",
        "RCS worker ended during shutdown: peer closed the data socket",
    );
    diagnostics.control("HU->MD", 65540, &[0x42]);
    for n in 0..100 {
        diagnostics.record(
            log::Level::Debug,
            "catplay_rcs::transport",
            &format!("RCS authenticated package type=comm body_bytes={}", n + 48),
        );
        diagnostics.control("HU->MD", 65541, &[n; 24]);
    }
    let status = diagnostics.status();
    assert!(
        !status["log_tail"]
            .as_str()
            .unwrap()
            .contains("older car marker")
    );
    assert!(
        !status["protocol_tail"]
            .as_str()
            .unwrap()
            .contains("msg_id=65540")
    );
    let export = diagnostics.export();
    assert!(
        !status["log_tail"]
            .as_str()
            .unwrap()
            .contains("RCS iAP2 listener")
    );
    assert!(
        export["log"]["text"]
            .as_str()
            .unwrap()
            .contains("RCS iAP2 listener")
    );
    assert!(
        export["log"]["text"]
            .as_str()
            .unwrap()
            .contains("peer closed the data socket")
    );
    assert!(export["log"]["text"].as_str().unwrap().len() > 2048);
    assert!(
        export["log"]["text"]
            .as_str()
            .unwrap()
            .contains("older car marker")
    );
    assert!(
        export["protocol"]["text"]
            .as_str()
            .unwrap()
            .contains("msg_id=65540")
    );
    assert!(export["status"].get("log_tail").is_none());
    assert!(export["status"].get("protocol_tail").is_none());
    assert_eq!(export["protocol"]["omitted_records"], 0);
}

#[test]
fn text_export_keeps_whole_utf8_records_and_counts_json_escaping() {
    let mut ring = ByteRing::new(1024);
    ring.push("old\n".as_bytes());
    ring.push("猫\0\"\\\n".as_bytes());
    ring.push(b"last\n");
    // The Unicode record costs 15 encoded bytes; the last record costs 6.
    let export = ring.text_context(21).export(21);
    assert_eq!(export["text"], "猫\0\"\\\nlast\n");
    assert_eq!(export["encoded_text_bytes"], 21);
    assert_eq!(export["exported_records"], 2);
    assert_eq!(export["omitted_records"], 1);
    let export = ring.text_context(20).export(20);
    assert_eq!(export["text"], "last\n");
    assert_eq!(export["omitted_records"], 2);
    ring.push(&[b'x'; 200]);
    assert_eq!(ring.text_context(20).export(20)["text"], "");
    ring.push(b"new\n");
    assert_eq!(ring.text_context(20).export(20)["text"], "new\n");
}

#[test]
fn locked_context_copy_is_bounded_and_matches_complete_record_suffix() {
    let mut ring = ByteRing::new(DEBUG_LOG_BUDGET);
    for n in 0..10_000 {
        ring.push(format!("{n:05} 猫\0\"\\ {}\n", "x".repeat(n % 128)).as_bytes());
    }
    let budget = EXPORT_LOG_BUDGET;
    let started = Instant::now();
    let context = ring.text_context(budget);
    let copied = context.bytes.len();
    eprintln!(
        "bounded context copy: {copied} raw bytes, {} length entries, ring {} bytes, {:?}",
        context.lengths.len(),
        ring.used,
        started.elapsed()
    );
    assert!(copied <= budget);
    assert_eq!(context.bytes.len(), context.lengths.iter().sum::<usize>());
    assert_eq!(context.omitted_records + context.lengths.len(), ring.records);
    let export = context.export(budget);

    let mut all = Vec::new();
    ring.for_each(|a, b| all.push(String::from_utf8([a, b].concat()).unwrap()));
    let mut encoded = 0;
    let mut kept = 0;
    for text in all.iter().rev() {
        let cost = serde_json::to_vec(text).unwrap().len() - 2;
        if encoded + cost > budget {
            break;
        }
        encoded += cost;
        kept += 1;
    }
    assert_eq!(export["text"], all[all.len() - kept..].concat());
    assert_eq!(export["encoded_text_bytes"], encoded);
    assert_eq!(export["exported_records"], kept);
    assert_eq!(export["omitted_records"], ring.records - kept);
}

#[test]
fn json_encoder_enforces_its_output_limit() {
    assert!(encode(json!({"text":"a".repeat(1024)}), 1024).is_err());
    assert!(
        encode(json!({"text":"a".repeat(1000)}), 1024)
            .unwrap()
            .len()
            <= 1024
    );
}

#[test]
fn control_payloads_keep_original_bytes_in_status_and_export() {
    let diagnostics = Diagnostics::new();
    diagnostics.set_debug(true);
    for id in [0x18003, 0x18005, 0x18010, 0x18027, 0x18048, 0x10004, 0x10030, 0x10035, 0x10049] {
        diagnostics.control(if id & 0x8000 != 0 { "HU->MD" } else { "MD->HU" }, id, &[0x00, 0x81, 0xff]);
        let record = format!("msg_id={id} payload_bytes=3 captured_bytes=3 hex=0081ff");
        assert!(
            diagnostics.status()["protocol_tail"]
                .as_str()
                .unwrap()
                .contains(&record)
        );
        assert!(
            diagnostics.export()["protocol"]["text"]
                .as_str()
                .unwrap()
                .contains(&record)
        );
    }
    diagnostics.set_debug(false);
    assert!(diagnostics.export()["protocol"].is_null());
}

#[test]
fn timeline_bounds_sessions_and_preserves_fifteen_seconds_of_audio() {
    let d = Diagnostics::new();
    d.timeline("app", "off", || panic!("must be lazy"));
    d.timeline_session(true);
    d.set_debug(true);
    d.timeline("app", "start_route", || json!({}));
    for i in 0..750 {
        if i % 50 == 0 {
            d.timeline("phone->app", "iap2.route", || json!({"remaining_m":900-i}));
        }
        for path in [AudioPath::Navi, AudioPath::Tts, AudioPath::Mic] {
            d.audio_packet(path, i * 20, 640, "written");
        }
    }
    d.audio_boundary(AudioPath::Navi, "completed");
    d.timeline("app", "end_route", || json!({}));
    d.timeline_session(false);
    d.timeline_session(true);
    d.set_debug(false);
    let t = d.timeline_snapshot();
    let e = t["events"].as_array().unwrap();
    assert_eq!(t["omitted_records"], 0);
    assert_eq!(e[0]["fields"]["connected"], true);
    assert_eq!(e[1]["event"], "start_route");
    assert!(e.iter().any(|v| v["event"] == "end_route"));
    assert_eq!(e.last().unwrap()["session"], 2);
    assert_eq!(e.last().unwrap()["event"], "capture.stop");
    assert!(
        e.windows(2)
            .all(|p| p[0]["seq"].as_u64().unwrap() + 1 == p[1]["seq"] && p[0]["at_us"].as_u64() <= p[1]["at_us"].as_u64())
    );
    let tails: Vec<_> = e.iter().filter(|v| v["event"] == "audio.last").collect();
    assert_eq!(tails.len(), 3);
    assert!(
        tails
            .iter()
            .all(|v| v["fields"]["packets"] == 750 && v["fields"]["pts_ms"] == 14980)
    );
    d.set_debug(true);
    for i in 0..2000 {
        d.timeline("app", "burst", || json!({"number":i}));
    }
    d.timeline("app", "oversize", || json!({"text":"x".repeat(1025)}));
    d.set_debug(false);
    let t = d.timeline_snapshot();
    assert_eq!(t["oversized"], 1);
    assert!(t["overwritten"].as_u64().unwrap() > 0);
    assert_eq!(
        t["last_seq"],
        t["events"].as_array().unwrap().len() as u64 + t["omitted_records"].as_u64().unwrap()
    );
    assert!(serde_json::to_vec(&t).unwrap().len() <= EXPORT_BUDGET);
}
