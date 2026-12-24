//! DiPlay bf1238e AirPlayHid's two-contact descriptor/report layout.
use openlife_md::{Command as PanelCommand, Contact, TouchPhase as Phase};
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    Touch(Vec<Contact>),
    VoiceKey { active: bool },
    Key { code: PanelCommand },
    MusicSource { active: bool },
}
use crate::{AppResult, HEIGHT, TOUCH_UUID, WIDTH, monitor::Monitor};
use catplay_carplay::{
    carplay_rx::AirPlayReceiverHandleRef,
    msg::{Command, CommandHidSendReport, CommandRequestSiri, HidDevice, SiriAction},
    rtsp_frame::HttpStatus,
};
use catplay_hid::{KnobReport, MediaButton, MediaButtonsReport};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, watch};

const MEDIA_UUID: &str = "fa95ea30-f134-4f39-a9dd-ec9a3c496ac3";
const KNOB_UUID: &str = "fa95ea30-f134-4f39-a9dd-ec9a3c496ac4";

pub fn devices() -> Vec<HidDevice> {
    vec![
        touch_device(),
        HidDevice {
            display_uuid: crate::DISPLAY_UUID.into(),
            uuid: MEDIA_UUID.into(),
            name: "CatPlay P2L media keys".into(),
            hid_descriptor: MediaButtonsReport::descriptor().to_vec().into(),
            ..Default::default()
        },
        HidDevice {
            display_uuid: crate::DISPLAY_UUID.into(),
            uuid: KNOB_UUID.into(),
            name: "CatPlay P2L controller".into(),
            hid_descriptor: KnobReport::descriptor().to_vec().into(),
            ..Default::default()
        },
    ]
}

/// Carlife_on_box d9397d90 tools/boot_native/md/src/org/carlife/hulab/
/// NativeSessionProtocol.java::androidKeyCode; reports use CatPlay's original
/// carplay/catplay_hid/src/{media_buttons,knob}.rs descriptors and serializers.
fn key_report(code: PanelCommand) -> Option<(&'static str, Vec<u8>)> {
    let media = match code {
        PanelCommand::Prev => Some(MediaButton::PrevTrack),
        PanelCommand::Next => Some(MediaButton::NextTrack),
        PanelCommand::Play => Some(MediaButton::Play),
        PanelCommand::Pause => Some(MediaButton::Pause),
        PanelCommand::PlayPause => Some(MediaButton::PlayPause),
        _ => None,
    };
    if let Some(button) = media {
        return Some((MEDIA_UUID, MediaButtonsReport::new(button).to_bytes().to_vec()));
    }
    let report = match code {
        PanelCommand::Home => KnobReport::new(false, true, false, 0, 0, 0),
        PanelCommand::Back => KnobReport::new(false, false, true, 0, 0, 0),
        PanelCommand::Select => KnobReport::new(true, false, false, 0, 0, 0),
        PanelCommand::Left => KnobReport::new(false, false, false, -1, 0, 0),
        PanelCommand::Right => KnobReport::new(false, false, false, 1, 0, 0),
        PanelCommand::Up => KnobReport::new(false, false, false, 0, -1, 0),
        PanelCommand::Down => KnobReport::new(false, false, false, 0, 1, 0),
        PanelCommand::Wheel(ticks) => KnobReport::new(false, false, false, 0, 0, ticks),
        _ => return None,
    };
    Some((KNOB_UUID, report.to_bytes().to_vec()))
}

pub fn touch_device() -> HidDevice {
    let mut descriptor = vec![0x05, 0x0d, 0x09, 0x04, 0xa1, 0x01];
    for _ in 0..2 {
        descriptor.extend_from_slice(&[
            0x05,
            0x0d,
            0x09,
            0x22,
            0xa1,
            0x02,
            0x09,
            0x38,
            0x75,
            0x08,
            0x95,
            0x01,
            0x81,
            0x02,
            0x15,
            0x00,
            0x25,
            0x01,
            0x09,
            0x33,
            0x75,
            0x01,
            0x95,
            0x01,
            0x81,
            0x02,
            0x95,
            0x07,
            0x81,
            0x03,
            0x05,
            0x01,
            0x26,
            ((WIDTH - 1) & 255) as u8,
            ((WIDTH - 1) >> 8) as u8,
            0x09,
            0x30,
            0x75,
            0x10,
            0x95,
            0x01,
            0x81,
            0x02,
            0x26,
            ((HEIGHT - 1) & 255) as u8,
            ((HEIGHT - 1) >> 8) as u8,
            0x09,
            0x31,
            0x81,
            0x02,
            0xc0,
        ]);
    }
    descriptor.push(0xc0);
    HidDevice {
        display_uuid: crate::DISPLAY_UUID.into(),
        uuid: TOUCH_UUID.into(),
        name: "CatPlay P2L touchscreen".into(),
        hid_descriptor: descriptor.into(),
        ..Default::default()
    }
}
pub fn touch_report(event: &[Contact]) -> [u8; 12] {
    let mut report = [0u8; 12];
    report[6] = 1;
    for contact in event.iter().filter(|c| c.id < 2) {
        let at = usize::from(contact.id) * 6;
        report[at + 1] = u8::from(contact.pressed());
        report[at + 2..at + 4].copy_from_slice(&contact.x.min(WIDTH - 1).to_le_bytes());
        report[at + 4..at + 6].copy_from_slice(&contact.y.min(HEIGHT - 1).to_le_bytes());
    }
    report
}

const CAPACITY: usize = 32;

fn move_ids(event: &Event) -> Option<u32> {
    let Event::Touch(touch) = event else { return None };
    touch
        .iter()
        .try_fold(0, |ids, point| (point.phase == Phase::Move).then_some(ids | (1 << point.id)))
}

#[derive(Default)]
struct Pending {
    events: VecDeque<Event>,
    touching: bool,
    cancel_touch: bool,
}

impl Pending {
    fn push(&mut self, event: Event) {
        // A new queue can start only from an independent press. A mixed
        // MOVE/DOWN is another finger of the same physical gesture.
        let (starts, held) = match &event {
            Event::Touch(touch) => (touch.iter().all(|point| point.phase == Phase::Down), self.touching),
            // A Siri press already schedules its own release for press-only panels.
            Event::VoiceKey { active: false } => return,
            Event::VoiceKey { active: true } => (true, false),
            Event::Key { .. } | Event::MusicSource { .. } => (true, false),
        };
        if !starts && !held {
            return;
        }
        if let Some(ids) = move_ids(&event) {
            if self.events.back().and_then(move_ids) == Some(ids) {
                self.events.pop_back();
            } else if self.events.len() == CAPACITY {
                log::warn!("CarLife HID queue full, discarded one MOVE");
                return;
            }
        }
        if self.events.len() == CAPACITY {
            if let Some(index) = self.events.iter().position(|e| move_ids(e).is_some()) {
                self.events.remove(index);
                log::warn!("CarLife HID queue full, evicted one MOVE for an edge");
            } else {
                // No disposable positions left. Abandon complete unsent key
                // pairs and cancel whatever the worker actually sent first.
                log::warn!("CarLife HID queue full, cancelling gesture and discarding {CAPACITY} pending events");
                self.events.clear();
                self.touching = false;
                self.cancel_touch = true;
                if !starts {
                    return;
                }
            }
        }
        match &event {
            Event::Touch(touch) => self.touching = touch.iter().any(|point| point.pressed()),
            _ => {}
        }
        self.events.push_back(event);
    }
}

struct PhoneInput {
    phone: AirPlayReceiverHandleRef,
    pending: Mutex<Pending>,
    ready: Notify,
}

/// One queue per displayed phone screen. Replacing the queue also interrupts
/// the worker's RTSP wait, even when no further HU input arrives.
pub(crate) struct Input {
    current: watch::Sender<Option<Arc<PhoneInput>>>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            current: watch::channel(None).0,
        }
    }
}

impl Input {
    pub(crate) fn retire(&self) {
        self.current.send_replace(None);
    }

    pub(crate) fn push(&self, phone: AirPlayReceiverHandleRef, event: Event) {
        self.current.send_if_modified(|current| {
            let changed = current
                .as_ref()
                .is_none_or(|queue| !Arc::ptr_eq(&queue.phone, &phone));
            if changed {
                *current = Some(Arc::new(PhoneInput {
                    phone,
                    pending: Mutex::default(),
                    ready: Notify::new(),
                }));
            }
            let queue = current.as_ref().expect("assigned input queue");
            queue
                .pending
                .lock()
                .expect("HID queue poisoned")
                .push(event);
            queue.ready.notify_one();
            changed
        });
    }

    pub(crate) fn spawn(&self, monitor: Monitor) -> tokio::task::JoinHandle<AppResult<()>> {
        let mut current = self.current.subscribe();
        tokio::spawn(async move {
            loop {
                let queue = current.borrow_and_update().clone();
                if let Some(queue) = queue {
                    let mut worker = Worker {
                        monitor: &monitor,
                        phone: &queue.phone,
                        touch_up: None,
                        key_up: None,
                    };
                    loop {
                        tokio::select! {
                            biased;
                            changed = current.changed() => { changed?; break; }
                            () = worker.step(&queue, &monitor) => {}
                        }
                    }
                } else {
                    current.changed().await?;
                }
            }
        })
    }
}

fn hid(uuid: &str, report: Vec<u8>, timestamp: Option<u64>) -> Command {
    Command::HidSendReport(CommandHidSendReport {
        uuid: uuid.into(),
        hid_report: report.into(),
        timestamp,
    })
}

fn siri(siri_action: SiriAction) -> Command {
    Command::RequestSiri(CommandRequestSiri { siri_action })
}

struct Worker<'a> {
    monitor: &'a Monitor,
    phone: &'a AirPlayReceiverHandleRef,
    touch_up: Option<Command>,
    key_up: Option<Command>,
}

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        // Never wait for the retiring phone or send its releases to a new one.
        for up in self.key_up.take().into_iter().chain(self.touch_up.take()) {
            let siri = matches!(&up, Command::RequestSiri(_));
            self.phone.send_command_and_forget(up);
            if siri {
                self.monitor.diagnostics().timeline(
                    "app->phone",
                    "RequestSiri",
                    || serde_json::json!({"action":"ButtonUp","stage":"fire_and_forget","reason":"worker_retired"}),
                );
            }
        }
    }
}

impl Worker<'_> {
    async fn send(&self, command: Command) -> AppResult<()> {
        let response = tokio::time::timeout(Duration::from_secs(3), self.phone.send_command(command)?).await??;
        if response.status != HttpStatus::Ok {
            return Err(format!("iPhone input returned {:?}", response.status).into());
        }
        Ok(())
    }

    async fn key(&mut self, down: Command, up: Command, delay: Duration, monitor: &Monitor) -> AppResult<()> {
        let request = matches!(&down, Command::RequestSiri(_));
        let trace = |action: &str, stage: &str| {
            if request {
                monitor
                    .diagnostics()
                    .timeline("app->phone", "RequestSiri", || serde_json::json!({"action":action,"stage":stage}));
            }
        };
        self.key_up = Some(up);
        trace("ButtonDown", "attempt");
        let result = self.send(down).await;
        trace("ButtonDown", if result.is_ok() { "response_ok" } else { "failed" });
        match result {
            Ok(()) if !delay.is_zero() => tokio::time::sleep(delay).await,
            Ok(()) => {}
            Err(error) => monitor.error("send CarLife key down to iPhone", &error),
        }
        // The phone may have received DOWN even if its response timed out.
        let up = self.key_up.take().expect("paired key release");
        trace("ButtonUp", "attempt");
        let result = self.send(up).await;
        trace("ButtonUp", if result.is_ok() { "response_ok" } else { "failed" });
        result
    }

    async fn music_source(&mut self, active: bool, monitor: &Monitor) -> AppResult<()> {
        use catplay_carplay::modes::{ResourceConstraint, ResourceTransferPriority};
        if !active {
            let result = self
                .phone
                .take_audio(
                    ResourceTransferPriority::UserInitiated,
                    ResourceConstraint::UserInitiated,
                    ResourceConstraint::UserInitiated,
                )
                .await;
            monitor.diagnostics().timeline("app->phone", "music_source.mode", || {
                serde_json::json!({"active":false,"step":"take_audio","ok":result.is_ok(),"error":result.as_ref().err().map(|e| format!("{e:?}"))})
            });
            return result.map(|_| ()).map_err(|e| format!("TakeMainAudio(music_source=false) 失败: {e:?}").into());
        }
        let untake = self.phone.untake_audio().await;
        monitor.diagnostics().timeline("app->phone", "music_source.mode", || {
            serde_json::json!({"active":true,"step":"untake_audio","ok":untake.is_ok(),"error":untake.as_ref().err().map(|e| format!("{e:?}"))})
        });
        if let Err(error) = &untake {
            monitor.error("untake MainAudio on music_source=true", error);
        }
        if let Some((uuid, report)) = key_report(PanelCommand::Play) {
            let up = hid(uuid, vec![0; report.len()], None);
            self.key(hid(uuid, report, None), up, Duration::ZERO, monitor)
                .await?;
        }
        untake.map(|_| ()).map_err(|e| format!("UntakeMainAudio(music_source=true) 失败: {e:?}").into())
    }

    async fn step(&mut self, queue: &PhoneInput, monitor: &Monitor) {
        let (cancel, event) = {
            let mut pending = queue.pending.lock().expect("HID queue poisoned");
            if std::mem::take(&mut pending.cancel_touch)
                && let Some(up) = self.touch_up.take()
            {
                (Some(up), None)
            } else {
                (None, pending.events.pop_front())
            }
        };
        if let Some(up) = cancel {
            if let Err(error) = self.send(up).await {
                monitor.error("cancel CarLife touch after HID congestion", &error);
            }
            return;
        }
        let Some(event) = event else {
            queue.ready.notified().await;
            return;
        };
        if monitor.diagnostics().debug_enabled() {
            match &event {
                Event::Key { code: PanelCommand::Siri } => monitor
                    .diagnostics()
                    .set_status("hid", serde_json::json!({"voice_active":true})),
                Event::Key { code } => monitor
                    .diagnostics()
                    .set_status("hid", serde_json::json!({"command":format!("{code:?}")})),
                Event::VoiceKey { active } => monitor
                    .diagnostics()
                    .set_status("hid", serde_json::json!({"voice_active": active})),
                Event::Touch(points) => {
                    let contacts = points
                        .iter()
                        .map(|c| serde_json::json!({"id":c.id,"x":c.x,"y":c.y,"down":c.pressed()}))
                        .collect::<Vec<_>>();
                    monitor
                        .diagnostics()
                        .set_status("hid", serde_json::json!({"contacts":contacts}));
                }
                Event::MusicSource { active } => monitor
                    .diagnostics()
                    .set_status("hid", serde_json::json!({"music_source": active})),
            }
        }
        let result = match event {
            Event::Touch(touch) => {
                let report = touch_report(&touch);
                self.touch_up = (report[1] != 0 || report[7] != 0).then(|| {
                    let mut released = report;
                    released[1] = 0;
                    released[7] = 0;
                    hid(TOUCH_UUID, released.to_vec(), None)
                });
                let timestamp = self
                    .phone
                    .media_clock()
                    .encode_remote(Instant::now())
                    .map(|n| n.0);
                self.send(hid(TOUCH_UUID, report.to_vec(), timestamp)).await
            }
            Event::VoiceKey { .. } | Event::Key { code: PanelCommand::Siri } => {
                self.key(
                    siri(SiriAction::ButtonDown),
                    siri(SiriAction::ButtonUp),
                    Duration::from_millis(80),
                    monitor,
                )
                .await
            }
            Event::Key { code } => {
                if let Some((uuid, report)) = key_report(code) {
                    let up = hid(uuid, vec![0; report.len()], None);
                    self.key(hid(uuid, report, None), up, Duration::ZERO, monitor)
                        .await
                } else {
                    monitor.emit(serde_json::json!({"event":"unsupported_carlife_key","command":format!("{code:?}")}));
                    Ok(())
                }
            }
            Event::MusicSource { active } => self.music_source(active, monitor).await,
        };
        if let Err(error) = result {
            monitor.error("forward CarLife input to iPhone", &error);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/carlife_keys.rs"]
mod tests;
