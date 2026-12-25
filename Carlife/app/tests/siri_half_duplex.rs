use super::*;
use crate::{audio::audio_proxy::Player, diagnostics::Diagnostics, proxy_rpc::car_manager::peer::Peer};
use SpeechMode::{RecognizingSpeech as Listen, Speaking};
use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer, RingProducer};
use openlife_md::service as id;
fn ch5_config() -> Config {
    Config {
        siri_reply_channel: SiriReplyChannel::Ch5,
        ..Config::default()
    }
}
struct Hu {
    link: CarManager,
    peer: Peer,
}
impl Hu {
    async fn configured(config: Config) -> Self {
        let link = CarManager::new(config);
        let peer = Peer::connect(&link).await;
        link.record_phone(1);
        Self { link, peer }
    }
    fn drive(&mut self) {
        self.link.drive_audio().unwrap();
    }
    async fn call_done(&self) {
        tokio::time::timeout(Duration::from_secs(1), async {
            while self.link.arbiter().voice().calls.busy() {
                self.link.arbiter().changed().await;
            }
        })
        .await
        .expect("MD call_changed(None)");
    }
    fn mode(&self, mode: SpeechMode) {
        self.link.speech_mode(
            1,
            SpeechState {
                entity: EntityEnum::Controller,
                mode,
            },
        );
    }
    fn player(&self, id: u64, role: Role, rate: u32) -> (Player, RingProducer<i16>) {
        let format = AudioStreamBasicDescription::fill_pcm(rate, 16, 16, 1, false);
        let mut player = Player::new(self.link.clone(), 1, id, role, format, Monitor::new(Diagnostics::new()));
        if matches!(role, Role::Speech) {
            player.enable_duplex_speech(1);
        }
        let (producer, consumer) = RingBuffer::spsc(16384);
        player.init(consumer, format).unwrap();
        (player, producer)
    }
    async fn listen(&mut self, id: u64) {
        self.link.open_speech(1, id, PcmFormat::MICROPHONE);
        self.mode(Listen);
        self.link.speech_microphone(id, Some(&mut [0; 160]));
        self.drive();
        self.peer.expect(id::MIC_RECOG_START).await;
        assert!(self.link.recording());
    }
    async fn expect_vr_release(&mut self) {
        assert_eq!(
            self.peer.expect(id::MODULE_STATUS).await.body,
            openlife_md::proto::module_status(4, 0)
        );
        assert_eq!(self.peer.next().await.service_type, id::VR_STOP);
    }
    async fn reply(&mut self) {
        self.mode(Speaking);
        self.link.push_speech(5, &[111; 320]);
        self.drive();
        self.peer.expect(id::MIC_RECORD_END).await;
        self.peer.expect(id::VR_INIT).await;
        let data = self.peer.expect(id::VR_DATA).await;
        assert_eq!(data.body, 111i16.to_le_bytes().repeat(320));
        assert!(!self.link.recording());
    }
}
#[tokio::test]
async fn honda_listen_reply_followup_and_cancel() {
    let mut h = Hu::configured(ch5_config()).await;
    h.listen(5).await;
    h.reply().await;
    h.mode(Listen);
    h.drive();
    h.expect_vr_release().await;
    h.peer.expect(id::MIC_RECOG_START).await;
    h.mode(SpeechMode::None);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    assert!(h.link.owns_voice(0));
}
#[tokio::test]
async fn empty_ch5_reply_closes_the_microphone_without_opening_a_player() {
    let mut h = Hu::configured(ch5_config()).await;
    h.listen(5).await;
    h.mode(Speaking);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.link.stop_speech(5, true);
    h.drive();
    // Peer::expect would skip an unexpected VR_INIT or VR_STOP before idle.
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let packet = h.peer.next().await;
            match packet.service_type {
                id::VR_INIT | id::VR_DATA | id::VR_STOP | id::MIC_RECORD_END => {
                    panic!("unexpected empty reply packet {:#x}", packet.service_type)
                }
                id::MODULE_STATUS if packet.body == openlife_md::proto::module_status(4, 0) => break,
                _ => continue,
            }
        }
    })
    .await
    .expect("empty reply releases VR");
}

#[tokio::test]
async fn reply_without_recorder_skips_mic_end_and_pads_short_tail() {
    let mut h = Hu::configured(ch5_config()).await;
    h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
    h.mode(Listen);
    h.mode(Speaking);
    h.drive();
    // No recorder was opened. The Honda direct-reply sequence starts with PCM.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), h.peer.expect(id::MIC_RECORD_END))
            .await
            .is_err()
    );
    h.link.push_speech(5, &[13; 19]);
    h.link.stop_speech(5, true);
    h.drive();
    h.drive();
    assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 1));
    assert_eq!(h.peer.next().await.service_type, id::VR_INIT);
    let data = h.peer.expect(id::VR_DATA).await;
    assert_eq!(data.body.len(), 640);
    assert!(data.body[38..].iter().all(|&v| v == 0));
    h.peer.expect(id::VR_STOP).await;
}
#[tokio::test]
async fn ch4_reply_keeps_prefix_and_drops_opening_prompt() {
    let mut h = Hu::configured(Config {
        siri_reply_channel: SiriReplyChannel::Ch4,
        ..Default::default()
    })
    .await;
    let (mut p, mut pcm) = h.player(5, Role::Speech, 24000);
    h.mode(Speaking);
    pcm.write(&[9; 480]);
    p.on_event(AudioPlayerEvent::Start);
    h.mode(Listen);
    pcm.write(&[42; 480]);
    p.on_event(AudioPlayerEvent::AddedDataToRing);
    h.mode(Speaking);
    p.on_event(AudioPlayerEvent::Stop);
    h.drive();
    h.drive();
    h.peer.expect(id::NAVI_TTS_INIT).await;
    let data = h.peer.expect(id::NAVI_TTS_DATA).await;
    assert_eq!(data.body.len(), 640);
    assert_eq!(&data.body[32..], 42i16.to_le_bytes().repeat(304));
    siri_ch4_tail::next_tts(&mut h, id::NAVI_TTS_END).await;
}
#[tokio::test]
async fn retired_phone_cannot_rearm_or_receive_pcm() {
    let mut h = Hu::configured(Config::default()).await;
    h.listen(5).await;
    h.link.record_phone(2);
    h.mode(Listen);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    assert!(!h.link.speech_microphone(5, Some(&mut [0; 160])));
    assert!(!h.link.microphone_requested());
}
#[tokio::test]
async fn simultaneous_phone_replacement_releases_capture_before_new_listen() {
    let mut h = Hu::configured(Config::default()).await;
    h.listen(5).await;
    h.link.record_phone(2);
    h.link.open_speech(2, 6, PcmFormat::MICROPHONE);
    h.link.speech_mode(
        2,
        SpeechState {
            entity: EntityEnum::Controller,
            mode: Listen,
        },
    );
    assert!(!h.link.speech_microphone(6, Some(&mut [0; 160])));
    h.drive();
    assert!(!h.link.recording());
    h.peer.expect(id::MIC_RECORD_END).await;
    assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
    h.drive();
    h.peer.expect(id::MIC_RECOG_START).await;
    assert!(h.link.speech_microphone(6, Some(&mut [0; 160])));
}
#[tokio::test]
async fn interrupted_ch4_call_keeps_first_samples_after_siri() {
    let mut h = Hu::configured(Config {
        telephony_mode: crate::config::TelephonyMode::DuplexCh4Ch5,
        siri_reply_channel: SiriReplyChannel::Ch5,
        ..Default::default()
    })
    .await;
    h.listen(5).await;
    h.reply().await;
    let (mut call, mut pcm) = h.player(12, Role::Telephony, 16000);
    pcm.write(&[77; 320]);
    call.on_event(AudioPlayerEvent::Start);
    call.on_event(AudioPlayerEvent::Stop);
    h.drive();
    h.drive();
    h.peer.expect(id::VR_STOP).await;
    let idle = h.peer.expect(id::MODULE_STATUS).await;
    assert_eq!(idle.body, openlife_md::proto::module_status(4, 0));
    h.drive();
    h.drive();
    let data = h.peer.expect(id::NAVI_TTS_DATA).await;
    assert_eq!(data.body[0], 77);
    h.peer.expect(id::NAVI_TTS_END).await;
}
#[path = "duplex_ch3_ch5.rs"]
mod duplex_ch3_ch5;
#[tokio::test]
async fn late_honda_identification_does_not_switch_an_open_siri_turn() {
    let link = CarManager::new(ch5_config());
    let mut peer = Peer::new(&link).await;
    peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    peer.expect(id::MD_INFO).await;
    peer.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    link.record_phone(1);
    let mut h = Hu { link, peer };
    h.listen(5).await;
    h.peer
        .send(id::HU_STATISTIC_INFO, b"\x22\x0820772104")
        .await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;
    h.reply().await;
    h.mode(SpeechMode::None);
    h.drive();
    h.peer.expect(id::VR_STOP).await;
}
#[tokio::test]
async fn auto_channel_freezes_ch4_turn_when_honda_identifies_mid_turn() {
    let link = CarManager::new(Config {
        ch4_sample_rate: 24000,
        ..Config::default()
    });
    let mut peer = Peer::new(&link).await;
    peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    peer.expect(id::MD_INFO).await;
    peer.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    link.record_phone(1);
    let mut h = Hu { link, peer };
    assert_eq!(h.link.assistant_mode(), AssistantMode::TtsHalfDuplex);
    h.listen(5).await;

    h.peer.send(id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;
    assert_eq!(h.link.assistant_mode(), AssistantMode::VrHalfDuplex);

    // The active turn stays on Ch4 TtsHalfDuplex even though the global mode flipped to VrHalfDuplex.
    h.mode(Speaking);
    h.link.push_speech(5, &[131; 320]);
    h.link.stop_speech(5, true);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    h.drive();
    let init = h.peer.expect(id::NAVI_TTS_INIT).await;
    assert!(!init.body.is_empty());
    h.peer.expect(id::NAVI_TTS_DATA).await;
    assert!(h.link.arbiter().voice().speech.ch4_finished);
    siri_ch4_tail::next_tts(&mut h, id::NAVI_TTS_END).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while h.link.arbiter().voice().speech.turn_mode.is_some() {
            h.link.arbiter().changed().await;
        }
    })
    .await
    .expect("turn_mode cleared after Ch4 Finish");

    // The next turn adopts VrHalfDuplex.
    h.listen(5).await;
    h.reply().await;
}
#[tokio::test]
async fn auto_channel_freezes_ch5_turn_when_channel_switches_to_generic_mid_turn() {
    let mut h = Hu::configured(Config::default()).await;
    assert_eq!(h.link.assistant_mode(), AssistantMode::VrHalfDuplex);
    h.listen(5).await;

    h.peer.send(id::HU_STATISTIC_INFO, b"\x22\x0820062100").await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;
    assert_eq!(h.link.assistant_mode(), AssistantMode::TtsHalfDuplex);

    // The active turn stays on Ch5 VrHalfDuplex and sends Reply (not ReplyAt).
    h.reply().await;
    h.mode(SpeechMode::None);
    h.drive();
    h.expect_vr_release().await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while h.link.arbiter().voice().speech.turn_mode.is_some() {
            h.link.arbiter().changed().await;
        }
    })
    .await
    .expect("turn_mode cleared after Ch5 End");

    // The next turn adopts TtsHalfDuplex.
    h.listen(5).await;
    h.mode(Speaking);
    h.link.push_speech(5, &[131; 320]);
    h.link.stop_speech(5, true);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    h.drive();
    h.peer.expect(id::NAVI_TTS_INIT).await;
    h.peer.expect(id::NAVI_TTS_DATA).await;
}
#[tokio::test]
async fn honda_siri_keeps_its_turn_when_the_same_channel_is_reported_again() {
    let mut h = Hu::configured(ch5_config()).await;
    h.listen(5).await;
    h.peer
        .send(id::HU_STATISTIC_INFO, b"\x22\x0820772104")
        .await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;
    assert_eq!(h.link.arbiter().voice().speech.assistant, Phase::Listen);
    h.reply().await;
    h.mode(SpeechMode::None);
    h.drive();
    h.expect_vr_release().await;
    h.listen(5).await;
    assert_eq!(h.link.arbiter().voice().speech.assistant, Phase::Listen);
    h.reply().await;
}
// Field trace 7: no HU wake command, an 80 ms first stream, then MainAudio
// reopens for the answer while the phone remains in Speaking (13b5df6).
#[tokio::test]
async fn speaking_continues_on_a_reopened_siri_stream_without_another_listen() {
    for reopen_before_idle in [false, true] {
        let mut h = Hu::configured(ch5_config()).await;
        let (mut first, mut prefix) = h.player(11, Role::Speech, 24000);
        h.mode(Listen);
        h.link.speech_microphone(11, Some(&mut [0; 160]));
        h.drive();
        h.peer.expect(id::MIC_RECOG_START).await;
        h.mode(Speaking);
        prefix.write(&[0; 480 * 4]);
        first.on_event(AudioPlayerEvent::Stop);
        h.drive();
        h.drive();
        h.peer.expect(id::MIC_RECORD_END).await;
        h.peer.expect(id::VR_INIT).await;
        for _ in 0..4 {
            h.peer.expect(id::VR_DATA).await;
        }
        h.drive();
        if !reopen_before_idle {
            h.expect_vr_release().await;
        }
        let (mut answer, mut pcm) = h.player(12, Role::Speech, 24000);
        assert!(!h.link.speech_microphone(12, Some(&mut [0; 160])));
        pcm.write(&[1400; 480]);
        answer.on_event(AudioPlayerEvent::AddedDataToRing);
        answer.on_event(AudioPlayerEvent::Start);
        if reopen_before_idle {
            h.drive();
            h.expect_vr_release().await;
        }
        h.drive();
        h.peer.expect(id::VR_INIT).await;
        for i in 0..140 {
            if i != 0 {
                pcm.write(&[1400; 480]);
                answer.on_event(AudioPlayerEvent::AddedDataToRing);
                h.drive();
            }
            let packet = h.peer.expect(id::VR_DATA).await;
            assert_eq!(packet.timestamp_ms, Some(i * 20));
            assert!(packet.body.iter().any(|&byte| byte != 0));
            assert!(!h.link.recording());
        }
        answer.on_event(AudioPlayerEvent::Stop);
        h.drive();
        h.drive();
        h.peer.expect(id::VR_STOP).await;
        h.mode(SpeechMode::None);
        h.mode(Speaking);
        let (mut opening, mut samples) = h.player(13, Role::Speech, 24000);
        samples.write(&[700; 480]);
        opening.on_event(AudioPlayerEvent::Start);
        h.drive();
        assert!(!h.link.owns_voice(SIRI));
    }
}

#[tokio::test]
async fn ch4_reply_reopens_after_empty_first_segment_but_not_after_cancellation() {
    for cancelled in [false, true] {
        let mut h = Hu::configured(Config {
            siri_reply_channel: SiriReplyChannel::Ch4,
            ..Default::default()
        })
        .await;
        h.listen(5).await;
        h.mode(Speaking);
        h.drive();
        h.peer.expect(id::MIC_RECORD_END).await;
        h.peer.expect(id::MODULE_STATUS).await;
        h.link.stop_speech(5, !cancelled);
        h.drive();
        h.drive();
        let (mut answer, mut pcm) = h.player(6, Role::Speech, 16000);
        pcm.write(&[1024; 320]);
        answer.on_event(AudioPlayerEvent::Start);
        h.drive();
        // The empty first segment has no TTS END on the wire. Run the
        // arbiter again on the turn-release callback, as the session does.
        tokio::time::timeout(Duration::from_secs(1), async {
            while h.link.arbiter().voice().speech.ending_assistant {
                h.link.arbiter().changed().await;
                h.drive();
            }
        })
        .await
        .expect("empty assistant turn released");
        h.drive();
        if cancelled {
            assert!(!h.link.owns_voice(SIRI));
            assert!(
                tokio::time::timeout(Duration::from_millis(50), h.peer.expect(id::NAVI_TTS_INIT))
                    .await
                    .is_err()
            );
        } else {
            h.peer.expect(id::NAVI_TTS_INIT).await;
            assert_eq!(h.peer.expect(id::NAVI_TTS_DATA).await.body, 1024i16.to_le_bytes().repeat(320));
            answer.on_event(AudioPlayerEvent::Stop);
            h.drive();
            siri_ch4_tail::next_tts(&mut h, id::NAVI_TTS_END).await;
        }
    }
}
#[tokio::test]
async fn active_navigation_ends_before_siri_opens_the_microphone() {
    let mut h = Hu::configured(ch5_config()).await;
    let d = h.peer.monitor.diagnostics().clone();
    d.set_debug(true);
    let (mut nav, mut samples) = h.player(8, Role::Nav, 16000);
    samples.write(&[13; 320]);
    nav.on_event(AudioPlayerEvent::Start);
    h.peer.expect(id::NAVI_TTS_DATA).await;
    h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
    h.mode(Listen);
    h.link.speech_microphone(5, Some(&mut [0; 160]));
    h.drive();
    // Start is queued in the same drive, before MD reports that the prompt ended.
    assert!(h.link.recording());
    assert!(!h.link.microphone_active());
    h.peer.expect(id::NAVI_TTS_END).await;
    h.peer.expect(id::MIC_RECOG_START).await;
    let trace = d.timeline_snapshot();
    let events = trace["events"].as_array().unwrap();
    for name in [
        "navi.format",
        "navi.ended",
        "assistant.command",
        "assistant.changed",
        "NAVI_TTS_END",
    ] {
        assert!(events.iter().any(|e| e["event"] == name), "{name}: {trace}");
    }
    for name in ["audio.first", "audio.last"] {
        for path in ["Navi", "Tts"] {
            assert!(
                events
                    .iter()
                    .any(|e| e["event"] == name && e["fields"]["path"] == path),
                "{name} {path}: {trace}"
            );
        }
    }
    assert!(
        events
            .iter()
            .any(|e| e["event"] == "prompt.interrupted" && e["fields"]["reason"] == "assistant")
    );
    drop(nav);
    assert!(h.link.owns_voice(SIRI));
    h.reply().await;
    h.mode(SpeechMode::None);
    h.drive();
    h.expect_vr_release().await;
    h.listen(6).await;
}
#[tokio::test]
async fn siri_preempts_a_navigation_tail_without_waiting_for_prompt_release() {
    for siri_reply_channel in [SiriReplyChannel::Ch5, SiriReplyChannel::Ch4, SiriReplyChannel::Ch5Duplex] {
        let mut h = Hu::configured(Config {
            siri_reply_channel,
            ..Default::default()
        })
        .await;
        let (mut nav, mut samples) = h.player(8, Role::Nav, 16000);
        samples.write(&[13; 320]);
        nav.on_event(AudioPlayerEvent::Start);
        h.peer.expect(id::NAVI_TTS_DATA).await;
        nav.on_event(AudioPlayerEvent::Stop);
        h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
        h.mode(Listen);
        h.link.speech_microphone(5, Some(&mut [0; 160]));
        h.drive();
        assert!(h.link.recording(), "{siri_reply_channel:?}");
        tokio::time::timeout(Duration::from_millis(600), async {
            h.peer.expect(id::NAVI_TTS_END).await;
            h.peer.expect(id::MIC_RECOG_START).await;
        })
        .await
        .expect("Siri must preempt the 1500 ms navigation tail");
    }
}
#[tokio::test]
async fn full_host_channel_schedules_mic_control_retry() {
    let mut h = Hu::configured(Config::default()).await;
    for _ in 0..8 {
        h.link
            .send_command(HostCommand::Navigation(openlife_md::HostNavigation::SourceChanged))
            .unwrap();
    }
    let request = h.link.request_microphone();
    h.drive();
    assert!(!h.link.recording());
    assert_eq!(h.link.audio(Role::Speech).full.load(Ordering::Relaxed), 1);
    tokio::task::yield_now().await;
    h.drive();
    h.peer.expect(id::MIC_RECOG_START).await;
    drop(request);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
}

async fn bound_hu(config: Config) -> (Hu, crate::proxy_rpc::rx_bridge::Receiver) {
    use catplay_carplay::carplay_rx::AirPlayReceiverSink;
    let link = CarManager::new(config);
    let peer = Peer::connect(&link).await;
    let mut phone = crate::test_support::phone(&link, &peer.monitor);
    phone.on_initial_setup().await.unwrap();
    phone.on_record().await.unwrap();
    assert_eq!(link.arbiter().voice().phone, Some(1));
    (Hu { link, peer }, phone)
}

#[tokio::test]
async fn reconnect_retires_siri_during_listen_and_reply() {
    for replying in [false, true] {
        let (mut hu, _phone) = bound_hu(ch5_config()).await;
        hu.listen(5).await;
        if replying {
            hu.reply().await;
            hu.link.push_speech(5, &[99; 320]);
        }
        let handle = hu.link.session().unwrap();
        drop(hu.peer);
        handle.closed().await;
        hu.peer = Peer::connect(&hu.link).await;
        hu.mode(Listen);
        hu.drive();
        assert!(!hu.link.recording());
        assert!(!hu.link.speech_microphone(5, Some(&mut [0; 160])));
        assert!(hu.link.arbiter().voice().speech.stream.is_none());
    }
}

#[tokio::test]
async fn reconnect_rejects_prestart_and_late_pcm_from_old_player() {
    let (mut hu, _phone) = bound_hu(Config::default()).await;
    let (mut player, mut pcm) = hu.player(1, Role::Media, 16000);
    pcm.write(&[11; 64]);
    player.on_event(AudioPlayerEvent::AddedDataToRing);
    let handle = hu.link.session().unwrap();
    drop(hu.peer);
    handle.closed().await;
    pcm.write(&[22; 64]);
    player.on_event(AudioPlayerEvent::AddedDataToRing);
    hu.peer = Peer::connect(&hu.link).await;
    pcm.write(&[33; 640]);
    player.on_event(AudioPlayerEvent::Start);
    assert_eq!(hu.link.audio(Role::Media).dropped.load(Ordering::Relaxed), 768);
}

#[path = "duplex_ch5.rs"]
mod duplex_ch5;

#[path = "siri_ch4_tail.rs"]
mod siri_ch4_tail;

#[tokio::test]
async fn diagnostic_capture_yields_to_single_siri_listen_edge() {
    let mut h = Hu::configured(Config::default()).await;
    h.link.begin_diagnostic_capture().unwrap();
    h.drive();
    h.peer.expect(id::MIC_RECOG_START).await;
    h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
    h.mode(Listen);
    h.link.speech_microphone(5, Some(&mut [0; 160]));
    h.drive();
    assert!(h.link.check_diagnostic_capture().is_err());
    h.link.stop_diagnostic_capture();
    assert!(h.link.release_voice(DIAGNOSTIC_VOICE));
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    h.drive();
    h.peer.expect(id::MIC_RECOG_START).await;
    assert!(h.link.owns_voice(SIRI));
}

#[tokio::test]
async fn half_duplex_reopen_drains_previous_padded_tail_before_new_reply() {
    let mut h = Hu::configured(ch5_config()).await;
    h.listen(5).await;
    h.reply().await;
    for _ in 0..8 {
        h.link
            .send_command(HostCommand::Navigation(openlife_md::HostNavigation::SourceChanged))
            .unwrap();
    }
    h.link.push_speech(5, &[41; 80]);
    h.link.stop_speech(5, true);
    h.drive();
    h.link.open_speech(1, 6, PcmFormat::MICROPHONE);
    h.link.push_speech(6, &[42; 320]);
    h.link.stop_speech(6, true);
    tokio::task::yield_now().await;
    h.drive();
    let tail = h.peer.expect(id::VR_DATA).await;
    assert_eq!(&tail.body[..160], 41i16.to_le_bytes().repeat(80));
    assert!(tail.body[160..].iter().all(|v| *v == 0));
    h.drive();
    h.peer.expect(id::VR_STOP).await;
    h.peer.expect(id::VR_INIT).await;
    let second = h.peer.expect(id::VR_DATA).await;
    assert_eq!(second.timestamp_ms, Some(0));
    assert_eq!(second.body, 42i16.to_le_bytes().repeat(320));
    h.peer.expect(id::VR_STOP).await;
}

#[tokio::test]
async fn auto_siri_uses_ch4_on_generic_and_ch5_on_honda() {
    for honda in [false, true] {
        let mut h = if honda {
            Hu::configured(Config::default()).await
        } else {
            let link = CarManager::new(Config::default());
            let mut peer = Peer::new(&link).await;
            peer.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
            peer.expect(id::MD_INFO).await;
            peer.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
                .await;
            peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
            link.record_phone(1);
            Hu { link, peer }
        };
        h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
        h.mode(Listen);
        h.drive();
        assert!(!h.link.recording());
        h.link.speech_microphone(5, Some(&mut [0; 160]));
        h.drive();
        h.peer.expect(id::MIC_RECOG_START).await;
        assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 1));
        h.mode(Speaking);
        h.drive();
        h.peer.expect(id::MIC_RECORD_END).await;
        assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
        assert_eq!(h.link.arbiter().voice().speech.assistant, Phase::Reply);
        assert!(
            tokio::time::timeout(Duration::from_millis(40), h.peer.next())
                .await
                .is_err()
        );
        h.link.push_speech(5, &[72; 320]);
        h.drive();
        if honda {
            assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 1));
            assert_eq!(h.peer.next().await.service_type, id::VR_INIT);
            assert_eq!(h.peer.expect(id::VR_DATA).await.body, 72i16.to_le_bytes().repeat(320));
            h.link.stop_speech(5, true);
            h.drive();
            h.drive();
            h.expect_vr_release().await;
        } else {
            assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(2, 1));
            h.peer.expect(id::NAVI_TTS_INIT).await;
            assert_eq!(h.peer.expect(id::NAVI_TTS_DATA).await.body, 72i16.to_le_bytes().repeat(320));
            h.link.stop_speech(5, true);
            h.drive();
            siri_ch4_tail::next_tts(&mut h, id::NAVI_TTS_END).await;
        }
    }
}

#[tokio::test]
async fn phone_hangup_restores_idle_vr_and_phone_switch_resets_without_hangup() {
    let generic_link = CarManager::new(Config::default());
    let mut generic_peer = Peer::new(&generic_link).await;
    generic_peer
        .send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0])
        .await;
    generic_peer.expect(id::MD_INFO).await;
    generic_peer
        .send(id::HU_STATISTIC_INFO, b"\x22\x07generic")
        .await;
    generic_peer.expect(id::MODULE_STATUS).await;
    generic_peer
        .send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    generic_peer.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    generic_peer.send(id::HU_VIDEO_ENCODER_START, &[]).await;
    generic_link.record_phone(1);
    generic_link.phone_call_mode(1, true);
    generic_link.drive_audio().unwrap();
    generic_link.phone_call_mode(1, false);
    generic_link.drive_audio().unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(80),
            generic_peer.expect(id::MODULE_STATUS),
        )
        .await
        .is_err()
    );

    let mut h = Hu::configured(Config::default()).await;
    h.link.phone_call_mode(1, true);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );

    h.link.phone_call_mode(1, false);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );

    h.link.phone_call_mode(1, true);
    h.drive();
    h.link.record_phone(2);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );

    h.link.phone_call_mode(2, false);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );

    h.link.phone_call_mode(2, true);
    h.drive();
    h.link.phone_call_mode(2, false);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn carlife_call_drains_before_hangup_vr_recovery() {
    let mut h = Hu::configured(Config {
        telephony_mode: crate::config::TelephonyMode::DownlinkOnly,
        ..Config::default()
    })
    .await;
    h.peer
        .send(id::HU_STATISTIC_INFO, b"\x22\x0820772104")
        .await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;

    h.link.phone_call_mode(1, true);
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[19; 320]);
    call.on_event(AudioPlayerEvent::Start);
    h.drive();
    h.peer.expect(id::NAVI_TTS_INIT).await;
    h.drive();
    h.peer.expect(id::NAVI_TTS_DATA).await;

    h.link.phone_call_mode(1, false);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );

    pcm.write(&[23; 320]);
    call.on_event(AudioPlayerEvent::Stop);
    h.drive();
    h.peer.expect(id::NAVI_TTS_DATA).await;
    h.peer.expect(id::NAVI_TTS_END).await;
    assert_eq!(
        h.peer.expect(id::MODULE_STATUS).await.body,
        openlife_md::proto::module_status(2, 0)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );
    h.call_done().await;
}

#[tokio::test]
async fn hu_reconnect_preserves_active_phone_call_for_hangup_vr_recovery() {
    let mut h = Hu::configured(Config::default()).await;
    h.link.phone_call_mode(1, true);
    h.drive();

    let handle = h.link.session().unwrap();
    h.link.reset_speech();
    drop(h.peer);
    handle.closed().await;
    h.peer = Peer::connect(&h.link).await;
    h.peer
        .send(id::HU_STATISTIC_INFO, b"\x22\x0820772104")
        .await;
    h.peer.expect(id::MD_AUTHEN_RESULT).await;
    h.drive();

    h.link.phone_call_mode(1, false);
    h.drive();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), h.peer.expect(id::MODULE_STATUS))
            .await
            .is_err()
    );
}
