use super::*;
fn control(service_type: u32, body: Vec<u8>) -> Message {
    Message {
        service_type,
        body,
        timestamp_ms: None,
    }
}

#[test]
fn raw_control_capture_survives_retries_but_never_includes_projection_or_ch5() {
    let capture = Handshake::default();
    assert!(capture.export().is_none());
    for m in [
        control(id::VR_MIC_DATA, vec![9]),
        control(id::NEXT_TURN, vec![8]),
        control(id::VIDEO_DATA, vec![0x41]),
    ] {
        capture.observe(false, &m);
    }
    assert!(capture.export().is_none());
    capture.observe(false, &control(id::HU_PROTOCOL_VERSION, vec![8, 2, 16, 0]));
    capture.observe(true, &control(id::MATCH_STATUS, vec![8, 1]));
    capture.observe(false, &control(id::HU_INFO, vec![0xff, 0, 0x10]));
    capture.observe(false, &control(id::HU_PROTOCOL_VERSION, vec![8, 2, 16, 0]));
    let value = capture.export().unwrap();
    let frames = value["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 4);
    assert_eq!(frames[0]["at_us"], 0);
    assert_eq!(frames[0]["direction"], "hu_to_md");
    assert_eq!(frames[1]["direction"], "md_to_hu");
    assert_eq!(frames[2]["payload_hex"], "ff0010");
    assert_eq!(frames[3]["payload_hex"], "08021000");
    assert_eq!(frames[3]["id"], id::HU_PROTOCOL_VERSION);
    assert_eq!(value["omitted"], 0);
    assert_eq!(capture.export().unwrap(), value);
}

#[test]
fn download_keeps_first_frames_and_reports_record_and_byte_limits() {
    let capture = Handshake::default();
    for _ in 0..4 {
        capture.observe(false, &control(id::HU_INFO, vec![0x81; PAYLOAD_BUDGET / 3]));
    }
    for _ in 0..MAX_RECORDS {
        capture.observe(true, &control(id::VIDEO_ENCODER_INIT_DONE, vec![]));
    }
    let sample = capture.export().unwrap();
    assert_eq!(sample["omitted"], 4);
    assert_eq!(sample["frames"].as_array().unwrap().len(), MAX_RECORDS);
    assert!(serde_json::to_vec(&sample).unwrap().len() < 256 * 1024);
}
