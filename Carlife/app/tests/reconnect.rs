use super::*;
use crate::{
    config::CarLifeTransport,
    diagnostics::Diagnostics,
    test_support::{TCP_TEST, renderer},
};
use catplay_carplay::carplay_rx::AirPlayReceiverSink;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::{sleep, timeout},
};

use crate::test_support::channels;
async fn send(socket: &mut TcpStream, service: u32, body: &[u8]) {
    socket
        .write_all(&openlife_md::frame::encode(1, service, 0, body))
        .await
        .unwrap();
}

async fn wait_until(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(2), async {
        while !check() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("CarLife state transition");
}

#[tokio::test]
async fn bad_frame_eof_and_recording_disconnect_leave_one_service_ready_for_another_hu() {
    let _serial = TCP_TEST.lock().await;
    let link = CarManager::with_renderer(
        Config {
            carlife_transport: CarLifeTransport::TcpListen,
            ..Config::default()
        },
        renderer(),
    );
    let diagnostics = Diagnostics::new();
    let monitor = Monitor::new(diagnostics.clone());
    let (shutdown, stop) = watch::channel(false);
    let (actions, rx) = mpsc::channel(4);
    let socket = std::env::temp_dir().join(format!("p2l-reconnect-{}.sock", std::process::id()));
    let web_path = socket.clone();
    let web_stop = stop.clone();
    let web_state = Arc::new(crate::web::WebState {
        next_call: link.0.next_call.clone(),
        next_hangup_recovery: link.0.next_hangup_recovery.clone(),
        applied_config: link.config().clone(),
        config: Arc::new(std::sync::RwLock::new(link.config().clone())),
        config_path: socket.with_extension("toml"),
        ram_only: true,
        diagnostics: diagnostics.clone(),
        erase_pairings: Arc::new(|| unreachable!()),
        hu_sample: Arc::new(|| None),
        actions: actions.clone(),
    });
    let web = tokio::spawn(async move { crate::web::serve_unix(&web_path, web_state, web_stop).await });
    let service_link = link.clone();
    let phone_monitor = monitor.clone();
    let service = tokio::spawn(async move {
        service_link
            .run(AirPlayServerShared::new(), monitor, rx, stop)
            .await
    });
    let mut broken = channels().await;
    broken[0].write_all(&[0; 8]).await.unwrap();
    wait_until(|| {
        diagnostics.status()["log_tail"]
            .as_str()
            .unwrap()
            .contains("service 0x0 on channel 1")
    })
    .await;
    drop(broken);
    assert!(!link.ready());
    assert!(link.0.session.lock().unwrap().is_none());
    let (reply, result) = oneshot::channel();
    actions
        .send(DiagnosticAction::TestHud { reply })
        .await
        .unwrap();
    assert!(
        result
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("not connected")
    );
    for round in 0..3 {
        let mut hu = channels().await;
        send(&mut hu[0], id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
        if round == 0 {
            send(&mut hu[0], id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
        }
        send(&mut hu[0], id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30]).await;
        send(&mut hu[0], id::HU_VIDEO_ENCODER_START, &[]).await;
        wait_until(|| link.ready() && link.0.video_enabled.load(Ordering::Acquire)).await;
        assert_eq!(
            link.hu_sample().unwrap()["frames"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["id"] == id::HU_PROTOCOL_VERSION)
                .count(),
            1
        );
        assert!(link.0.video_source.lock().unwrap().receiver.is_none());
        let mut phone = crate::test_support::phone(&link, &phone_monitor);
        phone.on_initial_setup().await.unwrap();
        phone.on_record().await.unwrap();
        let owner = link.0.video_source.lock().unwrap().owner.unwrap();
        link.phone_screen_started(owner, 2);
        link.phone_video(owner, 2, Bytes::from_static(&[0, 0, 0, 1, 0x41, 1]), 0, false);
        assert!(!link.phone_projection_active());
        link.phone_video(owner, 2, Bytes::from_static(&[0, 0, 0, 1, 0x65, 1]), 1, true);
        assert!(link.phone_projection_active());
        let (reply, result) = oneshot::channel();
        actions
            .send(DiagnosticAction::RecordCh5 { reply })
            .await
            .unwrap();
        wait_until(|| link.microphone_active()).await;
        if round == 1 {
            hu[0].write_all(&[0; 8]).await.unwrap();
        } else {
            drop(hu);
        }
        wait_until(|| !link.ready()).await;
        assert!(
            timeout(Duration::from_secs(1), result)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert!(!link.voice_ready() && !link.phone_projection_active());
        assert!(!link.microphone_active());
        assert!(!link.microphone_requested());
        assert!(link.owns_voice(0));
        assert!(link.0.session.lock().unwrap().is_none());
        assert!(!service.is_finished());
        let mut client = tokio::net::UnixStream::connect(&socket).await.unwrap();
        client
            .write_all(b"GET /carlife/api/status HTTP/1.1\r\nHost: box\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        timeout(Duration::from_secs(1), client.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("CarLife HU connection failed"));
    }
    shutdown.send_replace(true);
    timeout(Duration::from_millis(500), service)
        .await
        .expect("shutdown cancels backoff")
        .unwrap()
        .unwrap();
    web.await.unwrap().unwrap();
}
