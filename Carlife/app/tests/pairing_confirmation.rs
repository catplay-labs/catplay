use super::*;
fn request(pin: u32) -> (PairingRequest, tokio::sync::oneshot::Receiver<bool>) {
    PairingRequest::new("hci0".into(), "AA:BB:CC:DD:EE:FF".into(), None, pin)
}
#[test]
fn accepts_without_frame_or_physical_input_and_keeps_real_pin_until_finished() {
    let pairing = Pairing::default();
    let (request, mut reply) = request(42);
    pairing.sync(Some(request.clone()));
    assert!(reply.try_recv().unwrap());
    assert!(request.is_resolved());
    assert!(!request.is_finished());
    assert_eq!(pairing.prompt().unwrap().pin, "000042");
    pairing.sync(Some(request.clone()));
    assert_eq!(pairing.prompt().unwrap().pin, "000042");
    request.finish();
    pairing.sync(Some(request));
    assert!(pairing.prompt().is_none());
}
#[test]
fn replacement_same_peer_and_pin_has_new_identity_and_cancel_clears_prompt() {
    let pairing = Pairing::default();
    let (first, mut first_reply) = request(123456);
    pairing.sync(Some(first.clone()));
    assert!(first_reply.try_recv().unwrap());
    let id = pairing.prompt().unwrap().id;
    let (next, mut next_reply) = request(123456);
    first.clone().reject(); // The BlueZ agent retires the replaced request.
    pairing.sync(Some(next.clone()));
    assert!(first.is_finished());
    assert!(next_reply.try_recv().unwrap());
    assert_ne!(id, pairing.prompt().unwrap().id);
    next.clone().reject(); // BlueZ Cancel/failed pairing, after acceptance.
    pairing.sync(Some(next));
    assert!(pairing.prompt().is_none());
}
#[test]
fn timeout_and_clearing_the_prompt_leave_trust_to_bluez() {
    let pairing = Pairing::default();
    let (first, _reply) = request(123456);
    pairing.sync(Some(first.clone()));
    pairing.0.pending.lock().unwrap().as_mut().unwrap().deadline = Instant::now();
    pairing.sync(Some(first.clone()));
    assert!(!first.is_finished());
    pairing.sync(Some(first.clone()));
    assert!(pairing.prompt().is_none());
    let (next, mut reply) = request(654321);
    pairing.sync(Some(next.clone()));
    assert!(reply.try_recv().unwrap());
    pairing.sync(None);
    assert!(!next.is_finished());
    assert!(pairing.prompt().is_none());
    pairing.sync(Some(next));
    assert!(pairing.prompt().is_none());
}

use catplay_bt::MgmtEv;
use std::os::unix::net::UnixDatagram;

fn observe(pairing: &Pairing, request: &PairingRequest) -> UnixDatagram {
    let (rx, tx) = UnixDatagram::pair().unwrap();
    pairing.sync_with(Some(request.clone()), |req| Events::new(req, rx.into()));
    tx
}

fn emit(tx: &UnixDatagram, opcode: u16, index: u16, peer: [u8; 6]) {
    let event = MgmtEv::from(opcode);
    let mut data = Vec::new();
    if event != MgmtEv::IndexRemoved {
        if matches!(event, MgmtEv::NewLinkKey | MgmtEv::NewLongTermKey) {
            data.push(1);
        }
        data.extend(peer);
        data.push(0);
        data.resize(
            match event {
                MgmtEv::NewLinkKey => 26,
                MgmtEv::NewLongTermKey => 37,
                _ => 8,
            },
            0,
        );
    }
    let mut packet = opcode.to_le_bytes().to_vec();
    packet.extend(index.to_le_bytes());
    packet.extend((data.len() as u16).to_le_bytes());
    packet.extend(data);
    tx.send(&packet).unwrap();
}

const PEER: [u8; 6] = [0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa];

#[test]
fn only_current_controller_and_peer_can_complete_the_confirmation() {
    for op in [0x09, 0x0a, 0x0c, 0x0d, 0x11, 0x16, 0x05] {
        let pairing = Pairing::default();
        let (req, mut reply) = request(42);
        let tx = observe(&pairing, &req);
        assert!(reply.try_recv().unwrap());
        emit(&tx, op, 1, PEER);
        emit(&tx, 0x09, 0, [0; 6]);
        emit(&tx, 0x0c, 0, [0; 6]);
        emit(&tx, 0x0b, 0, PEER);
        pairing.sync(Some(req.clone()));
        assert_eq!(pairing.prompt().unwrap().pin, "000042");
        emit(&tx, op, 0, PEER);
        pairing.sync(Some(req.clone()));
        assert!(pairing.prompt().is_none());
        assert!(!req.is_finished(), "prompt completion must leave trust polling active");
        pairing.sync(Some(req));
        assert!(pairing.prompt().is_none());
    }
}

#[test]
fn old_socket_events_cannot_dismiss_an_identical_replacement_prompt() {
    let pairing = Pairing::default();
    let (first, _r1) = request(42);
    let old = observe(&pairing, &first);
    emit(&old, 0x09, 0, PEER);
    first.reject();
    let (next, _r2) = request(42);
    let _new = observe(&pairing, &next);
    pairing.sync(Some(next.clone()));
    assert_eq!(pairing.prompt().unwrap().pin, "000042");
    next.reject();
    assert!(pairing.prompt().is_none());
    pairing.sync(None);
}

#[test]
fn observer_open_failure_does_not_block_confirmation() {
    let pairing = Pairing::default();
    let (req, mut reply) = request(42);
    pairing.sync_with(Some(req.clone()), |_| Err(std::io::ErrorKind::PermissionDenied.into()));
    assert!(reply.try_recv().unwrap());
    assert!(pairing.prompt().is_some());
    req.finish();
    assert!(pairing.prompt().is_none());
}
