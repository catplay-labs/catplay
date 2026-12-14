use super::*;
const VIDEO_FRAMES: usize = 8;

#[test]
fn screen_open_stops_ui_and_queued_ui_clears_before_phone_idr() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let ui = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]);
    let delta = Bytes::from_static(&[0, 0, 0, 1, 0x41, 2]);
    let phone = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    link.ui_video(ui.clone(), 1);
    link.ui_video(ui.clone(), 2);
    link.record_phone(1);
    assert!(matches!(link.ui_state(), UiState::Connecting { .. }));
    link.phone_screen_started(1, 1);
    assert_eq!(link.ui_state(), UiState::Hidden);
    link.ui_video(ui.clone(), 2);
    assert_eq!(video.snapshot().queued_frames, 0);
    link.phone_video(1, 1, delta.clone(), 2, false);
    assert!(!link.phone_projection_active());
    assert!(link.0.idr_requested.load(Ordering::Acquire));
    link.phone_video(1, 1, phone.clone(), 3, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    link.ui_video(ui.clone(), 4);
    assert_eq!(video.try_recv().unwrap().data, phone);
    assert!(video.try_recv().is_none());
    link.phone_video(1, 1, delta, 5, false);
    assert!(link.release_phone(1));
    link.ui_video(ui.clone(), 6);
    assert_eq!(link.ui_state(), UiState::WaitingForConnection);
    assert_eq!(video.try_recv().unwrap().data, ui);
    assert!(video.try_recv().is_none());
}

#[test]
fn waiting_page_and_phone_burst_survive_eight_queued_frames_in_order() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let ui = Bytes::from_static(&[0, 0, 0, 1, 0x65, 0]);
    link.ui_video(ui, 0);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    for n in 1..=8u8 {
        let nal = if n == 1 { 0x65 } else { 0x41 };
        let frame = Bytes::from(vec![0, 0, 0, 1, nal, n]);
        link.phone_video(1, 1, frame, u32::from(n) * 33, n == 1);
    }
    assert_eq!(video.snapshot().queued_frames, 8);
    for n in 1..=8u8 {
        assert_eq!(video.try_recv().unwrap().data[5], n);
    }
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
}

#[test]
fn connection_page_unrelated_receiver_and_rejected_idr_do_not_change_input_owner() {
    let link = CarManager::new(Config::default());
    link.0.outlet.take_video().unwrap();
    let phone = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    link.phone_video(1, 1, phone.clone(), 1, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.phone_projection_active(), "disabled video rejected the IDR");
    link.0.video_enabled.store(true, Ordering::Release);
    link.phone_video(1, 1, phone.clone(), 2, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.release_phone(2));
    link.phone_screen_stopped(2, 2);
    assert_eq!(link.ui_state(), UiState::Hidden);
    link.record_phone(3);
    link.phone_screen_started(3, 3);
    link.phone_video(1, 1, phone, 3, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.phone_projection_active());
    assert!(!link.release_phone(1));
    assert!(link.release_phone(3));
}

#[path = "input_lifecycle.rs"]
mod input_lifecycle;

#[test]
fn retiring_phone_discards_queued_video_before_the_next_ui_tick() {
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    for retire in [
        |link: &CarManager, owner| link.phone_screen_stopped(owner, owner),
        |link: &CarManager, owner| {
            assert!(link.release_phone(owner));
        },
        |link: &CarManager, _| link.record_phone(2),
    ] {
        let link = CarManager::new(Config::default());
        let video = link.0.outlet.take_video().unwrap();
        link.0.video_enabled.store(true, Ordering::Release);
        link.record_phone(1);
        link.phone_screen_started(1, 1);
        link.phone_video(1, 1, idr.clone(), 1, true);
        assert_eq!(video.snapshot().queued_frames, 1);
        retire(&link, 1);
        assert!(video.try_recv().is_none());
        link.ui_video(idr.clone(), 2);
        link.phone_screen_stopped(1, 1);
        assert_eq!(video.try_recv().unwrap().data, idr);
    }
}

#[test]
fn replacing_phone_reclaims_all_video_slots_and_respects_pause() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let old = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    let fresh = Bytes::from_static(&[0, 0, 0, 1, 0x65, 5]);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    for _ in 0..VIDEO_FRAMES {
        link.phone_video(1, 1, old.clone(), 1, true);
    }
    assert_eq!(video.snapshot().queued_frames, VIDEO_FRAMES);
    link.record_phone(2);
    link.phone_screen_started(2, 2);
    assert_eq!(video.snapshot().queued_frames, 0);
    link.phone_video(2, 2, fresh.clone(), 4, true);
    assert_eq!(video.try_recv().unwrap().data, fresh);
    link.0.video_enabled.store(false, Ordering::Release);
    link.record_phone(3);
    link.phone_screen_started(3, 3);
    link.phone_video(3, 3, old.clone(), 5, false);
    link.phone_video(3, 3, old, 6, true);
    assert!(video.try_recv().is_none());
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
}

#[test]
fn board_projection_indicator_requires_accepted_phone_video_and_enabled_output() {
    let link = CarManager::new(Config::default());
    link.0.outlet.take_video().unwrap();
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    let delta = Bytes::from_static(&[0, 0, 0, 1, 0x41, 2]);
    assert!(!link.phone_projection_active());
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    assert!(!link.phone_projection_active());
    link.0.video_enabled.store(true, Ordering::Release);
    link.ui_video(idr.clone(), 1);
    assert!(!link.phone_projection_active(), "connection UI is not phone projection");
    link.phone_video(1, 1, delta, 2, false);
    assert!(!link.phone_projection_active(), "phone needs an accepted IDR");
    link.phone_video(1, 1, idr.clone(), 3, true);
    assert!(link.phone_projection_active());
    link.0.video_enabled.store(false, Ordering::Release);
    assert!(!link.phone_projection_active(), "HU pause stops the indicator");
    link.0.video_enabled.store(true, Ordering::Release);
    assert!(link.phone_projection_active());
    link.phone_screen_stopped(1, 1);
    assert!(!link.phone_projection_active());
    link.phone_screen_started(1, 1);
    link.phone_video(1, 1, idr, 4, true);
    assert!(link.phone_projection_active());
    assert!(link.release_phone(1));
    assert!(!link.phone_projection_active());
}

#[test]
fn first_phone_idr_replaces_a_full_waiting_page_queue() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let ui = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]);
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    let delta = Bytes::from_static(&[0, 0, 0, 1, 0x41, 2]);
    for _ in 0..VIDEO_FRAMES {
        link.ui_video(ui.clone(), 1);
    }
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    link.phone_video(1, 1, idr.clone(), 4, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(link.phone_projection_active());
    assert!(link.0.video_source.lock().unwrap().phone_ready());
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
    link.ui_video(ui, 5);
    link.phone_video(1, 1, delta.clone(), 6, false);
    assert_eq!(video.try_recv().unwrap().data, idr);
    assert_eq!(video.try_recv().unwrap().data, delta);
    assert!(video.try_recv().is_none());
}

#[tokio::test]
async fn rejected_first_idr_keeps_ui_stopped_until_a_recovery_idr_is_accepted() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::connect(&link).await;
    let ui = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]);
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    let delta = Bytes::from_static(&[0, 0, 0, 1, 0x41, 2]);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    let mut oversized = vec![0; 580000 + 1];
    oversized[..idr.len()].copy_from_slice(&idr);
    link.phone_video(1, 1, oversized.into(), 4, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.phone_projection_active());
    assert!(!link.0.video_source.lock().unwrap().phone_ready());
    assert!(link.0.idr_requested.load(Ordering::Acquire));
    link.ui_video(ui, 5);
    assert_eq!(
        link.0.video_frames.load(Ordering::Relaxed),
        0,
        "UI stays stopped after a rejected IDR"
    );
    for n in 6..106 {
        link.phone_video(1, 1, delta.clone(), n, false);
    }
    assert_eq!(link.0.video_frames.load(Ordering::Relaxed), 0);
    link.phone_video(1, 1, idr.clone(), 7, true);
    assert!(link.phone_projection_active());
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body, idr);
    link.phone_video(1, 1, delta.clone(), 8, false);
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body, delta);
    tokio::time::sleep(Duration::from_millis(1510)).await;
    assert!(
        !link.0.idr_requested.load(Ordering::Acquire),
        "accepted IDR cancels pending P-frame recovery"
    );
}

#[test]
fn stopped_or_replaced_stream_cannot_publish_frames_or_stop_its_successor() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.0.video_enabled.store(true, Ordering::Release);
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    link.record_phone(1);
    link.phone_screen_started(1, 10);
    link.phone_video(1, 10, idr.clone(), 1, true);
    link.phone_screen_stopped(1, 10);
    link.phone_video(1, 10, idr.clone(), 2, true);
    assert!(video.try_recv().is_none());
    assert!(matches!(link.ui_state(), UiState::Connecting { .. }));
    link.phone_screen_started(1, 11);
    link.phone_screen_stopped(1, 10);
    link.phone_video(1, 10, idr.clone(), 3, true);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.phone_projection_active());
    assert!(video.try_recv().is_none());
    link.phone_video(1, 11, idr.clone(), 4, true);
    assert!(link.phone_projection_active());
    link.record_phone(2);
    link.phone_screen_started(1, 10);
    link.phone_screen_stopped(1, 11);
    link.phone_video(1, 10, idr.clone(), 5, true);
    assert!(!link.release_phone(1));
    assert!(matches!(link.ui_state(), UiState::Connecting { .. }));
    assert!(video.try_recv().is_none());
    link.phone_screen_started(2, 20);
    link.phone_video(2, 20, idr.clone(), 6, true);
    assert_eq!(video.try_recv().unwrap().data, idr);
}

#[test]
fn pre_record_screen_stops_ui_and_late_callbacks_after_release_are_ignored() {
    let link = CarManager::new(Config::default());
    link.0.outlet.take_video().unwrap();
    link.open_phone(1);
    assert_eq!(link.ui_state(), UiState::WaitingForConnection);
    link.phone_screen_started(1, 10);
    assert_eq!(link.ui_state(), UiState::Hidden);
    assert!(!link.phone_projection_active());
    assert!(!link.release_phone(1), "RECORD never selected an input owner");
    link.phone_screen_started(1, 10);
    assert_eq!(link.ui_state(), UiState::WaitingForConnection);
    link.open_phone(2);
    link.phone_screen_started(1, 11);
    link.phone_screen_stopped(1, 10);
    assert_eq!(link.ui_state(), UiState::WaitingForConnection);
    link.phone_screen_started(2, 20);
    link.record_phone(2);
    assert_eq!(link.ui_state(), UiState::Hidden);
    link.phone_screen_stopped(1, 11);
    assert_eq!(link.ui_state(), UiState::Hidden);
}

#[test]
fn hu_pause_before_first_idr_resumes_without_ui() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 3]);
    link.phone_video(1, 1, idr.clone(), 1, true);
    link.ui_video(idr.clone(), 2);
    assert!(video.try_recv().is_none());
    assert!(!link.phone_projection_active());
    link.0.video_enabled.store(true, Ordering::Release);
    link.ui_video(idr.clone(), 3);
    assert!(video.try_recv().is_none());
    link.phone_video(1, 1, idr.clone(), 4, true);
    assert_eq!(video.try_recv().unwrap().data, idr);
    assert!(link.phone_projection_active());
}

#[path = "screen_tcp_lifecycle.rs"]
mod screen_tcp_lifecycle;

#[test]
fn openlife_backpressure_requests_an_idr_and_keeps_bounded_video() {
    let link = CarManager::new(Config::default());
    let video = link.0.outlet.take_video().unwrap();
    let requests = link.0.outlet.keyframe_requests();
    link.0.video_enabled.store(true, Ordering::Release);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    for n in 0..10 {
        link.phone_video(1, 1, Bytes::from(vec![n]), n.into(), n == 0);
    }
    assert_eq!(video.snapshot().queued_frames, 8);
    assert!(requests.has_changed().unwrap());
    assert!(video.try_recv().unwrap().keyframe);
}
#[test]
fn no_reader_cannot_take_input_ownership() {
    let link = CarManager::new(Config::default());
    link.0.video_enabled.store(true, Ordering::Release);
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    link.phone_video(1, 1, Bytes::from_static(&[1]), 1, true);
    assert!(!link.phone_projection_active());
}
#[tokio::test]
async fn v2_reset_without_another_start_allows_the_recovery_idr() {
    let link = CarManager::new(Config::default());
    let mut peer = peer::Peer::connect(&link).await;
    peer.send(id::HU_VIDEO_ENCODER_RESET, &[]).await;
    peer.send(id::HU_DATA_SUBSCRIBE, &[8, 1, 18, 2, 8, 0]).await;
    peer.expect(id::DATA_SUBSCRIBE_DONE).await;
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]);
    link.ui_video(idr.clone(), 0);
    assert_eq!(peer.expect(id::VIDEO_DATA).await.body, idr);
}

#[tokio::test]
async fn honda_queue_pressure_breaks_the_delta_chain_until_an_idr() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::connect(&link).await;
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    // No await between pictures so the session cannot drain its video outlet.
    link.phone_video(1, 1, Bytes::from(vec![1; 200 * 1024]), 1, true);
    link.phone_video(1, 1, Bytes::from(vec![2; 64 * 1024]), 2, false);
    assert_eq!(link.0.video_frames.load(Ordering::Relaxed), 1);
    assert_eq!(link.0.video_rejected.load(Ordering::Relaxed), 1);
    assert!(link.0.idr_requested.load(Ordering::Acquire));
    link.phone_video(1, 1, Bytes::from_static(&[3]), 3, false);
    link.phone_video(1, 1, Bytes::from_static(&[4]), 4, true);
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body, [4]);
    assert!(!link.0.idr_requested.load(Ordering::Acquire));
}

#[tokio::test]
async fn honda_pause_keeps_video_alive_and_both_foreground_signals_resume_on_idr() {
    let link = CarManager::new(Config::default());
    let mut hu = peer::Peer::connect(&link).await;
    link.record_phone(1);
    link.phone_screen_started(1, 1);
    link.phone_video(1, 1, Bytes::from_static(&[1]), 1, true);
    assert_eq!(hu.expect(id::VIDEO_DATA).await.body, [1]);
    for signal in [id::HU_GO_TO_FOREGROUND, id::HU_VEHICLE_FOREGROUND] {
        hu.send(id::HU_VIDEO_ENCODER_PAUSE, &[]).await;
        hu.send(id::HU_DATA_SUBSCRIBE, &[8, 1, 18, 2, 8, 0]).await;
        hu.expect(id::DATA_SUBSCRIBE_DONE).await;
        assert!(!link.0.video_enabled.load(Ordering::Acquire));
        if signal == id::HU_GO_TO_FOREGROUND {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let message = hu.next().await;
                    if message.service_type == id::VIDEO_DATA {
                        assert!(message.body.is_empty());
                        break;
                    }
                }
            })
            .await
            .unwrap();
        }
        hu.send(signal, &[]).await;
        hu.send(id::HU_DATA_SUBSCRIBE, &[8, 1, 18, 2, 8, 0]).await;
        hu.expect(id::DATA_SUBSCRIBE_DONE).await;
        assert!(link.0.video_enabled.load(Ordering::Acquire));
        link.phone_video(1, 1, Bytes::from_static(&[2]), 2, false);
        link.phone_video(1, 1, Bytes::from_static(&[3]), 3, true);
        assert_eq!(hu.expect(id::VIDEO_DATA).await.body, [3]);
    }
}

#[tokio::test]
async fn honda_first_init_uses_720p_and_the_configured_frame_rate_but_waits_for_start() {
    use openlife_md::proto::{VideoEncoderInfo, decode_video_encoder_info, video_encoder_info};
    let mut config = Config::default();
    config.playback.max_video_fps = 25;
    let link = CarManager::new(config);
    let mut hu = peer::Peer::new(&link).await;
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    hu.expect(id::MD_INFO).await;
    hu.send(id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
    hu.expect(id::MODULE_STATUS).await;
    let request = video_encoder_info(VideoEncoderInfo {
        width: 1024,
        height: 768,
        frame_rate: 30,
    });
    hu.send(id::HU_VIDEO_ENCODER_INIT, &request).await;
    let answer = hu.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    assert_eq!(
        decode_video_encoder_info(&answer.body),
        VideoEncoderInfo {
            width: 1280,
            height: 720,
            frame_rate: 25
        }
    );
    hu.send(id::HU_VEHICLE_FOREGROUND, &[]).await;
    hu.send(id::HU_GO_TO_FOREGROUND, &[]).await;
    hu.expect(id::GO_TO_FOREGROUND_RESPONSE).await;
    assert!(!link.0.video_enabled.load(Ordering::Acquire));
}
