mod timeline;
use crate::AppResult;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::{self, Write as FmtWrite},
    io::{self, Write},
    mem::size_of,
    sync::{Arc, Mutex},
    time::Instant,
};
pub use timeline::AudioPath;

pub const NORMAL_LOG_BUDGET: usize = 64 * 1024;
pub const DEBUG_LOG_BUDGET: usize = 512 * 1024;
pub const PROTOCOL_BUDGET: usize = 512 * 1024;
pub const SNAPSHOT_BUDGET: usize = 16 * 1024;
pub const EXPORT_BUDGET: usize = 128 * 1024;
const EXPORT_LOG_BUDGET: usize = 24 * 1024;
const EXPORT_PROTOCOL_BUDGET: usize = 32 * 1024;
const EVENT_BUDGET: usize = 4096;
const TOUCH_RECORD_BYTES: usize = 768;
const TOUCH_COUNT: usize = 30;
const MAX_SECTIONS: usize = 20;
const MAX_SECTION_BYTES: usize = 1024;
const FRAME: usize = size_of::<u32>();

// The allocation AND this metadata fit within the specified budget. Length prefixes
// live in the circular allocation; there are no per-record heap objects.
#[derive(Clone)]
struct ByteRing {
    bytes: Box<[u8]>,
    head: usize,
    used: usize,
    records: usize,
    overwritten: u64,
    truncated: u64,
}

impl ByteRing {
    fn new(budget: usize) -> Self {
        assert!(budget > size_of::<Self>() + FRAME);
        Self {
            bytes: vec![0; budget - size_of::<Self>()].into_boxed_slice(),
            head: 0,
            used: 0,
            records: 0,
            overwritten: 0,
            truncated: 0,
        }
    }
    fn copy_in(&mut self, at: usize, data: &[u8]) {
        let first = data.len().min(self.bytes.len() - at);
        self.bytes[at..at + first].copy_from_slice(&data[..first]);
        self.bytes[..data.len() - first].copy_from_slice(&data[first..]);
    }
    fn copy_out(&self, at: usize, out: &mut [u8]) {
        let length = out.len();
        let first = length.min(self.bytes.len() - at);
        out[..first].copy_from_slice(&self.bytes[at..at + first]);
        out[first..].copy_from_slice(&self.bytes[..length - first]);
    }
    fn length_at(&self, at: usize) -> usize {
        let mut length = [0; FRAME];
        self.copy_out(at, &mut length);
        u32::from_le_bytes(length) as usize
    }
    fn pop(&mut self) {
        let length = FRAME + self.length_at(self.head);
        self.head = (self.head + length) % self.bytes.len();
        self.used -= length;
        self.records -= 1;
        self.overwritten = self.overwritten.saturating_add(1);
    }
    fn begin(&mut self, length: usize) -> usize {
        assert!(length + FRAME <= self.bytes.len());
        while self.bytes.len() - self.used < length + FRAME {
            self.pop();
        }
        let tail = (self.head + self.used) % self.bytes.len();
        self.copy_in(tail, &(length as u32).to_le_bytes());
        self.used += length + FRAME;
        self.records += 1;
        (tail + FRAME) % self.bytes.len()
    }
    fn push(&mut self, bytes: &[u8]) {
        let length = bytes.len().min(self.bytes.len() - FRAME);
        if length != bytes.len() {
            self.truncated = self.truncated.saturating_add(1);
        }
        let tail = self.begin(length);
        self.copy_in(tail, &bytes[..length]);
    }
    fn for_each(&self, mut visit: impl FnMut(&[u8], &[u8])) {
        let mut at = self.head;
        for _ in 0..self.records {
            let length = self.length_at(at);
            at = (at + FRAME) % self.bytes.len();
            let first = length.min(self.bytes.len() - at);
            visit(&self.bytes[at..at + first], &self.bytes[..length - first]);
            at = (at + length) % self.bytes.len();
        }
    }
    fn text(&self, limit: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.used.min(limit));
        // Export is bounded to one ring. Status uses a small tail without cloning the ring.
        let total: usize = self.used - self.records * FRAME;
        let mut skip = total.saturating_sub(limit);
        self.for_each(|a, b| {
            for part in [a, b] {
                let n = skip.min(part.len());
                skip -= n;
                out.extend_from_slice(&part[n..]);
            }
        });
        out
    }
    fn values(&self) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.records);
        self.for_each(|a, b| {
            let mut bytes = Vec::with_capacity(a.len() + b.len());
            bytes.extend_from_slice(a);
            bytes.extend_from_slice(b);
            out.push(serde_json::from_slice(&bytes).expect("ring contains validated JSON"));
        });
        out
    }
    fn text_context(&self, budget: usize) -> TextContext {
        let mut at = self.head;
        let mut total = self.used - self.records * FRAME;
        let mut omitted_records = 0;
        // Raw length is a lower bound on JSON-escaped length. Walk only framing
        // metadata to skip old records before copying a bounded complete suffix.
        while total > budget {
            let length = self.length_at(at);
            total -= length;
            at = (at + FRAME + length) % self.bytes.len();
            omitted_records += 1;
        }
        let mut bytes = vec![0; total];
        let mut lengths = Vec::with_capacity(self.records - omitted_records);
        let mut copied = 0;
        for _ in omitted_records..self.records {
            let length = self.length_at(at);
            at = (at + FRAME) % self.bytes.len();
            self.copy_out(at, &mut bytes[copied..copied + length]);
            copied += length;
            lengths.push(length);
            at = (at + length) % self.bytes.len();
        }
        TextContext {
            bytes,
            lengths,
            omitted_records,
        }
    }
    fn metrics(&self) -> Value {
        json!({"budget_bytes": self.bytes.len() + size_of::<Self>(), "backing_bytes": self.bytes.len(), "used_bytes":self.used, "records":self.records, "overwritten":self.overwritten, "truncated":self.truncated})
    }
}

struct TextContext {
    bytes: Vec<u8>,
    lengths: Vec<usize>,
    omitted_records: usize,
}
impl TextContext {
    fn export(self, budget: usize) -> Value {
        let text = String::from_utf8(self.bytes).expect("log and protocol records are UTF-8");
        let mut at = 0;
        // JSON escaping happens after releasing the shared diagnostic mutex.
        let costs: Vec<_> = self
            .lengths
            .iter()
            .map(|length| {
                let end = at + length;
                let cost = serde_json::to_vec(&text[at..end])
                    .expect("text JSON encoding cannot fail")
                    .len()
                    - 2;
                at = end;
                cost
            })
            .collect();
        let mut encoded_bytes: usize = costs.iter().sum();
        let mut start = 0;
        let mut omitted = 0;
        for (length, cost) in self.lengths.iter().zip(costs) {
            if encoded_bytes <= budget {
                break;
            }
            encoded_bytes -= cost;
            start += length;
            omitted += 1;
        }
        json!({"text":&text[start..],"exported_records":self.lengths.len()-omitted,"omitted_records":self.omitted_records+omitted,"encoded_text_bytes":encoded_bytes,"encoded_text_budget_bytes":budget})
    }
}

struct TextBuffer<const N: usize> {
    bytes: [u8; N],
    len: usize,
    truncated: bool,
}
impl<const N: usize> TextBuffer<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
            truncated: false,
        }
    }
    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}
impl<const N: usize> fmt::Write for TextBuffer<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut length = text.len().min(N - self.len);
        while !text.is_char_boundary(length) {
            length -= 1;
        }
        self.bytes[self.len..self.len + length].copy_from_slice(&text.as_bytes()[..length]);
        self.len += length;
        self.truncated |= length < text.len();
        Ok(())
    }
}

struct LimitedBytes {
    bytes: Vec<u8>,
    limit: usize,
}
impl LimitedBytes {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(limit),
            limit,
        }
    }
}
impl Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("diagnostic size limit exceeded"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sensitive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase().replace(['-', ' '], "_");
    [
        "password",
        "passphrase",
        "secret",
        "link_key",
        "linkkey",
        "private_key",
        "privatekey",
        "pairing",
        "homekit",
        "certificate",
        "firmware",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || lower == "keys"
        || lower == "key"
}

fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (name, value) in map {
                if sensitive_name(name) {
                    *value = Value::String("[redacted]".into());
                } else {
                    redact(value);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                redact(value);
            }
        }
        _ => (),
    }
}

fn encode(mut value: Value, limit: usize) -> AppResult<Vec<u8>> {
    redact(&mut value);
    let mut out = LimitedBytes::new(limit);
    serde_json::to_writer(&mut out, &value)?;
    Ok(out.bytes)
}

struct Inner {
    capture_id: Option<u64>,
    debug: bool,
    log: ByteRing,
    protocol: Option<ByteRing>,
    snapshots: ByteRing,
    events: ByteRing,
    touch: ByteRing,
    sections: BTreeMap<String, Box<[u8]>>,
    rejected: u64,
}

pub struct Diagnostics {
    timeline: timeline::Timeline,
    start: Instant,
    inner: Mutex<Inner>,
}

impl Diagnostics {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            timeline: Default::default(),
            inner: Mutex::new(Inner {
                debug: false,
                capture_id: None,
                log: ByteRing::new(NORMAL_LOG_BUDGET),
                protocol: None,
                snapshots: ByteRing::new(SNAPSHOT_BUDGET),
                events: ByteRing::new(EVENT_BUDGET),
                touch: ByteRing::new(TOUCH_COUNT * (TOUCH_RECORD_BYTES + FRAME) + size_of::<ByteRing>()),
                sections: BTreeMap::new(),
                rejected: 0,
            }),
        })
    }
    pub fn debug_enabled(&self) -> bool {
        self.inner.lock().expect("diagnostic mutex poisoned").debug
    }
    pub fn set_debug(&self, enabled: bool) {
        self.set_capture(enabled, None);
    }
    pub(crate) fn set_capture(&self, enabled: bool, capture_id: Option<u64>) {
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        if inner.debug == enabled && (!enabled || inner.capture_id == capture_id) {
            return;
        }
        // Drop large allocations before allocating replacements. Reset detail buffers at a toggle.
        inner.protocol = None;
        inner.log = ByteRing::new(NORMAL_LOG_BUDGET);
        if enabled {
            inner.log = ByteRing::new(DEBUG_LOG_BUDGET);
            inner.protocol = Some(ByteRing::new(PROTOCOL_BUDGET));
        }
        inner.capture_id = capture_id;
        self.toggle_timeline(enabled, capture_id);
        inner.debug = enabled;
        let message = if enabled {
            b"debug enabled (RAM only)\n".as_slice()
        } else {
            b"debug disabled; raw detail buffers freed\n".as_slice()
        };
        inner.log.push(message);
    }
    pub fn record(&self, level: log::Level, module: &str, text: &str) {
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        if !inner.debug && level > log::Level::Warn {
            return;
        }
        let mut out = TextBuffer::<4096>::new();
        writeln!(out, "{} {} {}: {}", self.start.elapsed().as_millis(), level, module, text).expect("fixed text writer cannot fail");
        if out.truncated {
            inner.log.truncated = inner.log.truncated.saturating_add(1);
        }
        inner.log.push(out.bytes());
    }
    fn rejected(&self, context: &str, error: &dyn fmt::Display) {
        self.record(log::Level::Warn, "diagnostics", &format!("{context}: {error}"));
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        inner.rejected = inner.rejected.saturating_add(1);
    }
    pub fn event(&self, value: Value) {
        match encode(value, 768) {
            Ok(bytes) => self
                .inner
                .lock()
                .expect("diagnostic mutex poisoned")
                .events
                .push(&bytes),
            Err(error) => self.rejected("structured event rejected", &error),
        }
    }
    pub fn set_status(&self, section: &str, value: Value) {
        if section.is_empty()
            || section.len() > 32
            || !section
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            || sensitive_name(section)
        {
            self.rejected("status section rejected", &"invalid or sensitive section name");
            return;
        }
        let bytes = match encode(value, MAX_SECTION_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.rejected("status section rejected", &error);
                return;
            }
        };
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        if inner.sections.len() == MAX_SECTIONS && !inner.sections.contains_key(section) {
            drop(inner);
            self.rejected("status section rejected", &"maximum section count reached");
            return;
        }
        inner
            .sections
            .insert(section.into(), bytes.into_boxed_slice());
    }
    pub fn snapshot(&self, name: &str, bytes: &[u8]) {
        // Only explicitly supplied non-secret snapshots are retained. This never reads paths.
        if name.is_empty()
            || name.len() > 48
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
            || sensitive_name(name)
        {
            self.rejected("snapshot rejected", &"invalid or sensitive snapshot name");
            return;
        }
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        let header = format!("\n[{name}]\n");
        let length = bytes
            .len()
            .min(inner.snapshots.bytes.len() - FRAME - header.len());
        if length < bytes.len() {
            inner.snapshots.truncated = inner.snapshots.truncated.saturating_add(1);
        }
        let at = inner.snapshots.begin(header.len() + length);
        inner.snapshots.copy_in(at, header.as_bytes());
        let next = (at + header.len()) % inner.snapshots.bytes.len();
        inner.snapshots.copy_in(next, &bytes[..length]);
    }
    pub fn control(&self, direction: &str, msg_id: u32, payload: &[u8]) {
        let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
        let Some(ring) = inner.protocol.as_mut() else {
            return;
        };
        // No hex/string allocation at all until the RAM debug ring is enabled.
        let mut dir = TextBuffer::<32>::new();
        dir.write_str(direction)
            .expect("fixed text writer cannot fail");
        let dir = std::str::from_utf8(dir.bytes()).expect("formatted text is UTF-8");
        let captured = payload.len().min((ring.bytes.len() - FRAME - 160) / 2);
        let header = format!(
            "{} {dir} msg_id={msg_id} payload_bytes={} captured_bytes={captured} hex=",
            self.start.elapsed().as_millis(),
            payload.len(),
        );
        let length = header.len() + captured * 2 + 1;
        let mut at = ring.begin(length);
        ring.copy_in(at, header.as_bytes());
        at = (at + header.len()) % ring.bytes.len();
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in &payload[..captured] {
            ring.copy_in(at, &[HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]]);
            at = (at + 2) % ring.bytes.len();
        }
        ring.copy_in(at, b"\n");
        if captured < payload.len() {
            ring.truncated = ring.truncated.saturating_add(1);
        }
    }
    pub fn touch(&self, msg_id: u32, payload: &[u8], parsed: Value) {
        if !matches!(msg_id, 0x68001..=0x68004 | 0x6800a..=0x6800e) {
            return;
        }
        let raw_len = payload.len().min(128);
        let mut hex = TextBuffer::<256>::new();
        for byte in &payload[..raw_len] {
            write!(hex, "{byte:02x}").expect("fixed text writer cannot fail");
        }
        let value = json!({"msg_id":msg_id,"payload_bytes":payload.len(),"raw_hex":std::str::from_utf8(hex.bytes()).expect("hex is ASCII"),"raw_truncated":raw_len < payload.len(),"parsed":parsed});
        match encode(value, TOUCH_RECORD_BYTES) {
            Ok(bytes) => {
                let mut inner = self.inner.lock().expect("diagnostic mutex poisoned");
                if inner.touch.records == TOUCH_COUNT {
                    inner.touch.pop();
                }
                inner.touch.push(&bytes);
            }
            Err(error) => self.rejected("touch sample rejected", &error),
        }
    }
    pub fn status(&self) -> Value {
        let inner = self.inner.lock().expect("diagnostic mutex poisoned");
        self.status_locked(&inner, true)
    }
    pub fn export(&self) -> Value {
        let (status, log, protocol) = {
            let inner = self.inner.lock().expect("diagnostic mutex poisoned");
            (
                self.status_locked(&inner, false),
                inner.log.text_context(EXPORT_LOG_BUDGET),
                inner
                    .protocol
                    .as_ref()
                    .map(|ring| ring.text_context(EXPORT_PROTOCOL_BUDGET)),
            )
        };
        json!({
            "schema_version":1,
            "timeline_available":self.timeline_available(),
            "status":status,
            "log":log.export(EXPORT_LOG_BUDGET),
            "protocol":protocol.map(|context| context.export(EXPORT_PROTOCOL_BUDGET)),
        })
    }
    fn status_locked(&self, inner: &Inner, tails: bool) -> Value {
        let sections: BTreeMap<_, Value> = inner
            .sections
            .iter()
            .map(|(name, bytes)| {
                (
                    name.as_str(),
                    serde_json::from_slice(bytes).expect("section contains validated JSON"),
                )
            })
            .collect();
        let mut status = json!({
            "debug_mode":inner.debug,"uptime_ms":self.start.elapsed().as_millis() as u64,
            "rings":{"log":inner.log.metrics(),"protocol":inner.protocol.as_ref().map(ByteRing::metrics),"snapshots":inner.snapshots.metrics(),"events":inner.events.metrics(),"touch":inner.touch.metrics()},
            "sections":sections,"events":inner.events.values(),"touch":inner.touch.values(),"rejected_records":inner.rejected,
        });
        if tails {
            status["log_tail"] = json!(String::from_utf8_lossy(&inner.log.text(2048)));
            status["protocol_tail"] = json!(
                inner
                    .protocol
                    .as_ref()
                    .map(|ring| String::from_utf8_lossy(&ring.text(1024)).into_owned())
            );
        }
        status
    }
}

#[cfg(test)]
#[path = "../tests/web_diagnostics.rs"]
mod tests;
