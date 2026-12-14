use catplay_rcs::protocol;

use bytes::BytesMut;
use catplay_iap2_client::tokio::{AsyncClient, AsyncClientDrain};
use catplay_iap2_link::PacketCoder;
use catplay_util::{AsyncShutdown, EventSleeper, EventToken};
use futures::future::BoxFuture;

use crate::rtsp_frame::{RtspError, RtspFuture, RtspResult};
pub(crate) use catplay_rcs::RcsEvent;
use catplay_rcs::RcsTransport;

pub(crate) struct RcsTunnel {
    transport: RcsTransport,
    pending: Option<RtspResult<RcsEvent>>,
    iap_input: BytesMut,
    iap_coder: PacketCoder,
}

impl RcsTunnel {
    pub(crate) async fn bind(bind: std::net::SocketAddr, peer: std::net::IpAddr, key: [u8; 32]) -> RtspResult<(Self, u16)> {
        let (transport, port) = RcsTransport::bind(bind, peer, key)
            .await
            .map_err(RtspError::foreign)?;
        Ok((
            Self {
                transport,
                pending: None,
                iap_input: BytesMut::new(),
                iap_coder: PacketCoder::new(false),
            },
            port,
        ))
    }

    pub(crate) fn take(&mut self) -> Option<RtspResult<RcsEvent>> {
        self.pending.take()
    }

    pub(crate) fn feed_iap(&mut self, mut bytes: &[u8], client: &mut AsyncClient) -> RtspResult<()> {
        // Validate complete link frames before the upstream void-returning read_frame_buf API.
        // This bounds its partial input and surfaces checksum/length failures to the RX reconciler.
        while !bytes.is_empty() {
            let room = protocol::MAX_PACKAGE - self.iap_input.len();
            if room == 0 {
                return Err(RtspError::PayloadTooBig(self.iap_input.len() + bytes.len(), protocol::MAX_PACKAGE));
            }
            let count = bytes.len().min(room).min(1024);
            self.iap_input.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            while let Some(packet) = self
                .iap_coder
                .decode(&mut self.iap_input)
                .map_err(RtspError::foreign)?
            {
                let mut encoded = BytesMut::new();
                self.iap_coder
                    .encode(packet, &mut encoded)
                    .map_err(RtspError::foreign)?;
                client
                    .read_frame_buf_checked(&encoded)
                    .map_err(RtspError::foreign)?;
            }
        }
        Ok(())
    }
}

impl EventSleeper for RcsTunnel {
    async fn sleep(&mut self) -> Option<EventToken> {
        if self.pending.is_none() {
            self.pending = Some(self.transport.recv().await.map_err(RtspError::foreign));
        }
        Some(EventToken(1))
    }
}

impl AsyncShutdown for RcsTunnel {
    async fn shutdown(&mut self) {
        if let Some(Err(error)) = self.pending.take() {
            log::warn!("RCS pending receive error during session shutdown: {error:?}");
        }
        self.transport.shutdown().await;
    }
}

#[derive(Default)]
pub(crate) struct IapOutput {
    drain: Option<AsyncClientDrain>,
    ready: bool,
    data_selected: bool,
    had_accepted_command: bool,
    inflight: Option<BoxFuture<'static, RtspResult<()>>>,
    completed: Option<RtspResult<()>>,
}

impl IapOutput {
    pub(crate) fn new(drain: AsyncClientDrain) -> Self {
        Self {
            drain: Some(drain),
            ..Self::default()
        }
    }

    pub(crate) fn select_data(&mut self) {
        self.data_selected = true;
        self.ready = false;
    }

    pub(crate) fn legacy_input(&mut self) {
        if !self.data_selected {
            self.ready = true;
        }
    }

    pub(crate) fn connected(&mut self) {
        assert!(self.data_selected, "RCS connection requires a committed data SETUP");
        self.ready = true;
    }

    pub(crate) fn finish_command(&mut self) -> RtspResult<()> {
        if let Some(result) = self.completed.take() {
            result?;
            if !self.had_accepted_command {
                log::info!("iAP2 first outbound iAPSendMessage accepted by event peer, RTSP=200");
                self.had_accepted_command = true;
            }
        }
        Ok(())
    }

    pub(crate) fn take_bytes(&mut self) -> Option<Vec<u8>> {
        if !self.ready || self.inflight.is_some() {
            return None;
        }
        self.drain
            .as_mut()?
            .take()
            .map(|packet| packet.into_inner())
    }

    pub(crate) fn start_command(&mut self, future: RtspFuture) {
        assert!(self.inflight.is_none(), "only one RCS event command may be in flight");
        self.inflight = Some(Box::pin(async move {
            future.await?.ok()?;
            Ok(())
        }));
    }
}

// A SETUP can create several streams before one fails. Only newly created slots
// belong to that transaction; streams established by earlier requests survive.
pub(crate) async fn rollback_new<T: AsyncShutdown>(existed: bool, slot: &mut Option<T>) {
    if !existed && let Some(mut stream) = slot.take() {
        stream.shutdown().await;
    }
}

impl EventSleeper for IapOutput {
    async fn sleep(&mut self) -> Option<EventToken> {
        if self.completed.is_some() {
            return Some(EventToken(1));
        }
        if let Some(future) = self.inflight.as_mut() {
            self.completed = Some(future.await);
            self.inflight = None;
            Some(EventToken(1))
        } else if self.ready {
            self.drain.sleep().await
        } else {
            None
        }
    }
}

impl AsyncShutdown for IapOutput {
    async fn shutdown(&mut self) {
        if let Some(Err(error)) = self.completed.as_ref() {
            log::warn!("RCS pending event response error during session shutdown: {error:?}");
        }
        if self.inflight.is_some() {
            log::debug!("Cancelling in-flight RCS event command as the session shuts down");
        }
        *self = Self::default();
    }
}

#[cfg(test)]
#[path = "../tests/unit/rcs_bridge.rs"]
mod tests;
