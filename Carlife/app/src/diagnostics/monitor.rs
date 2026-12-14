use crate::{AppResult, diagnostics::Diagnostics};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

struct Inner {
    diagnostics: Arc<Diagnostics>,
    sequence: AtomicU64,
}
#[derive(Clone)]
pub struct Monitor(Arc<Inner>);
impl Monitor {
    pub fn new(diagnostics: Arc<Diagnostics>) -> Self {
        Self(Arc::new(Inner {
            diagnostics,
            sequence: AtomicU64::new(1),
        }))
    }
    pub fn diagnostics(&self) -> &Arc<Diagnostics> {
        &self.0.diagnostics
    }
    pub fn audio_id(&self) -> u64 {
        self.0.sequence.fetch_add(1, Ordering::Relaxed)
    }
    pub fn emit(&self, value: Value) {
        let encoded = serde_json::to_vec(&value).expect("JSON Value serializable");
        if encoded.len() <= 768 {
            self.0.diagnostics.event(value);
        } else {
            self.0
                .diagnostics
                .event(json!({"event":value["event"],"detail_bytes":encoded.len()}));
            if self.0.diagnostics.debug_enabled() {
                self.0
                    .diagnostics
                    .record(log::Level::Info, "events", std::str::from_utf8(&encoded).expect("JSON UTF8"));
            }
        }
    }
    pub fn error(&self, context: &str, error: &impl std::fmt::Debug) {
        self.0
            .diagnostics
            .record(log::Level::Error, "runtime", &format!("{context}: {error:?}"));
    }
}

struct Logger(Monitor);
struct LimitedText(String);
impl std::fmt::Write for LimitedText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let mut n = s.len().min(1024usize.saturating_sub(self.0.len()));
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.0.push_str(&s[..n]);
        Ok(())
    }
}
impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        // Upstream WARN dumps include RTSP authentication payloads and UI DrawText PINs.
        // Typed callbacks retain diagnostics; rendering errors still propagate normally.
        if matches!(
            metadata.target(),
            "catplay_carplay::rtsp_session::rtsp_receiver" | "catplay_carplay::events::events_client" | "catplay_fb::renderer"
        ) && metadata.level() == log::Level::Warn
        {
            return false;
        }
        metadata.level() <= log::Level::Warn || (self.0.0.diagnostics.debug_enabled() && metadata.level() <= log::Level::Info)
    }
    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut text = LimitedText(String::with_capacity(1024));
        write!(&mut text, "{}", record.args()).expect("bounded String formatter");
        self.0
            .0
            .diagnostics
            .record(record.level(), record.target(), &text.0);
        // The bounded RAM log is the runtime error sink. Do not duplicate every
        // warning into the boot supervisor's file or block an audio thread on I/O.
    }
    fn flush(&self) {}
}
pub fn install_logger(monitor: Monitor) -> AppResult<()> {
    log::set_boxed_logger(Box::new(Logger(monitor)))?;
    log::set_max_level(log::LevelFilter::Info);
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/monitor_logging.rs"]
mod tests;
