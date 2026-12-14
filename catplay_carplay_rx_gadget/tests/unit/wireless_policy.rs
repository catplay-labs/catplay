use super::*;
use catplay_carplay::rtsp_frame::RtspError;
use catplay_hap::HomekitStorageFile;
use catplay_iap2_client::{CsmClient, CsmRemote, CsmSession, tokio::AsyncClient};
use catplay_util::{EventReconciler, EventSleeper};
use std::sync::atomic::{AtomicU64, Ordering};

struct Sink;
impl AsyncShutdown for Sink {}
impl EventSleeper for Sink {}
impl EventReconciler for Sink {
    type Error = RtspError;
}
#[async_trait::async_trait]
impl AirPlayReceiverSink for Sink {}

fn gadget(cache: Option<&str>) -> Reconciler<CarPlayWirelessGadget<Sink>> {
    CarPlayWirelessGadget::new(
        HomekitStorageFile::memory(),
        None,
        AirPlayServerShared::new(),
        "P2L",
        "hci0",
        "wlan0",
        "P2L",
        Some("12345678"),
        true,
        Some(6),
        cache,
        || Sink,
    )
}

#[test]
fn wireless_bluetooth_factory_propagates_file_policy_to_actual_iap2_client() {
    let mac = MacAddr6::new(1, 2, 3, 4, 5, 6);
    let peer = MacAddr6::new(6, 5, 4, 3, 2, 1);
    let mut gadget = gadget(None);
    gadget.child_mut().set_bluetooth_file_transfer(false);
    // This is the factory passed to BluetoothManager in StartingBluetooth.
    let factory = gadget.child().bluetooth_session_factory(mac);
    for _ in 0..2 {
        let session = factory();
        assert!(!session.supports_file_transfer());
        let (client, _drain) = AsyncClient::new(false, CsmRemote::bluetooth(peer, mac), Box::new(session));
        assert_eq!(client.handle().send_file_reserve(), None);
    }
}

#[test]
fn ordinary_wireless_bluetooth_factory_preserves_carplay_file_support() {
    let mac = MacAddr6::new(1, 2, 3, 4, 5, 6);
    let gadget = gadget(None);
    let session = gadget.child().bluetooth_session_factory(mac)();
    assert!(session.supports_file_transfer());
    let (client, _drain) = AsyncClient::new(false, CsmRemote::bluetooth(mac, mac), Box::new(session));
    assert!(client.handle().send_file_reserve().is_some());
    assert!(
        CarPlayServerSession::new(None, CarPlaySessionIdentity::default())
            .0
            .supports_file_transfer()
    );
}

#[tokio::test]
async fn pairing_reset_stops_cached_reconnect_owner_even_when_reconciled_without_restart() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let file = std::env::temp_dir().join(format!(
        "p2l-wireless-reset-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&file, "01:02:03:04:05:06\n").unwrap();
    let mut gadget = gadget(Some(file.to_str().unwrap()));
    gadget.child_mut().load_bt_last_connect();
    assert!(gadget.child().last_bt_peer.is_some());
    gadget.child_mut().stop_for_pairing_reset().await;
    fs::remove_file(&file).unwrap();
    for _ in 0..4 {
        gadget.reconcile().await.unwrap();
        assert_eq!(gadget.state(), &Ok(LocalState::Passive));
        assert!(gadget.child().last_bt_peer.is_none());
        assert!(gadget.child().last_bt_peer_task.is_none());
        assert!(gadget.child().bluetooth.is_none());
        assert!(gadget.child().server.is_none());
        assert!(!file.exists());
    }
}
