use super::*;
use crate::rtsp_frame::RtspError;
use catplay_hap::{HomekitStorageFile, HomekitStorageRef};
use catplay_util::{EventReconciler, EventSleeper};
use std::{
    net::TcpListener,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::sync::Notify;

// Simulates the last pairing write by an accepted RTSP session during teardown.
struct PairingWriter {
    homekit: HomekitStorageRef,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    finished: Arc<AtomicBool>,
}
impl AsyncShutdown for PairingWriter {
    async fn shutdown(&mut self) {
        if !self.finished.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
            self.homekit
                .add_paired(self.homekit.device_id(), [7; 32])
                .unwrap();
            self.finished.store(true, Ordering::SeqCst);
        }
    }
}
impl EventSleeper for PairingWriter {}
impl EventReconciler for PairingWriter {
    type Error = RtspError;
}
#[async_trait::async_trait]
impl AirPlayReceiverSink for PairingWriter {}

#[tokio::test]
async fn shutdown_waits_for_real_accepted_rtsp_session_pairing_writer() {
    let homekit = HomekitStorageFile::memory();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let finished = Arc::new(AtomicBool::new(false));
    let shared = AirPlayServerShared::new();
    let mac = MacAddr6::new(1, 2, 3, 4, 5, 6);
    let factory = {
        let homekit = homekit.clone();
        let entered = entered.clone();
        let release = release.clone();
        let finished = finished.clone();
        move || PairingWriter {
            homekit: homekit.clone(),
            entered: entered.clone(),
            release: release.clone(),
            finished: finished.clone(),
        }
    };
    let mut server = AirPlayServer::new(
        0,
        mac,
        "lo",
        homekit.clone(),
        None,
        shared.clone(),
        AirPlayReceiverProfile::CarPlay,
        factory,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(Notify::new());
    let ready = accepted.clone();
    let sink = server.sink.clone();
    let storage = homekit.clone();
    server.listener_handle = Some(
        TcpServer::new_with_listeners(vec![listener], move |_| {
            let session = AirPlayReceiver::new(
                "lo",
                mac,
                storage.clone(),
                None,
                shared.clone(),
                sink(),
                AirPlayReceiverProfile::CarPlay,
            );
            ready.notify_one();
            RtspReceiver::new(session)
        })
        .unwrap(),
    );
    let _client = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), accepted.notified())
        .await
        .unwrap();
    let stop = server.shutdown();
    tokio::pin!(stop);
    tokio::select! {
        _ = entered.notified() => {},
        _ = &mut stop => panic!("server returned before the accepted pairing writer stopped"),
        _ = tokio::time::sleep(Duration::from_secs(1)) => panic!("session shutdown was never requested"),
    }
    assert!(!finished.load(Ordering::SeqCst));
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut stop)
            .await
            .is_err()
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), &mut stop)
        .await
        .unwrap();
    assert!(finished.load(Ordering::SeqCst));
    assert_eq!(homekit.find_paired_by_id(&homekit.device_id()), Some([7; 32]));
    assert!(
        tokio::net::TcpStream::connect(addr).await.is_err(),
        "the ingress listener must also be closed"
    );
}
