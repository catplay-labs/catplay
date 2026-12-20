use super::*;
use catplay_carplay::rtsp_frame::RtspError;
use catplay_hap::HomekitStorageFile;
use catplay_iap2_client::{CsmClient, CsmRemote, CsmSession, tokio::AsyncClient};
use catplay_util::{EventReconciler, EventSleeper};

struct Sink;
impl AsyncShutdown for Sink {}
impl EventSleeper for Sink {}
impl EventReconciler for Sink {
    type Error = RtspError;
}
#[async_trait::async_trait]
impl AirPlayReceiverSink for Sink {}

fn gadget() -> Reconciler<CarPlayWirelessGadget<Sink>> {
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
        None,
        || Sink,
    )
}

#[test]
fn wireless_bluetooth_factory_propagates_file_policy_to_actual_iap2_client() {
    let mac = MacAddr6::new(1, 2, 3, 4, 5, 6);
    let peer = MacAddr6::new(6, 5, 4, 3, 2, 1);
    let mut gadget = gadget();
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
    let gadget = gadget();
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
