//! Bounded structured events only. No payload buffers or text from the phone.
use super::{ByteRing, Diagnostics};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

// Leave space for the envelope within the 128 KiB per-source archive limit.
const BUDGET: usize = 124 * 1024;

#[derive(Default)]
pub(super) struct Timeline {
    active: AtomicBool,
    state: Mutex<State>,
}
#[derive(Default)]
struct State {
    capture: Option<Capture>,
    session: u64,
    connected: bool,
}
#[derive(Clone, Copy, serde::Serialize)]
pub enum AudioPath {
    Navi,
    Tts,
    Vr,
    Mic,
}
impl AudioPath {
    fn direction(self) -> &'static str {
        match self {
            Self::Navi => "app->MD",
            Self::Mic => "HU->MD",
            _ => "MD->HU",
        }
    }
}
#[derive(Default)]
struct Span {
    packets: u64,
    bytes: u64,
    last_at_us: u64,
    last_pts_ms: u32,
    last_len: usize,
    stage: &'static str,
}
struct Capture {
    capture_id: Option<u64>,
    audio: [Span; 4],
    start: u64,
    stop: Option<u64>,
    seq: u64,
    oversized: u64,
    ring: ByteRing,
}
impl State {
    fn close_audio(&mut self, now: u64, path: AudioPath, reason: &str) {
        let Some(c) = &mut self.capture else { return };
        let span = std::mem::take(&mut c.audio[path as usize]);
        if span.packets > 0 {
            self.push(now,path.direction(),"audio.last",json!({"path":path,"reason":reason,"packets":span.packets,"bytes":span.bytes,"last_at_us":span.last_at_us,"pts_ms":span.last_pts_ms,"last_bytes":span.last_len,"stage":span.stage}));
        }
    }
    fn close_all(&mut self, now: u64, reason: &str) {
        for path in [AudioPath::Navi, AudioPath::Tts, AudioPath::Vr, AudioPath::Mic] {
            self.close_audio(now, path, reason);
        }
    }

    fn push(&mut self, us: u64, direction: &str, event: &str, fields: Value) {
        let Some(c) = &mut self.capture else { return };
        if c.stop.is_some() {
            return;
        }
        c.seq += 1;
        let record = json!({"seq":c.seq,"at_us":us,"session":self.session,"direction":direction,"event":event,"fields":fields});
        let bytes = serde_json::to_vec(&record).expect("timeline event JSON");
        if bytes.len() > 1024 {
            c.oversized += 1;
        } else {
            c.ring.push(&bytes);
        }
    }
}
impl Diagnostics {
    fn at_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
    pub(super) fn toggle_timeline(&self, enabled: bool, capture_id: Option<u64>) {
        let mut s = self.timeline.state.lock().expect("timeline mutex");
        let now = self.at_us();
        let connected = s.connected;
        if enabled {
            s.capture = Some(Capture {
                capture_id,
                audio: Default::default(),
                start: now,
                stop: None,
                seq: 0,
                oversized: 0,
                ring: ByteRing::new(BUDGET),
            });
            s.push(now, "app", "capture.start", json!({"connected":connected}));
        } else if s.capture.is_some() {
            s.close_all(now, "capture.stop");
            s.push(now, "app", "capture.stop", json!({"connected":connected}));
            s.capture.as_mut().expect("active capture").stop = Some(now);
        }
        self.timeline.active.store(enabled, Ordering::Release);
    }
    pub fn timeline_enabled(&self) -> bool {
        self.timeline.active.load(Ordering::Acquire)
    }
    pub fn timeline_session(&self, connected: bool) {
        let mut s = self.timeline.state.lock().expect("timeline mutex");
        s.close_all(self.at_us(), "transport");
        if connected {
            s.session += 1;
        }
        s.connected = connected;
        s.push(
            self.at_us(),
            "app",
            if connected { "transport.start" } else { "transport.end" },
            json!({}),
        );
    }
    pub fn timeline(&self, direction: &'static str, event: &'static str, fields: impl FnOnce() -> Value) {
        if !self.timeline_enabled() {
            return;
        }
        let fields = fields();
        let mut s = self.timeline.state.lock().expect("timeline mutex");
        s.push(self.at_us(), direction, event, fields);
    }
    pub fn audio_packet(&self, path: AudioPath, pts_ms: u32, bytes: usize, stage: &'static str) {
        if !self.timeline_enabled() {
            return;
        }
        let mut s = self.timeline.state.lock().expect("timeline mutex");
        let now = self.at_us();
        let Some(c) = s.capture.as_mut().filter(|c| c.stop.is_none()) else {
            return;
        };
        let span = &mut c.audio[path as usize];
        span.packets += 1;
        span.bytes += bytes as u64;
        span.last_at_us = now;
        span.last_pts_ms = pts_ms;
        span.last_len = bytes;
        span.stage = stage;
        if span.packets == 1 {
            s.push(
                now,
                path.direction(),
                "audio.first",
                json!({"path":path,"pts_ms":pts_ms,"bytes":bytes,"stage":stage}),
            );
        }
    }
    pub fn audio_boundary(&self, path: AudioPath, reason: &str) {
        if self.timeline_enabled() {
            self.timeline
                .state
                .lock()
                .expect("timeline mutex")
                .close_audio(self.at_us(), path, reason);
        }
    }
    pub fn timeline_available(&self) -> bool {
        self.timeline
            .state
            .lock()
            .expect("timeline mutex")
            .capture
            .is_some()
    }
    pub fn timeline_snapshot(&self) -> Value {
        let (mut header, ring) = {
            let s = self.timeline.state.lock().expect("timeline mutex");
            let Some(c) = &s.capture else { return Value::Null };
            (
                json!({"schema_version":1,"clock":"monotonic","origin":"app_diagnostics_start","unit":"us",
                "capture_id":c.capture_id,"start_us":c.start,"stop_us":c.stop,"snapshot_us":self.at_us(),"last_seq":c.seq,
                "omitted_records":c.oversized+c.ring.overwritten,"oversized":c.oversized,"overwritten":c.ring.overwritten}),
                c.ring.clone(),
            )
        };
        header["events"] = Value::Array(ring.values());
        header
    }
}
