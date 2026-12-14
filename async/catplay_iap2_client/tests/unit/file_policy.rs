use super::ControlOnlyLspNegotiator as TextOnlyLspNegotiator;
use crate::{CsmClientHandleRef, CsmSession, CsmSessionResult};
use async_trait::async_trait;
use bytes::BytesMut;
use catplay_csm::decoder::{CsmPacketRegistry, CsmUnknownPacket};
use crate::{CsmRemote, CsmSessionCallbacks, tokio::AsyncClient};
use catplay_iap2_link::{
    FileTransferOp, FileTransferPayload, LSPNegotiator, LSPPayload, Packet, PacketCoder, PacketOrDetect, PayloadDecodable, SessionType,
};
use catplay_util::{AsyncShutdown, EventReconciler, EventSleeper, ModSeq};
use futures::FutureExt;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpStream;
struct ControlOnly(CsmSessionCallbacks);
#[async_trait]
impl CsmSession for ControlOnly {
    fn supports_file_transfer(&self) -> bool {
        false
    }
    async fn start(&mut self, handle: CsmClientHandleRef) -> CsmSessionResult<()> {
        self.0.start(handle).await
    }
    async fn respond(&mut self, packet: catplay_csm::decoder::CsmPacketBox, handle: CsmClientHandleRef) -> CsmSessionResult<()> {
        self.0.respond(packet, handle).await
    }
}
fn csm(id: u16, payload: &[u8]) -> Vec<u8> {
    let packet: catplay_csm::decoder::CsmPacketBox = CsmUnknownPacket(id, payload.to_vec()).into();
    CsmPacketRegistry::static_registry()
        .encode(&packet)
        .unwrap()
}

fn decode_unknown(packet: catplay_csm::decoder::CsmPacketBox) -> (u16, Vec<u8>) {
    let packet = packet.cast::<CsmUnknownPacket>().unwrap();
    (packet.id(), packet.payload().clone())
}

type Received = Arc<Mutex<Vec<(u16, Vec<u8>)>>>;

// The derived reconciler handles one pending link event per tick. The real owner
// repeatedly wakes on its event queue; drive a bounded number of those ticks.
async fn drive(client: &mut AsyncClient) -> crate::CsmSessionResult<()> {
    for _ in 0..16 {
        EventReconciler::reconcile(client).await?;
        if !matches!(client.sleep().now_or_never(), Some(Some(_))) {
            break;
        }
    }
    Ok(())
}

async fn next_frame(drain: &mut crate::tokio::AsyncClientDrain) -> catplay_iap2_link::PacketFrame<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(1), drain.sleep())
        .await
        .expect("client output must become ready");
    drain.take().expect("ready drain has a cached frame")
}

fn client_fixture() -> (AsyncClient, crate::tokio::AsyncClientDrain, Received) {
    let received: Received = Default::default();
    let capture = received.clone();
    let session = CsmSessionCallbacks::new(
        async |_| Ok(()),
        move |packet, _| {
            let capture = capture.clone();
            async move {
                capture.lock().unwrap().push(decode_unknown(packet));
                Ok(())
            }
        },
    );
    let (client, drain) = AsyncClient::new(false, CsmRemote::airplay(), Box::new(ControlOnly(session)));
    (client, drain, received)
}

fn encode_link(packet: PacketOrDetect) -> Vec<u8> {
    let mut bytes = BytesMut::new();
    PacketCoder::new(false).encode(packet, &mut bytes).unwrap();
    bytes.to_vec()
}

fn decode_link(bytes: &[u8]) -> PacketOrDetect {
    PacketCoder::new(false)
        .decode(&mut BytesMut::from(bytes))
        .unwrap()
        .unwrap()
}

async fn start_accessory() -> (AsyncClient, crate::tokio::AsyncClientDrain, Received, u8) {
    let (mut client, mut drain, received) = client_fixture();
    drive(&mut client).await.unwrap();
    assert!(matches!(decode_link(next_frame(&mut drain).await.as_ref()), PacketOrDetect::Detect));
    assert!(
        client
            .read_frame_buf_checked(&encode_link(PacketOrDetect::Detect))
            .unwrap()
    );
    drive(&mut client).await.unwrap();
    let PacketOrDetect::Packet(syn) = decode_link(next_frame(&mut drain).await.as_ref()) else {
        panic!("expected SYN")
    };
    let lsp = LSPPayload::from_packet(&syn).unwrap();
    assert!(
        !lsp.sessions
            .iter()
            .any(|session| session.session_type == SessionType::FileTransfer)
    );
    client
        .read_frame_buf_checked(&encode_link(Packet::new_syn_ack(ModSeq(0x10), syn.header.seq, &lsp).into()))
        .unwrap();
    drive(&mut client).await.unwrap();
    let PacketOrDetect::Packet(ack) = decode_link(next_frame(&mut drain).await.as_ref()) else {
        panic!("expected ACK")
    };
    assert!(ack.header.control.is_ack());
    drive(&mut client).await.unwrap();
    (client, drain, received, ack.header.seq.0)
}

#[tokio::test]
async fn actual_client_dispatches_csm_split_across_link_packets_and_multiple_per_packet() {
    let (mut client, _drain, received, ack) = start_accessory().await;
    let first = csm(0xfed0, b"turn right");
    let second = csm(0xfed1, b"street name");
    let chunks = [&first[..3], &first[3..8], &first[8..], second.as_slice()];
    for (index, chunk) in chunks.iter().enumerate() {
        let packet = Packet::new_ack(ModSeq(0x11 + index as u8), ModSeq(ack), 1, Some(chunk.to_vec()));
        client
            .read_frame_buf_checked(&encode_link(packet.into()))
            .unwrap();
        drive(&mut client).await.unwrap();
        if index < 2 {
            assert!(received.lock().unwrap().is_empty());
        }
    }
    assert_eq!(
        *received.lock().unwrap(),
        [(0xfed0, b"turn right".to_vec()), (0xfed1, b"street name".to_vec())]
    );
    let both = [csm(0xfed2, b"one"), csm(0xfed3, b"two")].concat();
    client
        .read_frame_buf_checked(&encode_link(Packet::new_ack(ModSeq(0x15), ModSeq(ack), 1, Some(both)).into()))
        .unwrap();
    drive(&mut client).await.unwrap();
    assert_eq!(
        &received.lock().unwrap()[2..],
        [(0xfed2, b"one".to_vec()), (0xfed3, b"two".to_vec())]
    );
}

#[tokio::test]
async fn actual_client_propagates_malformed_csm_and_link_checksum_errors() {
    let (mut client, _drain, _received, ack) = start_accessory().await;
    let packet = Packet::new_ack(ModSeq(0x11), ModSeq(ack), 1, Some(vec![0, 0, 0, 6, 0xfe, 0xd0]));
    client
        .read_frame_buf_checked(&encode_link(packet.into()))
        .unwrap();
    assert!(matches!(
        drive(&mut client).await,
        Err(crate::CsmSessionError::ReceivedCorruptedCsmPayload)
    ));

    let (mut client, _drain, _received, ack) = start_accessory().await;
    let mut bad = encode_link(Packet::new_ack(ModSeq(0x11), ModSeq(ack), 1, Some(csm(0xfed0, b"bad"))).into());
    *bad.last_mut().unwrap() ^= 1;
    client.read_frame_buf(&bad);
    assert!(matches!(drive(&mut client).await, Err(crate::CsmSessionError::PacketCoder(_))));
}

#[tokio::test]
async fn actual_client_propagates_total_csm_budget_overflow() {
    let (mut client, _drain, received, ack) = start_accessory().await;
    let encoded = csm(0xfed0, &vec![7; usize::from(u16::MAX) - 6]);
    let mut seq = 0x11;
    for chunk in encoded[..encoded.len() - 1].chunks(1000) {
        client
            .read_frame_buf_checked(&encode_link(
                Packet::new_ack(ModSeq(seq), ModSeq(ack), 1, Some(chunk.to_vec())).into(),
            ))
            .unwrap();
        drive(&mut client).await.unwrap();
        seq += 1;
    }
    assert!(received.lock().unwrap().is_empty());
    client
        .read_frame_buf_checked(&encode_link(
            Packet::new_ack(ModSeq(seq), ModSeq(ack), 1, Some(vec![7, 0x40, 0x40])).into(),
        ))
        .unwrap();
    assert!(
        drive(&mut client)
            .await
            .unwrap_err()
            .to_string()
            .contains("64 KiB total")
    );
}

#[test]
fn file_sessions_are_absent_from_initial_offer_and_countered_out_of_peer_offer() {
    let negotiator = TextOnlyLspNegotiator;
    assert!(
        negotiator
            .start()
            .sessions
            .iter()
            .all(|session| session.session_type != SessionType::FileTransfer)
    );
    let peer = LSPPayload::bluetooth();
    let counter = negotiator.counter(&peer, 0).unwrap();
    assert!(
        counter
            .sessions
            .iter()
            .all(|session| session.session_type != SessionType::FileTransfer)
    );
    assert_eq!(counter.max_len, peer.max_len);
    assert_eq!(counter.sessions[0], peer.sessions[0]);
    assert!(negotiator.counter(&counter, 1).is_none());
}

#[tokio::test]
async fn actual_client_counters_file_negotiation_before_any_file_allocation() {
    let (mut client, mut drain, _received) = client_fixture();
    drive(&mut client).await.unwrap();
    next_frame(&mut drain).await;
    client
        .read_frame_buf_checked(&encode_link(PacketOrDetect::Detect))
        .unwrap();
    drive(&mut client).await.unwrap();
    let PacketOrDetect::Packet(syn) = decode_link(next_frame(&mut drain).await.as_ref()) else {
        panic!("expected SYN")
    };
    client
        .read_frame_buf_checked(&encode_link(
            Packet::new_syn_ack(ModSeq(0x10), syn.header.seq, &LSPPayload::bluetooth()).into(),
        ))
        .unwrap();
    drive(&mut client).await.unwrap();
    let PacketOrDetect::Packet(counter) = decode_link(next_frame(&mut drain).await.as_ref()) else {
        panic!("expected counter SYN+ACK")
    };
    assert!(counter.header.control.is_syn_ack());
    assert!(
        LSPPayload::from_packet(&counter)
            .unwrap()
            .sessions
            .iter()
            .all(|session| session.session_type != SessionType::FileTransfer)
    );

    use crate::CsmClient;
    assert_eq!(client.handle().send_file_reserve(), None);
}

#[tokio::test]
async fn unsolicited_huge_file_setup_cannot_preallocate_and_csm_still_works() {
    let (mut client, _drain, received, ack) = start_accessory().await;
    let mut offer = Vec::new();
    FileTransferPayload {
        file_id: 128,
        op: FileTransferOp::Setup,
        payload: [(1024_u64 * 1024 * 1024).to_be_bytes().as_slice(), &[0, 1]].concat(),
    }
    .to_bytes(&mut offer);
    client
        .read_frame_buf_checked(&encode_link(Packet::new_ack(ModSeq(0x11), ModSeq(ack), 2, Some(offer)).into()))
        .unwrap();
    drive(&mut client).await.unwrap();
    assert!(received.lock().unwrap().is_empty());
    client
        .read_frame_buf_checked(&encode_link(
            Packet::new_ack(ModSeq(0x12), ModSeq(ack), 1, Some(csm(0xfed0, b"still alive"))).into(),
        ))
        .unwrap();
    drive(&mut client).await.unwrap();
    assert_eq!(*received.lock().unwrap(), [(0xfed0, b"still alive".to_vec())]);
}

#[test]
fn ordinary_sessions_keep_file_support_by_default() {
    assert!(CsmSessionCallbacks::noop().supports_file_transfer());
}
