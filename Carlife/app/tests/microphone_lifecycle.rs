use super::*;
use crate::test_support::TestHu;
use openlife_md::service as id;

use crate::test_support::{TCP_TEST, renderer};

#[tokio::test(flavor = "current_thread")]
async fn openlife_waits_for_explicit_start_then_sends_connection_video() {
    let _serial = TCP_TEST.lock().await;
    let link = CarManager::with_renderer(
        Config {
            carlife_transport: crate::config::CarLifeTransport::TcpListen,
            ..Config::default()
        },
        renderer(),
    );
    let (shutdown, stop) = watch::channel(false);
    let (_actions, actions) = mpsc::channel(4);
    let service_link = link.clone();
    let service = tokio::spawn(async move {
        service_link
            .run(
                AirPlayServerShared::new(),
                Monitor::new(crate::diagnostics::Diagnostics::new()),
                actions,
                stop,
            )
            .await
    });
    tokio::task::yield_now().await;
    let mut hu = TestHu::connect().await;
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    hu.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    // Unlike the old 1.5 s fallback, this OpenLife revision requires START.
    assert!(
        tokio::time::timeout(Duration::from_secs(2), hu.expect(id::VIDEO_DATA))
            .await
            .is_err()
    );
    hu.send(id::HU_VIDEO_ENCODER_START, &[]).await;
    let frame = tokio::time::timeout(Duration::from_secs(1), hu.expect(id::VIDEO_DATA)).await;
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        !frame
            .expect("explicit START must produce UI video")
            .body
            .is_empty()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn first_car_recorder_releases_after_legacy_video_reset() {
    let _serial = TCP_TEST.lock().await;
    use crate::{config::CarLifeTransport, diagnostics::Diagnostics};
    let config = Config {
        carlife_transport: CarLifeTransport::TcpListen,
        ..Config::default()
    };
    let link = CarManager::with_renderer(config, renderer());
    let (shutdown, stop) = watch::channel(false);
    let (_actions, actions) = mpsc::channel(4);
    let service_link = link.clone();
    let service = tokio::spawn(async move {
        let result = service_link
            .run(AirPlayServerShared::new(), Monitor::new(Diagnostics::new()), actions, stop)
            .await;
        if let Err(error) = &result {
            eprintln!("microphone lifecycle service stopped: {error:#?}");
        }
        result
    });
    tokio::task::yield_now().await;
    let mut hu = TestHu::connect().await;
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 1, 16, 0]).await;
    hu.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    hu.send(id::HU_VIDEO_ENCODER_START, &[]).await;
    let request = link.request_microphone();
    hu.expect(id::MIC_RECOG_START).await;
    hu.send(id::HU_VIDEO_ENCODER_RESET, &[]).await;
    drop(request);
    hu.expect(id::MIC_RECORD_END).await;
    assert_eq!(hu.expect(id::MODULE_STATUS).await.body, [8, 1, 18, 4, 8, 4, 16, 0]);
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!link.microphone_active());
}

#[test]
fn releasing_an_old_recorder_cannot_close_its_replacement() {
    let link = CarManager::new(Config::default());
    let old = link.request_microphone();
    let replacement = link.request_microphone();
    assert!(link.microphone_requested());
    drop(old);
    assert!(link.microphone_requested());
    drop(replacement);
    assert!(!link.microphone_requested());
}

#[test]
fn microphone_release_observes_both_completed_control_writes_with_debug_off() {
    let link = CarManager::new(Config::default());
    let monitor = Monitor::new(crate::diagnostics::Diagnostics::new());
    let host = Host {
        link: link.clone(),
        monitor: monitor.clone(),
        shared: AirPlayServerShared::new(),
    };
    host.state_changed(openlife_md::SessionState {
        microphone_active: true,
        ..Default::default()
    });
    assert!(link.microphone_active());
    host.state_changed(openlife_md::SessionState::default());
    assert!(!link.microphone_active());
    assert_eq!(link.voice_releases(), 0);
    host.voice_released();
    assert_eq!(link.voice_releases(), 1);
    assert!(
        monitor.diagnostics().status()["rings"]["protocol"].is_null(),
        "normal mode must not retain protocol payloads"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn tcp_hu_receives_recorder_release_before_service_shutdown_closes_sockets() {
    let _serial = TCP_TEST.lock().await;
    use crate::{config::CarLifeTransport, diagnostics::Diagnostics};

    let mut config = Config::default();
    config.carlife_transport = CarLifeTransport::TcpListen;
    config.carlife_tcp_bind = "127.0.0.1".parse().unwrap();
    let link = CarManager::with_renderer(config, renderer());
    let (shutdown, stop) = watch::channel(false);
    let (_actions, actions) = mpsc::channel(4);
    let service_link = link.clone();
    let service = tokio::spawn(async move {
        let result = service_link
            .run(AirPlayServerShared::new(), Monitor::new(Diagnostics::new()), actions, stop)
            .await;
        if let Err(error) = &result {
            eprintln!("microphone lifecycle service stopped: {error:#?}");
        }
        result
    });
    tokio::task::yield_now().await;
    let mut hu = TestHu::connect().await;
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    hu.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    hu.send(id::HU_VIDEO_ENCODER_START, &[]).await;

    let request = link.request_microphone();
    hu.expect(id::MIC_RECOG_START).await;
    drop(request);
    hu.expect(id::MIC_RECORD_END).await;
    assert_eq!(hu.expect(id::MODULE_STATUS).await.body, [8, 1, 18, 4, 8, 4, 16, 0]);

    // A packet already in flight after stop cannot tear down control or Media.
    hu.send(id::VR_MIC_DATA, &[0; 640]).await;
    let request = link.request_microphone();
    hu.expect(id::MIC_RECOG_START).await;
    shutdown.send_replace(true);
    hu.expect(id::MIC_RECORD_END).await;
    assert_eq!(hu.expect(id::MODULE_STATUS).await.body, [8, 1, 18, 4, 8, 4, 16, 0]);
    tokio::time::timeout(Duration::from_secs(2), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!link.microphone_active());
    assert!(link.voice_releases() >= 2);
    assert!(!link.ready());
    drop(request);
    drop(hu);
}

#[tokio::test]
async fn shutdown_cancels_the_initial_tcp_accept_before_a_head_unit_connects() {
    let _serial = TCP_TEST.lock().await;
    let link = CarManager::with_renderer(
        Config {
            carlife_transport: crate::config::CarLifeTransport::TcpListen,
            ..Config::default()
        },
        renderer(),
    );
    let (shutdown, stop) = watch::channel(false);
    let (_actions, actions) = mpsc::channel(4);
    let service = tokio::spawn(async move {
        link.run(
            AirPlayServerShared::new(),
            Monitor::new(crate::diagnostics::Diagnostics::new()),
            actions,
            stop,
        )
        .await
    });
    tokio::task::yield_now().await;
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), service)
        .await
        .expect("stop must not await HU sockets")
        .unwrap()
        .unwrap();
}
