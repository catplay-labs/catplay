mod common;
use common::*;
use catplay_rcs::{protocol::*, transport::*};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Duration, timeout},
};

async fn bound_v4() -> (RcsTransport, u16) {
    RcsTransport::bind("127.0.0.1:0".parse().unwrap(), "127.0.0.1".parse().unwrap(), KEY)
        .await
        .unwrap()
}

#[tokio::test]
async fn loopback_delivers_comm_bytes_in_order_before_terminal_eof() {
    let (mut tunnel, port) = bound_v4().await;
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    let plain = [
        package(0x7069_6e67, b"other type"),
        package(MSG_TYPE_COMM, b"one"),
        package(MSG_TYPE_COMM, b"two"),
    ]
    .concat();
    for (counter, fragment) in plain.chunks(11).enumerate() {
        let wire = record(fragment, counter as u64);
        for piece in wire.chunks(3) {
            peer.write_all(piece).await.unwrap();
        }
    }
    peer.shutdown().await.unwrap();
    for expected in [b"one", b"two"] {
        let RcsEvent::Iap(bytes) = tunnel.recv().await.unwrap() else {
            panic!("expected iAP body")
        };
        assert_eq!(bytes, expected);
    }
    assert!(matches!(tunnel.recv().await, Err(RcsError::PeerEof)));
}

#[tokio::test]
async fn bad_authentication_reaches_session_owner() {
    let (mut tunnel, port) = bound_v4().await;
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    let mut wire = record(&package(MSG_TYPE_COMM, b"untrusted"), 0);
    *wire.last_mut().unwrap() ^= 1;
    peer.write_all(&wire).await.unwrap();
    assert!(matches!(tunnel.recv().await, Err(RcsError::Authentication { counter: 0 })));
}

#[tokio::test]
async fn invalid_package_size_reaches_session_owner() {
    let (mut tunnel, port) = bound_v4().await;
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    let mut header = [0; 32];
    header[..4].copy_from_slice(&1_048_576_u32.to_be_bytes());
    peer.write_all(&record(&header, 0)).await.unwrap();
    assert!(matches!(tunnel.recv().await, Err(RcsError::PackageLength { size: 1_048_576 })));
}

#[tokio::test]
async fn rejects_peer_outside_control_session_without_delivering_connected() {
    let (mut tunnel, port) = RcsTransport::bind("127.0.0.1:0".parse().unwrap(), "127.0.0.2".parse().unwrap(), KEY)
        .await
        .unwrap();
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let mut byte = [0];
    assert_eq!(
        timeout(Duration::from_secs(1), peer.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert!(
        timeout(Duration::from_millis(20), tunnel.recv())
            .await
            .is_err()
    );
    tunnel.shutdown().await;
}

#[tokio::test]
async fn shutdown_cancels_reader_and_backpressured_sender() {
    let (mut tunnel, port) = bound_v4().await;
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    let plain: Vec<_> = (0..100)
        .flat_map(|_| package(MSG_TYPE_COMM, &[0x55; 256]))
        .collect();
    peer.write_all(&record(&plain, 0)).await.unwrap();
    tokio::task::yield_now().await;
    timeout(Duration::from_secs(1), tunnel.shutdown())
        .await
        .unwrap();
    let mut byte = [0];
    let closed = timeout(Duration::from_secs(1), peer.read(&mut byte))
        .await
        .unwrap()
        .map_err(|error| error.kind());
    assert!(
        matches!(closed, Ok(0) | Err(std::io::ErrorKind::ConnectionReset)),
        "shutdown left data socket open: {closed:?}"
    );
}

#[tokio::test]
async fn ipv6_loopback_uses_the_control_sessions_address_family() {
    let (mut tunnel, port) = RcsTransport::bind("[::1]:0".parse().unwrap(), "::1".parse().unwrap(), KEY)
        .await
        .unwrap();
    let mut peer = TcpStream::connect(("::1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    peer.write_all(&record(&package(MSG_TYPE_COMM, b"v6"), 0))
        .await
        .unwrap();
    let RcsEvent::Iap(bytes) = tunnel.recv().await.unwrap() else {
        panic!("expected iAP body")
    };
    assert_eq!(bytes, b"v6");
    tunnel.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn absent_data_peer_times_out_and_surfaces_to_owner() {
    let (mut tunnel, _) = bound_v4().await;
    assert!(matches!(tunnel.recv().await, Err(RcsError::ConnectTimeout)));
}

#[tokio::test]
async fn truncated_package_at_eof_surfaces_to_owner() {
    let (mut tunnel, port) = bound_v4().await;
    let mut peer = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    assert!(matches!(tunnel.recv().await.unwrap(), RcsEvent::Connected));
    let plain = package(MSG_TYPE_COMM, b"partial body");
    peer.write_all(&record(&plain[..33], 0)).await.unwrap();
    peer.shutdown().await.unwrap();
    assert!(matches!(tunnel.recv().await, Err(RcsError::TruncatedPackage { buffered: 33 })));
}
