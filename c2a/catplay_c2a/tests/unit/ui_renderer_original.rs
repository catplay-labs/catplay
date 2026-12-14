use super::*;

#[test]
fn test_render() {
    use catplay_tracing::logger::setup_test_logger;
    setup_test_logger(true);
    let mut renderer = UiRenderer::new(1920, 720, 60, 168.0, None).unwrap();
    renderer
        .update(UiState::Connecting {
            device: "Test".into(),
            ticks: 2,
        })
        .unwrap();
    renderer.export_img_to_disk("test.png".into()).unwrap();
    renderer.export_h264_to_disk("test.h264".into()).unwrap();
}

#[test]
fn test_rendered_frame_can_be_serialized_by_transmitter() {
    use catplay_carplay::{clock::MediaClockSession, screen::ScreenFrame};

    let mut renderer = UiRenderer::new(800, 480, 60, 160.0, None).unwrap();
    let frame = renderer
        .render_and_encode_frame(
            UiState::Connecting {
                device: "Test".into(),
                ticks: 0,
            },
            Duration::ZERO,
            false,
        )
        .unwrap();

    assert!(!frame.data.is_empty(), "x264 must emit the first frame without requiring a flush");

    ScreenFrame::video_proxied(frame, 4, &MediaClockSession::new())
        .expect("renderer output must be accepted by the transmitter NAL serializer");
}

#[test]
fn test_waiting_for_connection_keyframe_cache_cycle() {
    use catplay_tracing::logger::setup_test_logger;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    setup_test_logger(true);

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let persist_dir = std::env::temp_dir().join(format!("catplay-ui-cache-test-{}-{unique}", std::process::id()));
    std::fs::create_dir(&persist_dir).unwrap();

    let mut renderer = UiRenderer::new(1920, 720, 60, 168.0, Some(persist_dir.clone())).unwrap();
    renderer
        .render_and_encode_frame(UiState::WaitingForConnection, Duration::ZERO, false)
        .unwrap();

    let cache_file = persist_dir.join("catplay_welcome.h264");
    assert!(cache_file.exists());

    renderer
        .render_and_encode_frame(UiState::WaitingForConnection, Duration::ZERO, false)
        .unwrap();

    std::fs::remove_file(cache_file).unwrap();
    std::fs::remove_dir(persist_dir).unwrap();
}
