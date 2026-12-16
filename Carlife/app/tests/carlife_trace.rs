use super::*;
#[tokio::test]
async fn handshake_capture_excludes_outgoing_pairing_video_without_losing_control() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::connect(&link).await;
    link.ui_video(Bytes::from(vec![0x65; 19 * 1024]), 0);
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body.len(), 19 * 1024);
    let sample = link.hu_sample().unwrap();
    let frames = sample["frames"].as_array().unwrap();
    assert!(frames.iter().any(|m| m["id"] == id::HU_PROTOCOL_VERSION));
    assert!(frames.iter().any(|m| m["id"] == id::MD_INFO));
    assert!(frames.iter().all(|m| m["id"] != id::VIDEO_DATA));
}

#[tokio::test]
async fn detailed_capture_exports_readable_and_raw_control_separately() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::new(&link).await;
    let diagnostics = hu.monitor.diagnostics().clone();
    assert!(diagnostics.export()["protocol"].is_null());

    diagnostics.set_debug(true);
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    hu.expect(id::MD_INFO).await;
    let export = diagnostics.export();
    let log = export["log"]["text"].as_str().unwrap();
    assert!(
        log.lines()
            .any(|line| line.contains("openlife_trace: ") && line.chars().any(|c| ('一'..='龥').contains(&c)))
    );
    let raw = export["protocol"]["text"].as_str().unwrap();
    assert!(raw.contains("HU->MD") && raw.contains("hex=08021000"));
    assert!(raw.contains("MD->HU"));

    diagnostics.set_debug(false);
    let stopped = diagnostics.export();
    assert!(stopped["protocol"].is_null());
    assert!(
        !stopped["log"]["text"]
            .as_str()
            .unwrap()
            .contains("openlife_trace: ")
    );
    assert!(link.hu_sample().is_some());
}
