use std::{str::FromStr, sync::Arc, time::Duration};

use async_trait::async_trait;
use catplay_carplay::{
    audio::{AudioPlayerBox, AudioRecorderBox, AudioStreamBasicDescription},
    carplay_rx::{AirPlayReceiverHandleRef, AirPlayReceiverSink},
    common::{AirPlayBonjourEntry, AirPlayFeature},
    modes::{AirPlayModeState, AppState, AppStateEnum, ChangeModes, EntityEnum, ResourceConstraint, ResourceTransferPriority, SpeechMode},
    msg::{
        AudioFormat, AudioFormatStruct, AudioLatency, AudioType, ControllerFeature, Display, DisplayFeature, ExtendedFeature,
        InfoMessageResponse, PrimaryInputDevice, StreamType,
    },
    rtsp_frame::{RtspError, RtspResult},
    screen::rx::ScreenReceiverSinkBox,
};
use catplay_iap2_client::CsmSessionBox;
use catplay_util::{AsyncShutdown, EventReconciler, EventSleeper};
use serde_json::json;

use super::tx_adapter::{Control, TxAdapter, TxAdapterOp};
use crate::{
    DISPLAY_UUID, HEIGHT, WIDTH,
    audio::{Role, audio_proxy::format_json},
    config::{Config, PlaybackConfig},
    monitor::Monitor,
};

pub struct Receiver {
    tx: TxAdapter,
    monitor: Monitor,
    session: Option<AirPlayReceiverHandleRef>,
    config: Arc<Config>,
    mfi: catplay_mfi::MfiDeficeRef,
    bt_adapter: Option<String>,
}

impl Receiver {
    pub fn new(monitor: Monitor, mfi: catplay_mfi::MfiDeficeRef, config: Arc<Config>, control: Option<Control>) -> Self {
        let session_id = monitor.audio_id();
        Self {
            tx: TxAdapter::new(session_id, control),
            monitor,
            mfi,
            config,
            session: None,
            bt_adapter: None,
        }
    }

    pub fn with_bt_adapter(mut self, adapter: impl Into<String>) -> Self {
        self.bt_adapter = Some(adapter.into());
        self
    }

    async fn resolve_local_bt_mac(&self) -> Option<String> {
        let adapter = self.bt_adapter.as_deref()?;
        let manager = catplay_bt::BluezManager::new();
        match tokio::time::timeout(Duration::from_millis(500), manager.get_address(adapter)).await {
            Ok(Ok(raw)) => match normalize_bt_mac(&raw) {
                Ok(mac) => Some(mac),
                Err(error) => {
                    self.monitor.error(
                        &format!("validate local Bluetooth adapter {adapter} address for CarPlay /info"),
                        &error,
                    );
                    None
                }
            },
            Ok(Err(error)) => {
                self.monitor.error(
                    &format!("read local Bluetooth adapter {adapter} address for CarPlay /info"),
                    &error,
                );
                None
            }
            Err(error) => {
                self.monitor.error(
                    &format!("read local Bluetooth adapter {adapter} address for CarPlay /info (timed out)"),
                    &error,
                );
                None
            }
        }
    }
}

fn normalize_bt_mac(raw: &str) -> Result<String, String> {
    let mac = macaddr::MacAddr6::from_str(raw.trim()).map_err(|err| format!("invalid MAC {raw:?}: {err}"))?;
    if mac.is_nil() {
        return Err(format!("nil MAC {raw:?}"));
    }
    Ok(mac.to_string().to_uppercase())
}

pub fn diplay_features() -> AirPlayFeature {
    AirPlayFeature::from_bits_retain(0x615653aee2)
}

pub fn configure_info(info: &mut InfoMessageResponse, c: &Config, local_bt_mac: Option<&str>) {
    info.features = diplay_features();
    info.keep_alive_low_power = false;
    info.keep_alive_send_stats_as_body = false;
    info.extended_features = vec![ExtendedFeature::VocoderInfo, ExtendedFeature::EnhancedRequestCarUI];
    info.manufacturer = "lycarplay".into();
    info.model = "CatPlay P2L".into();
    info.protocol_version = Some("1.1".into());
    info.bluetooth_ids = if !c.oem_bt_mac.is_empty() {
        vec![c.oem_bt_mac.to_uppercase()]
    } else if let Some(mac) = local_bt_mac.filter(|m| !m.is_empty()) {
        vec![mac.to_uppercase()]
    } else {
        vec![]
    };
    info.displays = vec![Display {
        uuid: DISPLAY_UUID.into(),
        width_pixels: WIDTH.into(),
        height_pixels: HEIGHT.into(),
        width_physical: 203,
        height_physical: 114,
        max_fps: Some(c.playback.max_video_fps),
        features: DisplayFeature::HIGHFI_TOUCH,
        primary_input_device: Some(PrimaryInputDevice::TouchScreen),
        ..Default::default()
    }];
    info.hid_devices = crate::proxy_rpc::car_to_iphone::devices();
    // DiPlay bf1238e AirPlayInfoPlist.audioFormats: 48 kHz, microphone and Opus enabled.
    // The user requested this comparison with DiPlay's telephony route restored.
    let pcm = AudioFormat::from_bits_retain(0xc3fc);
    let mono = AudioFormat::from_bits_retain(0x4154);
    let opus = AudioFormat::from_bits_retain(0x70000000);
    let entry = |stream_type, audio_type, output, input| AudioFormatStruct {
        stream_type,
        audio_type: Some(audio_type),
        audio_output_formats: Some(output),
        audio_input_formats: input,
    };
    info.audio_formats = vec![
        entry(StreamType::MainAudio, AudioType::Compatibility, pcm, Some(mono)),
        entry(StreamType::AltAudio, AudioType::Compatibility, pcm, None),
        entry(StreamType::MainAudio, AudioType::Default, pcm | opus, Some(mono | opus)),
        entry(StreamType::MainAudio, AudioType::Alert, pcm | opus, None),
        entry(StreamType::MainAudio, AudioType::Media, pcm, None),
        entry(StreamType::MainAudio, AudioType::Telephony, mono | opus, Some(mono | opus)),
        entry(StreamType::MainAudio, AudioType::SpeechRecognition, mono | opus, Some(mono | opus)),
        entry(StreamType::AltAudio, AudioType::Default, pcm | opus, None),
        entry(StreamType::MainHighAudio, AudioType::Media, AudioFormat::AAC_LC_48000_STEREO, None),
    ];
    info.audio_latencies = [
        (StreamType::MainAudio, None),
        (StreamType::MainAudio, Some(AudioType::Default)),
        (StreamType::MainAudio, Some(AudioType::Media)),
        (StreamType::MainAudio, Some(AudioType::Telephony)),
        (StreamType::MainAudio, Some(AudioType::SpeechRecognition)),
        (StreamType::MainAudio, Some(AudioType::Alert)),
        (StreamType::AltAudio, None),
        (StreamType::AltAudio, Some(AudioType::Default)),
        (StreamType::MainHighAudio, Some(AudioType::Default)),
    ]
    .into_iter()
    .map(|(stream_type, audio_type)| {
        let latency = if stream_type == StreamType::AltAudio {
            c.audio_latencies_ms.nav
        } else {
            match audio_type {
                Some(AudioType::Telephony) => c.audio_latencies_ms.telephony,
                Some(AudioType::SpeechRecognition) => c.audio_latencies_ms.speech_recognition,
                Some(AudioType::Alert) => c.audio_latencies_ms.alert,
                _ => c.audio_latencies_ms.media,
            }
        };
        AudioLatency {
            stream_type: Some(stream_type),
            audio_type,
            input_latency_micros: Some(latency.input_micros().into()),
            output_latency_micros: Some(
                if stream_type == StreamType::MainHighAudio || audio_type == Some(AudioType::Media) {
                    u64::from(latency.output.max(c.playback.media_start_ms)) * 1000
                } else {
                    latency.output_micros()
                }
                .into(),
            ),
            ..Default::default()
        }
    })
    .collect();
}

#[async_trait]
impl AirPlayReceiverSink for Receiver {
    fn configure_bonjour(&self, entry: &mut AirPlayBonjourEntry) {
        entry.features = diplay_features();
        entry.protovers = "1.1".into();
        entry.model = "CatPlay P2L".into();
    }

    fn audio_startup_latency(&self, stream: StreamType, audio: AudioType, duplex: bool, _peer_latency: Duration) -> Duration {
        startup_latency(&self.config.playback, role(stream, audio, duplex))
    }

    fn init_modes(&mut self) -> ChangeModes {
        // Match DiPlay AirPlayInfoPlist.modes(), including unborrow and no permanent-entity override.
        let mut modes = ChangeModes::initial();
        modes.initial_permanent_entity.clear();
        modes.reason_str.clear();
        modes.app_states = vec![
            AppState::new(AppStateEnum::PhoneCall, false),
            AppState::speech(SpeechMode::None),
            AppState::new(AppStateEnum::TurnByTurn, false),
        ];
        for resource in &mut modes.resources {
            resource.unborrow_constraint = Some(ResourceConstraint::Anytime);
        }
        modes
    }

    fn init(&mut self, session: AirPlayReceiverHandleRef) -> RtspResult<()> {
        self.tx.init(&session)?;
        self.monitor
            .emit(json!({"event":"receiver_init", "iface":session.iface(), "wireless":session.is_wireless()}));
        self.session = Some(session);
        Ok(())
    }

    async fn on_info(&mut self, info: &mut InfoMessageResponse) {
        let local_bt_mac = if self.config.oem_bt_mac.is_empty() {
            self.resolve_local_bt_mac().await
        } else {
            None
        };
        configure_info(info, &self.config, local_bt_mac.as_deref());
        self.monitor
            .emit(json!({"event":"advertised_info", "source":"local_configuration_not_negotiation",
            "display":{"width":WIDTH,"height":HEIGHT,"max_fps":self.config.playback.max_video_fps},
            "audio_formats":format!("{:?}",info.audio_formats),
            "telephony":true,"startup_telephony_mode":self.config.telephony_mode,"nav_alt_audio":true,"siri_speech_duplex":true}));
    }

    async fn negotiate_features(&mut self, offered: &[ControllerFeature]) -> Vec<ControllerFeature> {
        let enabled: Vec<_> = offered
            .iter()
            .filter(|feature| **feature == ControllerFeature::IApChannel)
            .cloned()
            .collect();
        self.monitor
            .emit(json!({"event":"controller_features", "offered":format!("{offered:?}"), "enabled":format!("{enabled:?}")}));
        enabled
    }

    async fn open_screen(&mut self, latency: Duration) -> RtspResult<ScreenReceiverSinkBox> {
        self.monitor
            .emit(json!({"event":"screen_open", "latency_ms":latency.as_millis() as u64}));
        self.tx.open(TxAdapterOp::Screen).await
    }

    async fn open_audio(
        &mut self,
        latency: Duration,
        stream_type: StreamType,
        audio_type: AudioType,
        audio_format: AudioFormat,
        pcm_format: AudioStreamBasicDescription,
        duplex: bool,
    ) -> RtspResult<AudioPlayerBox<i16>> {
        let id = self.monitor.audio_id();
        let role = role(stream_type, audio_type, duplex);
        self.tx.microphone_format = duplex.then_some((id, role, audio_format));
        self.monitor
            .emit(json!({"event":"negotiated_audio", "audio_id":id,
            "source":"AirPlayReceiverSink.open_audio", "direction":"iphone_to_hu",
            "role":role, "stream_type":format!("{stream_type:?}"),
            "audio_type":format!("{audio_type:?}"), "wire_format":audio_format.debug_label(),
            "wire_asbd":audio_format.as_asbd().map(format_json), "pcm":format_json(pcm_format),
            "duplex_requested":duplex,"latency_ms":latency.as_millis() as u64,
            "rtp_packet_frames":null,"rtp_packet_bytes":null,
            "packet_length_note":"RTP spf is not currently reported; decoded PCM block lengths are observed separately"}));
        self.tx
            .open(|reply| TxAdapterOp::Audio {
                id,
                role,
                pcm: pcm_format,
                duplex,
                reply,
            })
            .await
    }

    async fn open_microphone(
        &mut self,
        stream_type: StreamType,
        audio_type: AudioType,
        pcm_format: AudioStreamBasicDescription,
    ) -> RtspResult<AudioRecorderBox<i16>> {
        let (id, role, audio_format) = self
            .tx
            .microphone_format
            .take()
            .expect("open_audio precedes its duplex microphone");
        self.monitor
            .emit(json!({"event":"negotiated_microphone", "audio_id":id,
            "source":"AirPlayReceiverSink.open_microphone", "direction":"hu_to_iphone",
            "role":role, "stream_type":format!("{stream_type:?}"),
            "audio_type":format!("{audio_type:?}"), "pcm":format_json(pcm_format),
            "data_source":"CarLife_Ch5_16k_mono_or_silence_on_underflow", "wire_format":audio_format.debug_label(),
            "wire_asbd":audio_format.as_asbd().map(format_json),
            "wire_format_source":"same duplex SETUP passed to preceding open_audio callback",
            "delivery_confirmed":false}));
        let session = self
            .session
            .as_ref()
            .expect("init precedes microphone")
            .clone();
        self.tx
            .open(|reply| TxAdapterOp::Microphone { id, role, session, reply })
            .await
    }
    async fn on_initial_setup(&mut self) -> RtspResult<()> {
        self.tx.change(TxAdapterOp::Setup).await
    }
    async fn on_record(&mut self) -> RtspResult<()> {
        self.tx.change(TxAdapterOp::Record).await?;
        self.monitor
            .emit(json!({"event":"record_requested_by_phone"}));
        Ok(())
    }

    async fn on_modes(&mut self, modes: &AirPlayModeState) {
        if let Err(error) = self
            .tx
            .change(TxAdapterOp::Modes {
                speech: modes.speech,
                phone_call: modes.phone_call != EntityEnum::None,
            })
            .await
        {
            self.monitor.error("forward phone modes", &error);
        }
        self.monitor
            .emit(json!({"event":"modes", "value":format!("{modes:?}")}));
    }

    async fn open_iap2(&mut self) -> Option<CsmSessionBox> {
        self.monitor
            .emit(json!({"event":"iap2_open","source":"official AirPlay iAP2/RCS","navigation_received":false}));
        match self
            .tx
            .open(|reply| TxAdapterOp::Iap2(self.mfi.clone(), reply))
            .await
        {
            Ok(session) => Some(session),
            Err(error) => {
                self.monitor.error("open iAP2 metadata session", &error);
                None
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryMode {
    Take,
    Borrow,
}

impl RecoveryMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Take => "take",
            Self::Borrow => "borrow",
        }
    }
}

pub(crate) async fn recover_main_audio(
    session: AirPlayReceiverHandleRef,
    monitor: &Monitor,
    mode: RecoveryMode,
    source: &'static str,
) -> crate::AppResult<AirPlayModeState> {
    let (acquire_step, release_step, acquire_name, release_name) = match mode {
        RecoveryMode::Take => ("take_audio", "untake_audio", "TakeMainAudio", "UntakeMainAudio"),
        RecoveryMode::Borrow => ("borrow_audio", "unborrow_audio", "BorrowMainAudio", "UnborrowMainAudio"),
    };
    let acquire = match mode {
        RecoveryMode::Take => {
            session
                .take_audio(
                    ResourceTransferPriority::UserInitiated,
                    ResourceConstraint::Anytime,
                    ResourceConstraint::Anytime,
                )
                .await
        }
        RecoveryMode::Borrow => {
            session
                .borrow_audio(
                    ResourceTransferPriority::UserInitiated,
                    ResourceConstraint::Anytime,
                )
                .await
        }
    };
    if let Err(error) = acquire {
        monitor.diagnostics().timeline("app->phone", "main_audio.recovery", || {
            json!({"source":source,"mode":mode.as_str(),"step":acquire_step,"ok":false,"error":format!("{error:?}")})
        });
        monitor.error(&format!("{acquire_name} MainAudio ({source})"), &error);
        return Err(format!("{acquire_name} 失败: {error:?}").into());
    }
    monitor.diagnostics().timeline("app->phone", "main_audio.recovery", || {
        json!({"source":source,"mode":mode.as_str(),"step":acquire_step,"ok":true})
    });
    let release = match mode {
        RecoveryMode::Take => session.untake_audio().await,
        RecoveryMode::Borrow => session.unborrow_audio().await,
    };
    match release {
        Ok(state) => {
            monitor.diagnostics().timeline("app->phone", "main_audio.recovery", || {
                json!({"source":source,"mode":mode.as_str(),"step":release_step,"ok":true,"main_audio":format!("{:?}", state.main_audio)})
            });
            Ok(state)
        }
        Err(error) => {
            monitor.diagnostics().timeline("app->phone", "main_audio.recovery", || {
                json!({"source":source,"mode":mode.as_str(),"step":release_step,"ok":false,"error":format!("{error:?}")})
            });
            monitor.error(&format!("{release_name} MainAudio ({source})"), &error);
            Err(format!("{release_name} 失败: {error:?}").into())
        }
    }
}

fn startup_latency(config: &PlaybackConfig, role: Role) -> Duration {
    Duration::from_millis(
        match role {
            Role::Media => config.media_start_ms,
            Role::Nav | Role::Alert => config.nav_start_ms,
            Role::Speech => config.speech_start_ms,
            Role::Telephony => config.telephony_start_ms,
        }
        .into(),
    )
}

fn role(stream: StreamType, audio: AudioType, duplex: bool) -> Role {
    if stream == StreamType::AltAudio {
        Role::Nav
    } else if audio == AudioType::SpeechRecognition {
        Role::Speech
    } else if audio == AudioType::Telephony || (duplex && matches!(audio, AudioType::Default | AudioType::Compatibility)) {
        Role::Telephony
    } else if audio == AudioType::Alert {
        Role::Alert
    } else {
        Role::Media
    }
}

impl EventSleeper for Receiver {
    async fn sleep(&mut self) -> Option<catplay_util::EventToken> {
        // Before SETUP there is no RTSP handle to close. Wake the server
        // when dropping this HU's worker closes the control queue.
        self.tx.control.as_ref()?.tx.closed().await;
        Some(catplay_util::EventToken::default())
    }
}
impl EventReconciler for Receiver {
    type Error = RtspError;
    async fn reconcile(&mut self) -> RtspResult<()> {
        if self
            .tx
            .control
            .as_ref()
            .is_some_and(|car| car.tx.is_closed())
        {
            return Err(RtspError::Closed);
        }
        Ok(())
    }
}
impl AsyncShutdown for Receiver {
    async fn shutdown(&mut self) {
        self.tx.shutdown().await;
        self.monitor.emit(json!({"event":"receiver_shutdown"}));
    }
}

#[cfg(test)]
#[path = "../../tests/receiver_info.rs"]
mod tests;
