use openlife_md::{Message, frame};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    time::{sleep, timeout},
};

use std::{
    sync::Arc,
    time::{Duration, Instant},
};
pub(crate) static TCP_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub(crate) fn renderer() -> crate::connection_ui::RenderFrame {
    use catplay_carplay::video::{AvccConfig, AvccConfigExtended, EncodedVideoFrame, Pts};
    Arc::new(|_, _, _| {
        Ok(EncodedVideoFrame {
            pts: Pts(Instant::now()),
            width: 1280,
            height: 720,
            data: bytes::BytesMut::from(&[0, 0, 0, 1, 0x65, 1][..]),
            config: Some(AvccConfigExtended {
                hevc: false,
                avcc: AvccConfig {
                    nal_size_len: 4,
                    sps_pps: vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 1],
                },
                video_latency: Duration::ZERO,
                width: 1280,
                height: 720,
                respect_timestamps: false,
                view_area: [[0; 8]; 2],
            }),
            nal_offsets: None,
            is_keyframe: Some(true),
            header_buf: Default::default(),
            chacha_tag_buf: Default::default(),
        })
    })
}

pub(crate) async fn channels() -> Vec<TcpStream> {
    let mut sockets = Vec::new();
    for addr in openlife_tcp::default_addresses("127.0.0.1".parse().unwrap()) {
        let socket = timeout(Duration::from_secs(3), async {
            loop {
                match TcpStream::connect(addr).await {
                    Ok(socket) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                        eprintln!("waiting for test HU listener on {addr}: {e}");
                        sleep(Duration::from_millis(50)).await;
                    }
                    Err(e) => panic!("connect to {addr}: {e}"),
                }
            }
        })
        .await
        .expect("all seven listeners rebound");
        sockets.push(socket);
    }
    sockets
}

// Read the requested channel directly. EOF on another socket must not
// overtake the final control messages buffered by TCP during shutdown.
pub(crate) struct TestHu(Vec<TcpStream>);
impl TestHu {
    pub(crate) async fn connect() -> Self {
        Self(channels().await)
    }
    pub(crate) async fn send(&mut self, service: u32, body: &[u8]) {
        let channel = service >> 16;
        self.0[channel as usize - 1]
            .write_all(&frame::encode(channel, service, 0, body))
            .await
            .unwrap();
    }
    pub(crate) async fn expect(&mut self, service: u32) -> Message {
        let channel = service >> 16;
        timeout(Duration::from_secs(3), async {
            loop {
                let frame = frame::read_inner(&mut self.0[channel as usize - 1], channel)
                    .await
                    .unwrap()
                    .expect("channel closed before expected frame");
                let message = frame::decode(channel, &frame.body).unwrap();
                if message.service_type == service {
                    return message;
                }
            }
        })
        .await
        .unwrap_or_else(|e| panic!("HU waiting for {service:#x}: {e}"))
    }
}

use crate::{
    monitor::Monitor,
    proxy_rpc::{car_manager::CarManager, rx_bridge::Receiver},
};
use catplay_carplay::{
    carplay_rx::{AirPlayReceiverHandleRef, AirPlayReceiverSink, sink::AirPlayReceiverHandleImpl},
    clock::TimingClient,
    rtsp_frame::RtspError,
};
use catplay_mfi::{MfiDevice, MfiResult};
use catplay_util::mpsc as q;

pub(crate) struct UnusedMfi;
impl MfiDevice for UnusedMfi {
    fn protocol_major(&self) -> MfiResult<u8> {
        unreachable!()
    }
    fn read_certificate(&self) -> MfiResult<Vec<u8>> {
        unreachable!()
    }
    fn generate_challenge_response(&self, _: &[u8]) -> MfiResult<Vec<u8>> {
        unreachable!()
    }
}

pub(crate) fn rtsp() -> (AirPlayReceiverHandleRef, q::Receiver<RtspError>) {
    let (close, closed) = q::channel(1);
    let handle = AirPlayReceiverHandleImpl::new(None, TimingClient::new().1, q::unbounded().0, "wlan0", true, close);
    (Arc::new(handle), closed)
}

pub(crate) fn incoming(link: &CarManager, monitor: &Monitor) -> Receiver {
    Receiver::new(
        monitor.clone(),
        Arc::new(UnusedMfi),
        Arc::new(link.config().clone()),
        link.control(),
    )
}

pub(crate) fn phone(link: &CarManager, monitor: &Monitor) -> Receiver {
    let mut receiver = incoming(link, monitor);
    receiver.init(rtsp().0).unwrap();
    receiver
}
