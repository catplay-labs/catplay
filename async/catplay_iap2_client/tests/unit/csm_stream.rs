use std::sync::{Arc, Mutex};
use super::*;
use catplay_csm::decoder::{CsmPacketRegistry,CsmUnknownPacket};
fn csm(id: u16, payload: &[u8]) -> Vec<u8> {
    let packet: catplay_csm::decoder::CsmPacketBox = CsmUnknownPacket(id, payload.to_vec()).into();
    CsmPacketRegistry::static_registry().encode(&packet).unwrap()
}

fn decode_unknown(packet: catplay_csm::decoder::CsmPacketBox) -> (u16, Vec<u8>) {
    let packet = packet.cast::<CsmUnknownPacket>().unwrap();
    (packet.id(), packet.payload().clone())
}

#[test]
fn csm_header_and_body_split_at_every_byte_are_reassembled() {
    let encoded = csm(0xfed0, b"route guidance");
    for split in 1..encoded.len() {
        let mut decoder = CsmStream::default();
        decoder.push(&encoded[..split]).unwrap();
        assert!(decoder.next().unwrap().is_none());
        decoder.push(&encoded[split..]).unwrap();
        assert_eq!(decode_unknown(decoder.next().unwrap().unwrap()), (0xfed0, b"route guidance".to_vec()));
        assert!(decoder.next().unwrap().is_none());
    }
}

#[test]
fn concatenated_csm_messages_preserve_every_message_and_partial_tail() {
    let first = csm(0xfed0, b"first");
    let second = csm(0xfed1, b"second");
    let third = csm(0xfed2, b"third");
    let input = [first.as_slice(), second.as_slice(), &third[..4]].concat();
    let mut decoder = CsmStream::default();
    decoder.push(&input).unwrap();
    assert_eq!(decode_unknown(decoder.next().unwrap().unwrap()), (0xfed0, b"first".to_vec()));
    assert_eq!(decode_unknown(decoder.next().unwrap().unwrap()), (0xfed1, b"second".to_vec()));
    assert!(decoder.next().unwrap().is_none());
    decoder.push(&third[4..]).unwrap();
    assert_eq!(decode_unknown(decoder.next().unwrap().unwrap()), (0xfed2, b"third".to_vec()));
}

#[test]
fn csm_malformed_magic_and_short_declared_length_are_errors() {
    for bytes in [[0, 0, 0, 6, 0xfe, 0xd0], [0x40, 0x40, 0, 5, 0xfe, 0xd0]] {
        let mut decoder = CsmStream::default();
        decoder.push(&bytes).unwrap();
        assert!(matches!(decoder.next(), Err(crate::CsmSessionError::ReceivedCorruptedCsmPayload)));
    }
}

#[test]
fn maximum_csm_frame_fits_and_total_budget_is_enforced_before_append() {
    let payload = vec![7; usize::from(u16::MAX) - 6];
    let encoded = csm(0xfed0, &payload);
    assert_eq!(encoded.len(), usize::from(u16::MAX));
    let mut decoder = CsmStream::default();
    for chunk in encoded.chunks(1000) {
        decoder.push(chunk).unwrap();
    }
    assert_eq!(decode_unknown(decoder.next().unwrap().unwrap()), (0xfed0, payload));

    // One incomplete CSM plus the new link payload share the same total budget.
    let mut decoder = CsmStream::default();
    decoder.push(&encoded[..encoded.len() - 1]).unwrap();
    let error = decoder.push(&[7, 0x40, 0x40]).unwrap_err();
    assert!(error.to_string().contains("64 KiB total"));
    // Failed append preserves the previous partial frame.
    decoder.push(&[7]).unwrap();
    assert!(decoder.next().unwrap().is_some());
    let mut decoder = CsmStream::default();
    assert!(decoder.push(&vec![0; MAX_CSM_BUFFER + 1]).is_err());
}

type Received = Arc<Mutex<Vec<(u16, Vec<u8>)>>>;

// The derived reconciler handles one pending link event per tick. The real owner
// repeatedly wakes on its event queue; drive a bounded number of those ticks.
