//! Bridge OpenLife observations to the existing in-memory Web diagnostics.
use crate::{config::CarLifeTransport, monitor::Monitor, proxy_rpc::car_manager::CarManager};
use openlife_trace::{AudioPath, Mode, Observer};
use serde_json::Value;

impl CarManager {
    pub(crate) fn trace_mode(&self) -> Mode {
        match self.config().carlife_transport {
            CarLifeTransport::Usb => Mode::Usb,
            CarLifeTransport::TcpListen => Mode::Tcp,
        }
    }
}

pub(crate) struct Capture {
    pub(crate) link: CarManager,
    pub(crate) monitor: Monitor,
}

fn path(value: AudioPath) -> super::AudioPath {
    match value {
        AudioPath::Tts => super::AudioPath::Tts,
        AudioPath::Vr => super::AudioPath::Vr,
        AudioPath::Mic => super::AudioPath::Mic,
    }
}

impl Observer for Capture {
    fn timeline_enabled(&self) -> bool {
        self.monitor.diagnostics().timeline_enabled()
    }
    fn debug_enabled(&self) -> bool {
        self.monitor.diagnostics().debug_enabled()
    }
    fn log(&self, line: &str) {
        self.monitor
            .diagnostics()
            .record(log::Level::Info, "openlife_trace", line);
    }
    fn timeline(&self, direction: &'static str, event: &'static str, fields: Value) {
        self.monitor
            .diagnostics()
            .timeline(direction, event, || fields);
    }
    fn audio_packet(&self, audio: AudioPath, pts_ms: u32, bytes: usize, stage: &'static str) {
        self.monitor
            .diagnostics()
            .audio_packet(path(audio), pts_ms, bytes, stage);
    }
    fn audio_boundary(&self, audio: AudioPath, reason: &'static str) {
        self.monitor
            .diagnostics()
            .audio_boundary(path(audio), reason);
    }
    fn control(&self, direction: &'static str, id: u32, payload: &[u8]) {
        self.monitor.diagnostics().control(direction, id, payload);
    }
    fn touch(&self, id: u32, payload: &[u8], parsed: Value) {
        self.monitor.diagnostics().touch(id, payload, parsed);
    }
    fn probe_running(&self) -> bool {
        self.link.probe_running()
    }
    fn probe_matches(&self, timestamp_ms: u32, pcm: &[u8]) -> Option<String> {
        self.link.probe_matches(timestamp_ms, pcm)
    }
    fn probe_written(&self, probe_id: &str) {
        self.link.probe_written(probe_id);
    }
    fn probe_pcm(&self, pcm: &[u8]) {
        self.link.probe_pcm(pcm);
    }
}
