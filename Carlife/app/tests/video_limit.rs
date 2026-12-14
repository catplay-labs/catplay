use super::*;
use crate::{diagnostics::Diagnostics, proxy_rpc::proxy_screen::Screen};
use catplay_carplay::{screen::rx::ScreenReceiverSink, video::EncodedVideoFrame};
const VIDEO_FRAME_BYTES: usize = 580000;

fn picture(size: usize, idr: bool) -> Bytes {
    let mut bytes = vec![0x88; size];
    bytes[..5].copy_from_slice(&[0, 0, 0, 1, if idr { 0x65 } else { 0x41 }]);
    Bytes::from(bytes)
}

fn frame(bytes: Bytes) -> EncodedVideoFrame {
    let mut frame = (crate::test_support::renderer())(std::path::Path::new("/tmp"), 30, UiState::WaitingForConnection).unwrap();
    frame.data = bytes::BytesMut::from(bytes.as_ref());
    frame
}

#[tokio::test]
async fn first_oversize_phone_idr_keeps_ui_hidden_and_recovers_without_session_error() {
    for raw_size in [VIDEO_FRAME_BYTES - 12 + 1, 1024 * 1024 - 12 + 1] {
        let link = CarManager::new(Config::default());
        let mut hu = peer::Peer::connect(&link).await;
        link.record_phone(1);
        let monitor = Monitor::new(Diagnostics::new());
        let mut screen = Screen::new(link.clone(), monitor, 1);
        screen.on_connected().await.unwrap();
        let oversized = frame(picture(raw_size, true));
        let config = oversized.config.clone().unwrap();
        assert_eq!(config.avcc.sps_pps.len(), 12);
        screen.set_avcc_config(config).await.unwrap();
        screen.process_frame(oversized).await.unwrap();
        assert!(!link.phone_projection_active());
        assert_eq!(link.0.video_rejected.load(Ordering::Relaxed), 1);
        assert!(link.0.idr_requested.load(Ordering::Acquire));
        screen
            .process_frame(frame(picture(32, false)))
            .await
            .unwrap();
        assert_eq!(link.0.video_frames.load(Ordering::Relaxed), 0);
        assert!(!link.phone_projection_active());

        let recovery = frame(picture(VIDEO_FRAME_BYTES - 12, true));
        let original = recovery.data.clone();
        screen.process_frame(recovery).await.unwrap();
        assert!(link.phone_projection_active());
        assert!(!link.0.idr_requested.load(Ordering::Acquire));
        let sent = hu.expect(id::VIDEO_DATA).await;
        assert_eq!(sent.body.len(), VIDEO_FRAME_BYTES);
        assert_eq!(&sent.body[..12], &[0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 1]);
        assert_eq!(&sent.body[12..], original);
        let delta = picture(32, false);
        screen.process_frame(frame(delta.clone())).await.unwrap();
        assert_eq!(hu.expect(id::VIDEO_DATA).await.body, delta);
    }
}

#[tokio::test]
async fn connection_ui_obeys_the_same_limit_and_recovers_with_a_compliant_picture() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::connect(&link).await;
    link.ui_video(picture(VIDEO_FRAME_BYTES + 1, true), 1);
    assert_eq!(link.0.video_frames.load(Ordering::Relaxed), 0);
    assert!(link.0.idr_requested.load(Ordering::Acquire));
    let compliant = picture(VIDEO_FRAME_BYTES, true);
    link.ui_video(compliant.clone(), 2);
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body, compliant);
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
    assert!(!link.phone_projection_active());
}

#[tokio::test]
async fn running_phone_stream_drops_oversize_idr_and_delta_then_waits_for_recovery() {
    for idr in [false, true] {
        let link = CarManager::new(Config::default());
        let mut hu = peer::Peer::connect(&link).await;
        link.record_phone(1);
        let mut screen = Screen::new(link.clone(), Monitor::new(Diagnostics::new()), 1);
        screen.on_connected().await.unwrap();
        let initial = frame(picture(32, true));
        screen
            .set_avcc_config(initial.config.clone().unwrap())
            .await
            .unwrap();
        screen.process_frame(initial).await.unwrap();
        assert_eq!(hu.expect(id::VIDEO_DATA).await.body.len(), 44);
        screen
            .process_frame(frame(picture(VIDEO_FRAME_BYTES + 1, idr)))
            .await
            .unwrap();
        assert!(link.0.idr_requested.load(Ordering::Acquire));
        screen
            .process_frame(frame(picture(32, false)))
            .await
            .unwrap();
        assert!(link.0.idr_requested.load(Ordering::Acquire));
        screen
            .process_frame(frame(picture(32, true)))
            .await
            .unwrap();
        assert_eq!(hu.expect(id::VIDEO_DATA).await.body.len(), 44);
        assert!(!link.0.idr_requested.load(Ordering::Acquire));
        let delta = picture(32, false);
        screen.process_frame(frame(delta.clone())).await.unwrap();
        assert_eq!(hu.expect(id::VIDEO_DATA).await.body, delta);
    }
}
