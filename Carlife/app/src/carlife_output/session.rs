//! One set of OpenLife ports per head unit connection.
use crate::config::{SiriReplyChannel, TelephonyMode};
use crate::{AppResult, diagnostics::capture::Capture, monitor::Monitor, proxy_rpc::car_manager::CarManager};
use catplay_carplay::carplay_rx::sink::AirPlayServerShared;
use openlife_md::{
    AssistantMode, CallMode, Command, PanelInput, Ports, SessionBehavior, SessionHandle, SessionState, Subscriptions,
    channels::ChannelEntry,
    link::{self, Delegate},
    machine::{Machine, ScreenOverride, Size},
    proto,
    session::run_transport,
    transport::Transport,
};
use openlife_profiles::ProfileBehavior;
use serde_json::json;
use std::sync::{Arc, atomic::Ordering};
use std::{future::Future, io, pin::Pin};

impl CarManager {
    // Snapshot at the first phone input. Saving a route never renegotiates the live call.
    pub(crate) fn call_mode(&self) -> Option<CallMode> {
        match *self.0.next_call.borrow() {
            TelephonyMode::Auto => None,
            TelephonyMode::DownlinkOnly => Some(CallMode::DownlinkOnly),
            TelephonyMode::DuplexCh3Ch5 => Some(CallMode::MediaMic),
            TelephonyMode::DuplexCh4Ch5 => Some(CallMode::TtsMic),
            TelephonyMode::DuplexCh5 => Some(CallMode::VrDuplex),
            TelephonyMode::Muted => Some(CallMode::Muted),
        }
    }
}

fn selected_route(selection: CallMode, overridden: bool) -> serde_json::Value {
    let mode = match selection {
        CallMode::DownlinkOnly => TelephonyMode::DownlinkOnly,
        CallMode::MediaMic => TelephonyMode::DuplexCh3Ch5,
        CallMode::TtsMic => TelephonyMode::DuplexCh4Ch5,
        CallMode::VrDuplex => TelephonyMode::DuplexCh5,
        CallMode::Muted => TelephonyMode::Muted,
    };
    json!({"mode":mode,"overridden":overridden})
}

#[derive(Clone)]
pub(crate) struct Host {
    pub link: CarManager,
    pub shared: AirPlayServerShared,
    pub monitor: Monitor,
}
impl Delegate for Host {
    fn mobile_identity(&self, machine: &Machine) -> proto::MobileIdentity {
        proto::MobileIdentity {
            device: proto::DeviceInfo {
                os: "Android".into(),
                brand: "lycarplay".into(),
                model: "CatPlay P2L".into(),
                release: "10".into(),
                sdk_int: 29,
                bt_address: machine.bt_address.clone(),
            },
            manufacturer: "lycarplay".into(),
            sdk: "29".into(),
            carlife_version: "2.0".into(),
            carlife_type: 1,
        }
    }
    fn behavior(&self) -> Box<dyn SessionBehavior> {
        let link = self.link.clone();
        Box::new(
            ProfileBehavior::new(Subscriptions {
                navigation: true,
                media: true,
            })
            .with_audio_config(move |audio| {
                audio.assistant = match link.config().siri_reply_channel {
                    SiriReplyChannel::Auto => audio.assistant,
                    SiriReplyChannel::Ch5 => AssistantMode::VrHalfDuplex,
                    SiriReplyChannel::Ch4 => AssistantMode::TtsHalfDuplex,
                    SiriReplyChannel::Ch5Duplex => AssistantMode::VrFullDuplex,
                };
                if let Some(mode) = link.admitted_call_mode() {
                    audio.call = mode;
                }
            }),
        )
    }
    fn assistant_changed(&self, state: Option<openlife_md::AssistantState>) {
        self.link.timeline("MD->app","assistant.changed",||json!({"state":state.map(|s|json!({"mode":format!("{:?}",s.mode),"microphone":s.microphone_active,"reply":s.reply_active}))}));
        if state.is_none() {
            self.link.assistant_released();
        }
    }
    fn state_changed(&self, state: SessionState) {
        let inner = &self.link.0;
        if inner
            .video_enabled
            .swap(state.video_active, Ordering::AcqRel)
            && !state.video_active
        {
            inner.input.retire();
        }
        self.link
            .audio_state(state.microphone_active, state.prompt_active);
    }
    fn call_changed(&self, selection: Option<CallMode>) {
        let diagnostic = self.link.probe_running();
        let overridden = self.link.call_changed(selection);
        if diagnostic {
            return;
        }
        self.monitor
            .diagnostics()
            .set_status("call", json!(selection.map(|mode| selected_route(mode, overridden))));
    }
    fn voice_released(&self) {
        self.link.voice_released();
    }
    fn event(&self, event: link::Event) {
        if let Some(active) = event.tbt_subscription() {
            self.link.0.tbt_subscribed.store(active, Ordering::Release);
        }
    }
    fn connected(&self, handle: SessionHandle) {
        *self.link.0.session.lock().expect("session mutex poisoned") = Some(handle);
        self.link.0.trace.reset_handshake();
    }
    fn session(&self, up: bool) {
        self.link
            .timeline("MD->app", "session.ready", || json!({"up":up}));
        if up {
            self.link.start_metadata();
            self.link.start_control(self.monitor.clone());
            self.link.0.ready.store(true, Ordering::Release);
        } else {
            self.monitor
                .diagnostics()
                .set_status("call", serde_json::Value::Null);
            self.link.reset_session();
        }
        self.link.arbiter().wake();
        self.monitor
            .emit(json!({"event":"carlife_session","up":up}));
    }
    fn screen_named(&self, width: u32, height: u32, fps: u32) {
        self.link.0.video_ready.store(true, Ordering::Release);
        self.link.arbiter().wake();
        self.monitor
            .emit(json!({"event":"carlife_video_ready","width":width,"height":height,"fps":fps}));
    }
    fn screen_chosen(&self) -> ScreenOverride {
        ScreenOverride {
            size: Some(Size {
                width: crate::WIDTH.into(),
                height: crate::HEIGHT.into(),
            }),
            fps: Some(self.link.config().playback.max_video_fps.into()),
        }
    }
    fn channel_entry(&self, _: Option<&str>) -> ChannelEntry {
        ChannelEntry::default()
    }
    fn channel_id(&self, channel: Option<&str>) {
        self.link
            .set_channel_assistant_mode(openlife_profiles::resolve(channel).audio.assistant);
        self.monitor
            .emit(json!({"event":"carlife_channel","channel":channel}));
    }
}
impl link::Voice for Host {
    fn mic(&self, pcm: &[u8]) {
        if let Err(error) = self.link.receive_microphone(pcm) {
            self.monitor.error("receive CarLife microphone PCM", &error);
        }
    }
}
impl link::Location for Host {
    fn fix(&self, _: &str) {}
}
impl link::Input for Host {
    fn panel_input(&self, input: PanelInput) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>> {
        use crate::proxy_rpc::car_to_iphone::Event;
        let event = match input {
            PanelInput::Touch(touch) => Event::Touch(touch.contacts().to_vec()),
            PanelInput::VoiceKey(active) => Event::VoiceKey { active },
            PanelInput::Command(code) => Event::Key { code },
        };
        match &event {
            Event::VoiceKey { active } => self
                .link
                .timeline("HU->app", "voice.button", || json!({"active":active})),
            Event::Key { code: Command::Siri } => self
                .link
                .timeline("HU->app", "voice.button", || json!({"command":"Siri"})),
            _ => {}
        }
        self.link.route_input(&self.shared, event);
        Box::pin(std::future::ready(Ok(())))
    }
    fn music_source(&self, active: bool) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>> {
        self.link
            .timeline("HU->app", "music.source", || json!({"active": active}));
        self.link
            .route_input(&self.shared, crate::proxy_rpc::car_to_iphone::Event::MusicSource { active });
        Box::pin(std::future::ready(Ok(())))
    }
    fn press(&self, command: Command) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + '_>> {
        if command == Command::KeyFrame {
            self.link.request_idr(&self.shared);
        }
        Box::pin(std::future::ready(Ok(())))
    }
}
impl Host {
    pub(crate) async fn run_transport(&self, inner: impl Transport) -> AppResult<()> {
        self.link
            .bind_diagnostics(self.monitor.diagnostics().clone());
        let diagnostics = self.monitor.diagnostics();
        diagnostics.timeline_session(true);
        struct Boundary<'a>(&'a crate::diagnostics::Diagnostics);
        impl Drop for Boundary<'_> {
            fn drop(&mut self) {
                self.0.timeline_session(false);
            }
        }
        let _boundary = Boundary(diagnostics);
        let transport = self.link.0.trace.wrap(
            inner,
            self.link.trace_mode(),
            Capture {
                link: self.link.clone(),
                monitor: self.monitor.clone(),
            },
        );
        let ports = Ports {
            input: Arc::new(self.clone()),
            delegate: self,
            home: Default::default(),
            outlet: self.link.0.outlet.clone(),
            report: Arc::new(openlife_md::report::Report::new()),
            location: Arc::new(self.clone()),
            voice: Arc::new(self.clone()),
        };
        let machine = Machine {
            screen: self.screen_chosen(),
            ..Default::default()
        };
        run_transport(transport, &machine, None, &ports).await?;
        Ok(())
    }
}
