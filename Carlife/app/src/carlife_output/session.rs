//! One set of OpenLife ports per head unit connection.
use crate::{AppResult, diagnostics::capture::Observed, monitor::Monitor, proxy_rpc::car_manager::CarManager};
use catplay_carplay::carplay_rx::sink::AirPlayServerShared;
use openlife_md::{
    Command, PanelInput, Ports, SessionBehavior, SessionHandle, SessionState, Subscriptions,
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
        Box::new(ProfileBehavior::new(Subscriptions {
            navigation: true,
            media: true,
        }))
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
    fn voice_released(&self) {
        self.link.voice_released();
    }
    fn event(&self, event: link::Event) {
        self.link.observe_event(event, &self.monitor);
    }
    fn connected(&self, handle: SessionHandle) {
        *self.link.0.session.lock().expect("session mutex poisoned") = Some(handle);
        self.link.0.handshake.reset();
    }
    fn session(&self, up: bool) {
        self.link.0.ready.store(up, Ordering::Release);
        self.link.arbiter().wake();
        if up {
            self.link.restore_metadata();
        }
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
        self.link.route_input(&self.shared, event);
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
        let transport = Observed {
            inner,
            link: self.link.clone(),
            monitor: self.monitor.clone(),
            seen: 0,
        };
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
