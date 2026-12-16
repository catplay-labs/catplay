//! Wire observations are for diagnostics only.
use crate::{config::CarLifeTransport, monitor::Monitor, proxy_rpc::car_manager::CarManager};
use openlife_md::{
    Chunk, Message, frame,
    transport::{Receiver, Sender, Transport, WriteCompletion},
};
use serde_json::json;
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
#[derive(Default)]
pub(crate) struct Stats {
    tx: AtomicU64,
    rx: AtomicU64,
    tx_bytes: AtomicU64,
    rx_bytes: AtomicU64,
    media: AtomicU64,
    write_ns: AtomicU64,
    max_ns: AtomicU64,
    video_ns: AtomicU64,
}
impl Stats {
    pub(crate) fn status(&self, mode: CarLifeTransport) -> serde_json::Value {
        let read = |v: &AtomicU64| v.load(Ordering::Relaxed);
        json!({
            "mode": match mode { CarLifeTransport::Usb => "usb", CarLifeTransport::TcpListen => "tcp" },
            "sent": read(&self.tx),
            "received": read(&self.rx),
            "tx_frames": read(&self.tx),
            "rx_frames": read(&self.rx),
            "tx_bytes": read(&self.tx_bytes),
            "rx_bytes": read(&self.rx_bytes),
            "media_frames": read(&self.media),
            "write_ms": read(&self.write_ns) / 1_000_000,
            "max_write_ms": read(&self.max_ns) / 1_000_000,
            "video_write_ms": read(&self.video_ns) / 1_000_000,
        })
    }
}
pub(crate) struct Observed<T> {
    pub(crate) inner: T,
    pub(crate) link: CarManager,
    pub(crate) monitor: Monitor,
    pub(crate) seen: u16,
}
impl<T: Transport> Transport for Observed<T> {
    type Rx = Observed<T::Rx>;
    type Tx = Observed<T::Tx>;
    fn split(self) -> (Self::Rx, Self::Tx) {
        let (rx, tx) = self.inner.split();
        (
            Observed {
                inner: rx,
                link: self.link.clone(),
                monitor: self.monitor.clone(),
                seen: 0,
            },
            Observed {
                inner: tx,
                link: self.link,
                monitor: self.monitor,
                seen: 0,
            },
        )
    }
}
impl<R: Receiver> Receiver for Observed<R> {
    async fn recv(&mut self) -> io::Result<Option<Chunk>> {
        let chunk = self.inner.recv().await?;
        if let Some(c) = &chunk {
            let stats = &self.link.0.stats;
            stats.rx.fetch_add(1, Ordering::Relaxed);
            stats
                .rx_bytes
                .fetch_add(c.body.len() as u64, Ordering::Relaxed);
            // Count wire PCM before OpenLife's microphone ownership filter.
            if c.channel == 5
                && self.link.probe_running()
                && let Some(m) = frame::decode(c.channel, &c.body)
                && m.service_type == openlife_md::service::VR_MIC_DATA
            {
                self.link.probe_pcm(&m.body);
            }
            if c.channel == 1
                && let Some(m) = frame::decode(1, &c.body)
            {
                if let Err(error) = super::probes::boot_snapshot(&mut self.seen, &m, &self.monitor) {
                    self.monitor.error("capture CarManager handshake", &error);
                }
                self.link.trace(false, m, &self.monitor, "received");
            } else if c.channel == frame::VR
                && self.monitor.diagnostics().timeline_enabled()
                && let Some(header) = super::anchors::AudioHeader::read(c)
            {
                header.observe(self.monitor.diagnostics(), "received");
            }
        }
        Ok(chunk)
    }
}
struct Write {
    start: Instant,
    channel: u32,
    len: u64,
    control: Option<Message>,
    audio: Option<super::anchors::AudioHeader>,
    probe_audio: bool,
}
impl Write {
    fn new(c: &Chunk, link: &CarManager) -> Self {
        Self {
            start: Instant::now(),
            // A previous stream may still have queued frames after its Stop.
            probe_audio: c.channel == frame::MEDIA
                && link.probe_running()
                && frame::decode(c.channel, &c.body).is_some_and(|m| {
                    m.service_type == openlife_md::service::MEDIA_DATA
                        && m.timestamp_ms
                            .is_some_and(|ts| link.probe_matches(ts, &m.body))
                }),
            audio: if matches!(c.channel, frame::TTS | frame::VR)
                && link
                    .trace_diagnostics()
                    .is_some_and(|d| d.timeline_enabled())
            {
                super::anchors::AudioHeader::read(c)
            } else {
                None
            },
            channel: c.channel,
            len: c.body.len() as u64,
            control: if c.channel == 1 { frame::decode(1, &c.body) } else { None },
        }
    }
    fn complete(self, link: &CarManager, monitor: &Monitor, stage: &'static str) {
        let stats = &link.0.stats;
        let ns = self.start.elapsed().as_nanos() as u64;
        stats.tx.fetch_add(1, Ordering::Relaxed);
        stats.tx_bytes.fetch_add(self.len, Ordering::Relaxed);
        stats.write_ns.fetch_add(ns, Ordering::Relaxed);
        stats.max_ns.fetch_max(ns, Ordering::Relaxed);
        if self.channel == 2 {
            stats.video_ns.fetch_add(ns, Ordering::Relaxed);
        }
        if self.channel == 3 {
            stats.media.fetch_add(1, Ordering::Relaxed);
        }
        if self.probe_audio {
            link.probe_written();
        }
        if let Some(header) = self.audio {
            header.observe(monitor.diagnostics(), stage);
        }
        if let Some(m) = self.control {
            link.trace(true, m, monitor, stage);
        }
    }
}
impl<W: Sender> Sender for Observed<W> {
    async fn send(&mut self, c: Chunk) -> io::Result<()> {
        let write = Write::new(&c, &self.link);
        // TCP send() only admits a frame to its socket queue.
        if write.probe_audio {
            self.inner.send_confirmed(c).await?;
        } else {
            self.inner.send(c).await?;
        }
        let stage = match self.link.config().carlife_transport {
            CarLifeTransport::Usb => "written",
            CarLifeTransport::TcpListen => "socket_queued",
        };
        write.complete(&self.link, &self.monitor, stage);
        Ok(())
    }
    async fn start_confirmed(&mut self, c: Chunk) -> io::Result<WriteCompletion> {
        let write = Write::new(&c, &self.link);
        let done = self.inner.start_confirmed(c).await?;
        let link = self.link.clone();
        let monitor = self.monitor.clone();
        Ok(Box::pin(async move {
            done.await?;
            write.complete(&link, &monitor, "written");
            Ok(())
        }))
    }
    async fn send_confirmed(&mut self, c: Chunk) -> io::Result<()> {
        self.start_confirmed(c).await?.await
    }
}
impl CarManager {
    fn trace(&self, outgoing: bool, message: Message, monitor: &Monitor, stage: &'static str) {
        super::anchors::control(monitor.diagnostics(), &message, if outgoing { "MD->HU" } else { "HU->MD" }, stage);
        self.0.handshake.observe(outgoing, &message);
        monitor
            .diagnostics()
            .control(if outgoing { "MD->HU" } else { "HU->MD" }, message.service_type, &message.body);
    }
}

impl CarManager {
    pub(crate) fn observe_event(&self, event: openlife_md::link::Event, monitor: &Monitor) {
        use openlife_md::{link::Event, service, subscription};
        match event {
            Event::Subscription { service, entries }
                if entries
                    .iter()
                    .any(|entry| entry.module == subscription::TURN_BY_TURN) =>
            {
                match service {
                    service::HU_DATA_SUBSCRIBE_START => self.0.tbt_subscribed.store(true, Ordering::Release),
                    service::HU_DATA_SUBSCRIBE_STOP => self.0.tbt_subscribed.store(false, Ordering::Release),
                    _ => {}
                }
            }
            Event::Input(input) if monitor.diagnostics().debug_enabled() => {
                monitor
                    .diagnostics()
                    .touch(input.service_type(), &input.encode(), json!({"input":format!("{input:?}")}));
            }
            _ => {}
        }
    }
}
