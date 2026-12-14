//! Serialize stream replacement, connection UI and HID handoff with frame admission.
use super::car_manager::CarManager;
use super::car_to_iphone::Event;
use crate::connection_ui::{DisplaySource, UiState, VideoSource};
use bytes::Bytes;
use catplay_carplay::carplay_rx::sink::AirPlayServerShared;
use openlife_md::{TouchPhase as Phase, VideoAdmission};
use std::{sync::atomic::Ordering, time::Instant};
impl CarManager {
    pub(super) fn phone_projection_active(&self) -> bool {
        let source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        source.phone_ready() && self.0.video_enabled.load(Ordering::Acquire)
    }
    pub(super) fn retire_phone_video(&self, source: &mut VideoSource) {
        self.0.idr_requested.store(false, Ordering::Release);
        self.0.sink.stream(false);
        if source.screen_open() {
            self.0.sink.stream(true);
        }
        self.0.input.retire();
        source.last_phone_idr = None;
    }
    pub fn phone_screen_started(&self, owner: u64, stream: u64) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        // 0x5e/cp2cl c7a26e2b9c6f639b28f460cd1c6271b549d1b6f5:
        // pump_video's ScreenActive stops guide production at TCP open (guide.rs,
        // sink.rs, carlife-md/outlet.rs). OpenLife drops queued UI on source changes.
        if source.receiver == Some(owner) && source.stream != Some(stream) {
            source.stream = Some(stream);
            self.retire_phone_video(&mut source);
        }
    }
    pub fn phone_screen_stopped(&self, owner: u64, stream: u64) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.receiver == Some(owner) && source.stream == Some(stream) {
            source.stream = None;
            self.retire_phone_video(&mut source);
        }
    }
    pub fn phone_video(&self, owner: u64, stream: u64, bytes: Bytes, timestamp_ms: u32, idr: bool) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.owner != Some(owner)
            || source.receiver != Some(owner)
            || source.stream != Some(stream)
            || !self.0.video_enabled.load(Ordering::Acquire)
        {
            return;
        }
        if !source.phone_ready() || self.0.idr_requested.load(Ordering::Acquire) {
            if !idr {
                self.0.idr_requested.store(true, Ordering::Release);
                return;
            }
        }
        if self.video(bytes, timestamp_ms, idr) {
            if idr {
                source.last_phone_idr = Some(Instant::now());
            }
            source.displaying = DisplaySource::Phone;
        }
    }
    pub(crate) fn request_idr(&self, shared: &AirPlayServerShared) {
        let source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if self.0.video_enabled.load(Ordering::Acquire)
            && source.screen_open()
            && source.owner.is_some()
            && source.receiver == source.owner
            && let Some(phone) = shared.borrow()
        {
            phone.request_keyframe();
        }
    }
    pub(super) fn ui_video(&self, bytes: Bytes, timestamp_ms: u32) {
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.screen_open() || !self.0.video_enabled.load(Ordering::Acquire) {
            return;
        }
        source.displaying = DisplaySource::Ui;
        self.video(bytes, timestamp_ms, true);
    }
    pub(super) fn ui_state(&self) -> UiState {
        let source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        if source.screen_open() {
            return UiState::Hidden;
        }
        if let Some(prompt) = self.0.pairing.prompt() {
            return UiState::Pairing {
                device: prompt.device,
                pin: prompt.pin,
            };
        }
        if source.owner.is_some() {
            return UiState::Connecting {
                device: "CarPlay".into(),
                ticks: 0,
            };
        }
        UiState::WaitingForConnection
    }
    pub(crate) fn route_input(&self, shared: &AirPlayServerShared, event: Event) {
        // Serialize selection and enqueue with screen teardown/owner changes.
        let mut source = self
            .0
            .video_source
            .lock()
            .expect("video source mutex poisoned");
        let visible = source.phone_ready() && self.0.video_enabled.load(Ordering::Acquire);
        if let Event::Touch(touch) = &event {
            if touch.iter().all(|point| point.phase == Phase::Down) {
                source.ui_touches = 0;
            }
            if !visible || source.ui_touches != 0 {
                source.ui_touches = touch
                    .iter()
                    .filter(|point| point.pressed())
                    .fold(0, |ids, point| ids | (1 << point.id));
                return;
            }
        }
        // The HU can pause its display while the steering-wheel keys
        // still control music or invoke Siri on the same phone.
        if source.phone_ready() {
            if let Some(phone) = shared.borrow() {
                self.0.input.push(phone, event);
            } else {
                self.0.input.retire();
                log::warn!("CarLife input has no active CarPlay session");
            }
        }
    }
    pub(super) fn video(&self, bytes: Bytes, timestamp_ms: u32, idr: bool) -> bool {
        let length = bytes.len();
        if self.0.sink.submit_video(bytes.to_vec(), idr) == VideoAdmission::Queued {
            if idr {
                self.0.idr_requested.store(false, Ordering::Release);
            }
            self.0.video_frames.fetch_add(1, Ordering::Relaxed);
            self.0
                .video_bytes
                .fetch_add(length as u64, Ordering::Relaxed);
            true
        } else {
            log::debug!("OpenLife video rejected bytes={length} timestamp_ms={timestamp_ms}");
            self.0.video_rejected.fetch_add(1, Ordering::Relaxed);
            self.0.idr_requested.store(true, Ordering::Release);
            false
        }
    }
}
