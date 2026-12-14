use super::*;
use catplay_carplay::rtsp_frame::RtspError;
use catplay_hap::HomekitStorageFile;
use catplay_util::{EventReconciler, EventSleeper};
use std::{
    fs,
    sync::atomic::{AtomicU64, Ordering},
};

struct Sink;

#[test]
fn adapter_retry_runs_even_when_the_default_agent_is_still_answering() {
    let now = tokio::time::Instant::now();
    let retry = now + Duration::from_secs(1);
    assert!(pairing_setup_due(false, None, now));
    assert!(!pairing_setup_due(true, None, now));
    for active in [true, false] {
        assert!(!pairing_setup_due(active, Some(retry), now + Duration::from_millis(500)));
        assert!(pairing_setup_due(active, Some(retry), retry));
    }
}

impl AsyncShutdown for Sink {}
impl EventSleeper for Sink {}
impl EventReconciler for Sink {
    type Error = RtspError;
}
#[async_trait::async_trait]
impl AirPlayReceiverSink for Sink {}

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "p2l-ingress-reset-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[tokio::test]
async fn ingress_reset_ack_clears_live_homekit_and_stays_quiescent_without_system_restart() {
    let dir = Directory::new();
    let path = dir.0.join("config.toml");
    let config = Config {
        persist_dir: dir.0.clone(),
        ..Config::default()
    };
    config.save(&path, false).unwrap();
    let homekit = HomekitStorageFile::file(dir.0.join("homekit_rx_db.bin").to_str().unwrap()).unwrap();
    let peer = homekit.device_id();
    homekit.add_paired(peer, [8; 32]).unwrap();
    let cache = dir.0.join("catplay_last_connect.txt");
    fs::write(&cache, "01:02:03:04:05:06\n").unwrap();
    let mut receiver = CarPlayWirelessGadget::new(
        homekit.clone(),
        None,
        AirPlayServerShared::new(),
        "P2L",
        "hci0",
        "lo",
        "P2L",
        Some("12345678"),
        true,
        Some(6),
        Some(cache.to_str().unwrap()),
        || Sink,
    );
    let (callback, mut requests) = pairing_reset_channel();
    let request = callback();
    tokio::pin!(request);
    let reply = tokio::select! {
        reply = requests.recv() => reply.unwrap(),
        _ = &mut request => panic!("Web callback acknowledged reset before ingress processed it"),
    };
    let result = erase_ingress_pairings(receiver.child_mut(), &homekit, async { Ok(2) }).await;
    reply.send(result).unwrap();
    assert_eq!(request.await.unwrap(), 2);
    assert_eq!(homekit.find_paired_by_id(&peer), None);
    assert!(homekit.paired_ids().is_empty());
    Config::restore_defaults(&path, true, false).unwrap();
    for _ in 0..4 {
        receiver.reconcile().await.unwrap();
        assert!(!cache.exists());
        assert!(!dir.0.join("homekit_rx_db.bin").exists());
    }
}

#[tokio::test]
async fn ingress_reset_propagates_bluetooth_erase_failure_without_resuming_ingress() {
    let homekit = HomekitStorageFile::memory();
    let mut receiver = CarPlayWirelessGadget::new(
        homekit.clone(),
        None,
        AirPlayServerShared::new(),
        "P2L",
        "hci0",
        "lo",
        "P2L",
        None,
        true,
        Some(6),
        None,
        || Sink,
    );
    let error = erase_ingress_pairings(receiver.child_mut(), &homekit, async {
        Err("BlueZ RemoveDevice test failure".into())
    })
    .await
    .unwrap_err();
    assert!(error.to_string().contains("BlueZ RemoveDevice"));
    receiver.reconcile().await.unwrap();
    assert_eq!(
        receiver.state(),
        &Ok(catplay_carplay_rx_gadget::CarPlayWirelessGadgetState::Passive)
    );
}
