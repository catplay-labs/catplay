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
