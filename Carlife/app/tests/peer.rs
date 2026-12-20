//! In-memory peer using the production OpenLife ports and transport observer.
use super::*;
use openlife_md::{
    frame,
    transport::{Multiplexed, Receiver, Sender, Transport},
};
use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
pub(crate) struct Peer {
    pub monitor: Monitor,
    rx: Multiplexed<ReadHalf<DuplexStream>>,
    tx: Multiplexed<WriteHalf<DuplexStream>>,
    task: tokio::task::JoinHandle<AppResult<()>>,
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Peer {
    pub async fn new(link: &CarManager) -> Self {
        Self::with_phone(link, AirPlayServerShared::new()).await
    }
    pub async fn with_phone(link: &CarManager, shared: AirPlayServerShared) -> Self {
        let host = Host {
            link: link.clone(),
            monitor: Monitor::new(crate::diagnostics::Diagnostics::new()),
            shared,
        };
        let (md, hu) = tokio::io::duplex(1024 * 1024);
        let (rx, tx) = Multiplexed(hu).split();
        let monitor = host.monitor.clone();
        let task = tokio::spawn(async move { host.run_transport(Multiplexed(md)).await });
        Self { rx, tx, task, monitor }
    }
    pub async fn connect(link: &CarManager) -> Self {
        Self::connect_phone(link, AirPlayServerShared::new()).await
    }
    pub async fn connect_phone(link: &CarManager, shared: AirPlayServerShared) -> Self {
        let mut peer = Self::with_phone(link, shared).await;
        peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
        peer.expect(id::MD_INFO).await;
        peer.send(id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
        peer.expect(id::MODULE_STATUS).await;
        peer.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
            .await;
        peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
        peer.send(id::HU_VIDEO_ENCODER_START, &[]).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while !link.0.video_enabled.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        peer
    }
    pub async fn send(&mut self, service: u32, body: &[u8]) {
        let channel = service >> 16;
        self.tx
            .send(openlife_md::Chunk {
                channel,
                body: frame::encode(channel, service, 0, body),
            })
            .await
            .unwrap();
    }
    pub async fn next(&mut self) -> Message {
        let c = self.rx.recv().await.unwrap().expect("MD connection");
        frame::decode(c.channel, &c.body).unwrap()
    }
    pub async fn expect(&mut self, service: u32) -> Message {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let m = self.next().await;
                if m.service_type == service {
                    return m;
                }
            }
        })
        .await
        .unwrap_or_else(|e| panic!("expected {service:#x}: {e}"))
    }
}

#[tokio::test]
async fn carplay_requires_display_negotiation_but_not_video_start() {
    let link = CarManager::new(Config::default());
    let mut peer = Peer::new(&link).await;
    assert!(!link.carplay_ready());
    peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    peer.expect(id::MODULE_STATUS).await;
    assert!(link.ready());
    assert!(!link.carplay_ready());

    peer.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while !link.carplay_ready() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!link.0.video_enabled.load(Ordering::Acquire));

    let session = link.session().unwrap();
    drop(peer);
    session.closed().await;
    assert!(!link.carplay_ready());
}
