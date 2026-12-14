use super::*;
#[test]
fn v12_encodes_all_screens_and_replaces_both_legacy_welcome_caches() {
    use catplay_carplay::{clock::MediaClockSession, screen::ScreenFrame};
    let dir = std::env::temp_dir().join(format!("p2l-v12-h264-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cache = KeyframeCacheFile::new(dir.join("catplay_welcome.h264"));
    let waiting = UiState::WaitingForConnection
        .with_broadcast_name("P2L-ly2872")
        .unwrap();
    for hash in ["ui-v1:WaitingForConnection", "p2l-connection-v7-1:P2L-ly2872"] {
        let mut renderer = UiRenderer::new(1280, 720, 30, 160., Some(dir.clone())).unwrap();
        let current = renderer.keyframe_cache_key(&waiting);
        let old = KeyframeCacheKey {
            hash: hash.into(),
            ..current.clone()
        };
        cache
            .store(
                &old,
                &KeyframeCacheEntry {
                    sps_pps: vec![1],
                    keyframe: vec![2],
                },
            )
            .unwrap();
        assert!(matches!(cache.load(&current), Err(KeyframeCacheFileError::OutOfDate)));
        let frame = renderer
            .render_and_encode_frame(waiting.clone(), Duration::ZERO, false)
            .unwrap();
        assert!(frame.data.len() > 2);
        assert_eq!(cache.load(&current).unwrap().keyframe, frame.data);
        assert!(matches!(cache.load(&old), Err(KeyframeCacheFileError::OutOfDate)));
        ScreenFrame::video_proxied(frame, 4, &MediaClockSession::new()).unwrap();
    }
    let mut renderer = UiRenderer::new(1280, 720, 30, 160., Some(dir.clone())).unwrap();
    let welcome = renderer
        .try_load_keyframe_cache(&waiting, Duration::ZERO)
        .unwrap();
    for state in [
        UiState::Connecting {
            device: String::new(),
            ticks: 0,
        },
        UiState::Pairing {
            device: String::new(),
            pin: "000042".into(),
        },
    ] {
        assert!(state.cache_file_name().is_none());
        let frame = renderer
            .render_and_encode_frame(state, Duration::ZERO, false)
            .unwrap();
        assert!(frame.data.len() > 2);
        ScreenFrame::video_proxied(frame, 4, &MediaClockSession::new()).unwrap();
    }
    assert_eq!(
        cache
            .load(&renderer.keyframe_cache_key(&waiting))
            .unwrap()
            .keyframe,
        welcome.data
    );
    std::fs::remove_file(cache.path()).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
