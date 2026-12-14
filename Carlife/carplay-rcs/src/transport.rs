use log::{debug, error, info, warn};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle, time::timeout};

use super::protocol::{MSG_TYPE_COMM, PackageDecoder, RcsError, RecordReader, io_error};

#[derive(Debug)]
pub enum RcsEvent {
    Connected,
    Iap(Vec<u8>),
}

pub struct RcsTransport {
    receiver: mpsc::Receiver<RcsEvent>,
    task: Option<JoinHandle<Result<(), RcsError>>>,
}

impl RcsTransport {
    pub async fn bind(bind: SocketAddr, peer: IpAddr, key: [u8; 32]) -> Result<(Self, u16), RcsError> {
        let listener = TcpListener::bind(bind)
            .await
            .map_err(|e| io_error("bind listener", e))?;
        let local = listener
            .local_addr()
            .map_err(|e| io_error("query listener address", e))?;
        let (sender, receiver) = mpsc::channel(1);
        let task = tokio::spawn(run(listener, peer, key, sender));
        info!("RCS iAP2 listener bound={local} expected_peer={peer}");
        Ok((
            Self {
                receiver,
                task: Some(task),
            },
            local.port(),
        ))
    }

    pub async fn recv(&mut self) -> Result<RcsEvent, RcsError> {
        if let Some(event) = self.receiver.recv().await {
            return Ok(event);
        }
        // Draining the bounded inbox before joining preserves the last authenticated body.
        let result = self
            .task
            .as_mut()
            .expect("RCS worker result consumed only once")
            .await;
        self.task = None;
        result.map_err(RcsError::Worker)??;
        Err(RcsError::PeerEof)
    }

    pub async fn shutdown(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            match task.await {
                Ok(Ok(())) => debug!("RCS worker shut down"),
                Ok(Err(error)) => warn!("RCS worker ended during shutdown: {error:?}"),
                Err(error) if error.is_cancelled() => {
                    debug!("RCS worker cancelled during shutdown: {error}")
                }
                Err(error) => error!("RCS worker failed during shutdown: {error:?}"),
            }
        }
    }
}

impl Drop for RcsTransport {
    fn drop(&mut self) {
        if let Some(task) = self.task.as_ref() {
            debug!("Cancelling RCS worker as its session owner was dropped");
            task.abort();
        }
    }
}

async fn run(listener: TcpListener, expected_peer: IpAddr, key: [u8; 32], sender: mpsc::Sender<RcsEvent>) -> Result<(), RcsError> {
    let mut socket = timeout(Duration::from_secs(15), async {
        loop {
            let (socket, peer) = listener
                .accept()
                .await
                .map_err(|e| io_error("accept data peer", e))?;
            if peer.ip() != expected_peer {
                warn!("Rejected RCS data peer {peer}, expected control-session IP {expected_peer}");
                drop(socket);
                continue;
            }
            info!("RCS iAP2 data peer connected={peer}");
            return Ok::<_, RcsError>(socket);
        }
    })
    .await
    .map_err(|_| RcsError::ConnectTimeout)??;
    // A stream has exactly one peer and one counter sequence. A later SETUP owns a new listener/key.
    drop(listener);
    sender
        .send(RcsEvent::Connected)
        .await
        .map_err(|_| RcsError::ReceiverClosed {
            operation: "connection event",
        })?;
    let mut records = RecordReader::new(key);
    let mut packages = PackageDecoder::default();
    let mut had_comm = false;
    while let Some(mut plaintext) = records.read(&mut socket).await? {
        while !plaintext.is_empty() {
            if let Some((kind, body)) = packages.next(&mut plaintext)? {
                if kind == MSG_TYPE_COMM {
                    if !had_comm {
                        info!("RCS first authenticated comm package received, body_bytes={}", body.len());
                        had_comm = true;
                    }
                    debug!("RCS authenticated package type=comm body_bytes={}", body.len());
                    sender
                        .send(RcsEvent::Iap(body))
                        .await
                        .map_err(|_| RcsError::ReceiverClosed { operation: "iAP2 body" })?;
                } else {
                    debug!(
                        "RCS authenticated package type={kind:#010x} body_bytes={} has no iAP2 payload",
                        body.len()
                    );
                }
            }
        }
    }
    packages.finish()?;
    Err(RcsError::PeerEof)
}
