use super::*;
use crate::config::TelephonyMode;
use AudioPlayerEvent::{AddedDataToRing, Start, Stop};

async fn setup(telephony_mode: TelephonyMode) -> Hu {
    Hu::configured(Config {
        telephony_mode,
        siri_reply_channel: SiriReplyChannel::Ch5Duplex,
        ..Default::default()
    })
    .await
}

// Unlike expect(), reject unexpected audio on any channel, including a
// transient microphone shutdown or a second CH4 copy of the same samples.
async fn audio(h: &mut Hu, expected: u32) -> openlife_md::Message {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let m = h.peer.next().await;
            if matches!(m.service_type >> 16, 3..=5) || matches!(m.service_type, id::MIC_RECOG_START | id::MIC_RECORD_END) {
                assert_eq!(m.service_type, expected);
                return m;
            }
        }
    })
    .await
    .unwrap_or_else(|e| panic!("expected audio {expected:#x}: {e}"))
}

async fn released(h: &mut Hu) {
    assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
    assert!(!h.link.arbiter().voice().releasing);
    assert!(!h.link.arbiter().voice().ending_assistant);
}

async fn vr_call_init(h: &mut Hu) {
    assert_eq!(audio(h, id::VR_MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 1));
    assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 1));
    assert_eq!(audio(h, id::VR_INIT).await.body, openlife_md::proto::media_init(16000, 1));
}

async fn vr_call_end(h: &mut Hu) {
    assert_eq!(audio(h, id::VR_MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
    released(h).await;
    h.call_done().await;
}

fn arm_siri(h: &Hu, stream: u64) {
    h.link.open_speech(1, stream, PcmFormat::MICROPHONE);
    h.mode(Listen);
    assert!(!h.link.speech_microphone(stream, Some(&mut [0; 160])));
}

#[tokio::test]
async fn siri_plays_during_recognition_and_keeps_the_same_mic_and_clock_across_modes() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    let (mut siri, mut pcm) = h.player(5, Role::Speech, 16000);
    h.mode(Listen);
    h.link.speech_microphone(5, Some(&mut [0; 160]));
    pcm.write(&[13; 320]);
    siri.on_event(Start);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    assert_eq!(audio(&mut h, id::VR_INIT).await.body, openlife_md::proto::media_init(16000, 1));
    assert_eq!(audio(&mut h, id::VR_DATA).await.body, 13i16.to_le_bytes().repeat(320));
    for (mode, timestamp) in [(Speaking, 20), (Listen, 40)] {
        h.mode(mode);
        pcm.write(&[52; 320]);
        siri.on_event(AddedDataToRing);
        h.drive();
        assert_eq!(audio(&mut h, id::VR_DATA).await.timestamp_ms, Some(timestamp));
        h.link.receive_microphone(&[3; 320]).unwrap();
        let mut captured = [0; 160];
        assert!(h.link.speech_microphone(5, Some(&mut captured)));
        assert_eq!(captured, [771; 160]);
    }
    h.link.speech_microphone(5, None);
    h.drive();
    audio(&mut h, id::MIC_RECORD_END).await;
    pcm.write(&[8; 320]);
    siri.on_event(AddedDataToRing);
    h.drive();
    assert_eq!(audio(&mut h, id::VR_DATA).await.timestamp_ms, Some(60));
    h.link.speech_microphone(5, Some(&mut [0; 160]));
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    h.mode(SpeechMode::None);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    released(&mut h).await;
}

#[tokio::test]
async fn completed_siri_tail_survives_none_but_an_aborted_player_is_discarded() {
    for completed in [true, false] {
        let mut h = setup(TelephonyMode::DownlinkOnly).await;
        let (mut siri, mut pcm) = h.player(5, Role::Speech, 16000);
        h.mode(Speaking);
        pcm.write(&[99; 100]);
        siri.on_event(Start);
        if completed {
            siri.on_event(Stop);
        }
        drop(siri);
        h.mode(SpeechMode::None);
        h.drive();
        h.drive();
        if completed {
            audio(&mut h, id::VR_INIT).await;
            let tail = audio(&mut h, id::VR_DATA).await;
            assert_eq!(&tail.body[..200], 99i16.to_le_bytes().repeat(100));
            assert_eq!(&tail.body[200..], &[0; 440]);
            audio(&mut h, id::VR_STOP).await;
            released(&mut h).await;
        } else {
            assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 100);
            assert!(!h.link.arbiter().voice().duplex.busy());
        }
    }
}

#[tokio::test]
async fn stopped_ch5_call_drains_before_the_only_recognition_edge() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    pcm.write(&[11; 320]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    h.drive();
    audio(&mut h, id::VR_DATA).await;
    pcm.write(&[29; 47]);
    call.on_event(Stop);
    drop(mic);
    arm_siri(&h, 5);
    h.drive();
    let tail = audio(&mut h, id::VR_DATA).await;
    assert_eq!(tail.timestamp_ms, Some(20));
    assert_eq!(&tail.body[..94], 29i16.to_le_bytes().repeat(47));
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    assert!(h.link.speech_microphone(5, Some(&mut [0; 160])));
}

#[tokio::test]
async fn buffered_ch4_call_finishes_before_duplex_siri_can_start_recording() {
    let mut h = setup(TelephonyMode::DuplexCh4Ch5).await;
    h.listen(2).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[66; 120]);
    call.on_event(Stop);
    arm_siri(&h, 5);
    h.drive();
    audio(&mut h, id::MIC_RECORD_END).await;
    released(&mut h).await;
    h.drive();
    h.drive();
    assert!(!h.link.recording());
    audio(&mut h, id::NAVI_TTS_INIT).await;
    assert_eq!(&audio(&mut h, id::NAVI_TTS_DATA).await.body[..240], 66i16.to_le_bytes().repeat(120));
    audio(&mut h, id::NAVI_TTS_END).await;
    assert_eq!(h.peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(2, 0));
    released(&mut h).await;
    h.call_done().await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    assert!(h.link.speech_microphone(5, Some(&mut [0; 160])));
}

#[tokio::test]
async fn call_preempts_siri_and_never_uses_the_prompt_or_music_channel() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    h.listen(2).await;
    h.link.push_speech(2, &[37; 320]);
    h.drive();
    audio(&mut h, id::VR_INIT).await;
    audio(&mut h, id::VR_DATA).await;
    h.link.receive_microphone(&[8; 320]).unwrap();
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 24000);
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    pcm.write(&[66; 480]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    released(&mut h).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    let packet = audio(&mut h, id::VR_DATA).await;
    assert_eq!(packet.timestamp_ms, Some(0));
    assert_eq!(&packet.body[32..], 66i16.to_le_bytes().repeat(304));
    let mut samples = [1; 160];
    assert!(mic.read(Duration::ZERO, &mut samples));
    assert_eq!(samples, [0; 160]);
    assert!(!h.link.speech_microphone(2, Some(&mut samples)));
    call.on_event(Stop);
    h.drive();
    assert!(h.link.recording());
    drop(mic);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
}

fn fill_commands(h: &Hu, count: usize) {
    for _ in 0..count {
        h.link
            .send_command(HostCommand::Navigation(openlife_md::HostNavigation::SourceChanged))
            .unwrap();
    }
}

#[tokio::test]
async fn full_command_queue_retries_init_tail_and_stop_in_order() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[26; 330]);
    call.on_event(Start);
    fill_commands(&h, 8);
    h.drive();
    assert!(h.link.arbiter().voice().retry.is_some());
    assert!(!h.link.arbiter().voice().duplex.open);
    tokio::task::yield_now().await;
    h.drive();
    vr_call_init(&mut h).await;
    h.drive();
    assert_eq!(audio(&mut h, id::VR_DATA).await.body, 26i16.to_le_bytes().repeat(320));
    call.on_event(Stop);
    fill_commands(&h, 8);
    h.drive();
    assert!(h.link.arbiter().voice().retry.is_some());
    tokio::task::yield_now().await;
    fill_commands(&h, 7);
    h.drive();
    assert!(h.link.arbiter().voice().retry.is_some());
    let tail = audio(&mut h, id::VR_DATA).await;
    assert_eq!(tail.timestamp_ms, Some(20));
    assert_eq!(&tail.body[..20], 26i16.to_le_bytes().repeat(10));
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    vr_call_end(&mut h).await;
    assert_eq!(h.link.audio(Role::Telephony).full.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn reconnect_resumes_live_siri_capture_and_discards_previous_ch5_output() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    h.listen(2).await;
    h.mode(Speaking);
    h.link.push_speech(2, &[55; 330]);
    h.drive();
    audio(&mut h, id::VR_INIT).await;
    audio(&mut h, id::VR_DATA).await;
    h.link.push_speech(2, &[32; 320]);
    let handle = h.link.session().unwrap();
    drop(h.peer);
    handle.closed().await;
    h.link.reset_session();
    h.peer = Peer::connect(&h.link).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    h.link.push_speech(2, &[88; 320]);
    h.drive();
    audio(&mut h, id::VR_INIT).await;
    let data = audio(&mut h, id::VR_DATA).await;
    assert_eq!(data.timestamp_ms, Some(0));
    assert_eq!(data.body, 88i16.to_le_bytes().repeat(320));
}

#[tokio::test]
async fn ch5_call_waits_for_the_ch5_half_duplex_assistant_release_and_shutdown_closes_both_directions() {
    let mut h = Hu::configured(Config {
        telephony_mode: TelephonyMode::DuplexCh5,
        ..ch5_config()
    })
    .await;
    h.listen(5).await;
    h.reply().await;
    let (mut call, mut pcm) = h.player(6, Role::Telephony, 16000);
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 6, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    pcm.write(&[23; 320]);
    call.on_event(Start);
    h.drive();
    h.drive();
    assert!(!h.link.recording());
    audio(&mut h, id::VR_STOP).await;
    released(&mut h).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    assert_eq!(audio(&mut h, id::VR_DATA).await.body, 23i16.to_le_bytes().repeat(320));
    tokio::time::timeout(Duration::from_secs(1), link.release_recorder())
        .await
        .unwrap()
        .unwrap();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
    assert!(!link.microphone_active());
}

#[tokio::test]
async fn full_ch4_feed_cannot_drop_call_pcm_or_block_siri() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    h.listen(2).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[66; 120]);
    call.on_event(Stop);
    arm_siri(&h, 5);
    h.drive();
    audio(&mut h, id::MIC_RECORD_END).await;
    released(&mut h).await;
    // Fill the ordinary CH4 budget before the arbiter submits the short call.
    for _ in 0..8 {
        h.link.sink().navi(Navi::Ended);
    }
    h.drive();
    audio(&mut h, id::NAVI_TTS_INIT).await;
    let data = audio(&mut h, id::NAVI_TTS_DATA).await;
    assert_eq!(&data.body[..240], 66i16.to_le_bytes().repeat(120));
    audio(&mut h, id::NAVI_TTS_END).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !h.link.recording() {
            h.link.arbiter().changed().await;
            h.drive();
        }
    })
    .await
    .unwrap();
    audio(&mut h, id::MIC_RECOG_START).await;
}

#[tokio::test]
async fn siri_request_survives_asynchronous_call_recorder_teardown() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    mic.read(Duration::ZERO, &mut [0; 160]);
    pcm.write(&[29; 47]);
    call.on_event(Stop);
    arm_siri(&h, 5);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    h.drive();
    audio(&mut h, id::VR_DATA).await;
    drop(mic);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    assert!(link.speech_microphone(5, Some(&mut [0; 160])));
}

#[tokio::test]
async fn direct_ch4_stop_drains_before_siri_capture() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[66; 120]);
    call.on_event(Stop);
    arm_siri(&h, 5);
    h.drive();
    assert!(!h.link.recording());
    audio(&mut h, id::NAVI_TTS_INIT).await;
    h.drive();
    audio(&mut h, id::NAVI_TTS_DATA).await;
    audio(&mut h, id::NAVI_TTS_END).await;
    h.call_done().await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
}

#[tokio::test]
async fn reopened_siri_preserves_the_previous_clip_before_restarting_the_clock() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    h.mode(Speaking);
    for id in [5, 6] {
        let (mut siri, mut pcm) = h.player(id, Role::Speech, 16000);
        pcm.write(&[id as i16; 120]);
        siri.on_event(Stop);
    }
    h.mode(SpeechMode::None);
    for sample in [5i16, 6] {
        h.drive();
        audio(&mut h, id::VR_INIT).await;
        let packet = audio(&mut h, id::VR_DATA).await;
        assert_eq!(packet.timestamp_ms, Some(0));
        assert_eq!(&packet.body[..240], sample.to_le_bytes().repeat(120));
        audio(&mut h, id::VR_STOP).await;
    }
    h.drive();
    released(&mut h).await;
}

#[path = "call_backpressure.rs"]
mod call_backpressure;

#[tokio::test]
async fn auto_uses_16k_downlink_only_for_generic_and_honda_even_when_recording_starts_first() {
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
        let link = h.link.clone();
        let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
        pcm.write(&[13; 320]);
        call.on_event(AddedDataToRing);
        let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
        assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
        h.drive();
        let init = audio(&mut h, id::NAVI_TTS_INIT).await;
        assert_eq!(init.body, openlife_md::proto::media_init(16000, 1));
        assert!(!link.microphone_active());
        assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
        call.on_event(Start);
        h.drive();
        let packet = audio(&mut h, id::NAVI_TTS_DATA).await;
        assert_eq!(packet.body, 13i16.to_le_bytes().repeat(320));
        drop(mic);
        h.drive();
        pcm.write(&[42; 320]);
        call.on_event(Stop);
        h.drive();
        let tail = audio(&mut h, id::NAVI_TTS_DATA).await;
        assert_eq!(tail.timestamp_ms, Some(20));
        assert_eq!(tail.body, 42i16.to_le_bytes().repeat(320));
        audio(&mut h, id::NAVI_TTS_END).await;
        h.call_done().await;
    }
}

#[tokio::test]
async fn muted_call_leaves_active_siri_audio_and_microphone_with_siri() {
    let mut h = setup(TelephonyMode::Muted).await;
    h.listen(2).await;
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[57; 320]);
    call.on_event(Start);
    h.drive();
    h.link.push_speech(2, &[36; 320]);
    h.drive();
    audio(&mut h, id::VR_INIT).await;
    assert_eq!(audio(&mut h, id::VR_DATA).await.body, 36i16.to_le_bytes().repeat(320));
    link.receive_microphone(&[3; 320]).unwrap();
    let mut samples = [0; 160];
    assert!(!mic.read(Duration::ZERO, &mut samples));
    call.on_event(Stop);
    drop(mic);
    h.drive();
    h.call_done().await;
    assert!(link.speech_microphone(2, Some(&mut samples)));
    assert_eq!(samples, [771; 160]);
    h.mode(SpeechMode::None);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    released(&mut h).await;
}

#[tokio::test]
async fn late_recorder_can_pause_and_resume_behind_a_rejected_pcm_without_reopening_playback() {
    let mut h = setup(TelephonyMode::DuplexCh4Ch5).await;
    let link = h.link.clone();
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[12; 320]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::NAVI_TTS_INIT).await;
    h.drive();
    audio(&mut h, id::NAVI_TTS_DATA).await;
    assert!(!link.microphone_active());
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    fill_commands(&h, 8);
    pcm.write(&[22; 320]);
    call.on_event(AddedDataToRing);
    h.drive();
    assert!(link.arbiter().voice().retry.is_some());
    mic.pause();
    h.drive();
    assert!(link.arbiter().voice().retry.is_some());
    mic.read(Duration::ZERO, &mut [0; 160]);
    tokio::task::yield_now().await;
    h.drive();
    let data = audio(&mut h, id::NAVI_TTS_DATA).await;
    assert_eq!(data.timestamp_ms, Some(20));
    assert_eq!(data.body, 22i16.to_le_bytes().repeat(320));
    audio(&mut h, id::MIC_RECORD_END).await;
    audio(&mut h, id::MIC_RECOG_START).await;
    drop(mic);
    h.drive();
    audio(&mut h, id::MIC_RECORD_END).await;
    pcm.write(&[32; 320]);
    call.on_event(Stop);
    h.drive();
    assert_eq!(audio(&mut h, id::NAVI_TTS_DATA).await.timestamp_ms, Some(40));
    audio(&mut h, id::NAVI_TTS_END).await;
    h.call_done().await;
}

#[tokio::test]
async fn reconnect_reuses_live_call_override_and_discards_stalled_output_and_capture() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[24; 320]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::VR_DATA).await;
    link.receive_microphone(&[8; 320]).unwrap();
    link.0.next_call.send_replace(TelephonyMode::Muted);
    fill_commands(&h, 8);
    pcm.write(&[39; 349]);
    call.on_event(AddedDataToRing);
    h.drive();
    assert!(link.arbiter().voice().retry.is_some());
    let handle = link.session().unwrap();
    drop(h.peer);
    handle.closed().await;
    link.reset_session();
    h.peer = Peer::connect(&link).await;
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    let mut samples = [1; 160];
    assert!(mic.read(Duration::ZERO, &mut samples));
    assert_eq!(samples, [0; 160]);
    pcm.write(&[81; 320]);
    call.on_event(AddedDataToRing);
    h.drive();
    let data = audio(&mut h, id::VR_DATA).await;
    assert_eq!(data.timestamp_ms, Some(0));
    assert_eq!(data.body, 81i16.to_le_bytes().repeat(320));
    call.on_event(Stop);
    drop(mic);
    h.drive();
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
}

#[tokio::test]
async fn replacing_the_phone_retires_the_call_before_new_music_can_start() {
    let mut h = setup(TelephonyMode::DuplexCh5).await;
    let link = h.link.clone();
    let mut mic = RecorderRequest::new(&link, 1, 3, Role::Telephony);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    let (mut call, mut pcm) = h.player(3, Role::Telephony, 16000);
    pcm.write(&[42; 320]);
    call.on_event(Start);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
    vr_call_init(&mut h).await;
    h.drive();
    audio(&mut h, id::VR_DATA).await;
    link.record_phone(2);
    assert!(!mic.read(Duration::ZERO, &mut [0; 160]));
    drop(mic);
    call.on_event(Stop);
    h.drive();
    // A module release can be observed before the final call write.
    // It cannot authorize another stream, even from a new phone.
    link.voice_released();
    let format = AudioStreamBasicDescription::fill_pcm(48000, 16, 16, 2, false);
    let mut music = Player::new(link.clone(), 2, 5, Role::Media, format, h.peer.monitor.clone());
    let (mut music_pcm, consumer) = RingBuffer::spsc(8192);
    music.init(consumer, format).unwrap();
    music_pcm.write(&[13; 2048]);
    music.on_event(Start);
    assert_eq!(link.audio(Role::Media).dropped.load(Ordering::Relaxed), 2048);
    audio(&mut h, id::VR_STOP).await;
    audio(&mut h, id::MIC_RECORD_END).await;
    vr_call_end(&mut h).await;
    music_pcm.write(&[23; 2048]);
    music.on_event(AddedDataToRing);
    let data = h.peer.expect(id::MEDIA_DATA).await;
    assert_eq!(data.timestamp_ms, Some(0));
    assert_eq!(data.body, 23i16.to_le_bytes().repeat(2048));
}

#[tokio::test]
async fn cancelling_before_duplex_reply_admission_does_not_wait_for_idle() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    let (mut siri, mut pcm) = h.player(5, Role::Speech, 16000);
    h.mode(Speaking);
    pcm.write(&[99; 320]);
    siri.on_event(Start);
    fill_commands(&h, 8);
    h.drive();
    assert!(h.link.arbiter().voice().retry.is_some());
    drop(siri);
    h.mode(SpeechMode::None);
    tokio::task::yield_now().await;
    h.drive();
    assert!(!h.link.arbiter().voice().releasing);
    assert!(!h.link.arbiter().voice().ending_assistant);
    arm_siri(&h, 6);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
}

#[tokio::test]
async fn cancelling_between_start_and_reply_releases_a_silent_assistant() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    let (mut siri, mut pcm) = h.player(5, Role::Speech, 16000);
    h.mode(Speaking);
    pcm.write(&[99; 320]);
    siri.on_event(Start);
    fill_commands(&h, 7);
    h.drive();
    {
        let state = h.link.arbiter().voice();
        assert!(state.retry.is_some());
        assert!(state.duplex.active && !state.duplex.open);
    }
    drop(siri);
    h.mode(SpeechMode::None);
    tokio::task::yield_now().await;
    h.drive();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            h.drive();
            {
                let state = h.link.arbiter().voice();
                if !state.ending_assistant && !state.duplex.active {
                    break;
                }
            }
            h.link.arbiter().changed().await;
        }
    })
    .await
    .expect("release even when no reply started");
    arm_siri(&h, 6);
    h.drive();
    audio(&mut h, id::MIC_RECOG_START).await;
}

#[tokio::test]
async fn cancelled_one_way_speech_cannot_restart_from_late_pcm() {
    let mut h = setup(TelephonyMode::DownlinkOnly).await;
    let player = |id| {
        let format = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
        let mut player = Player::new(h.link.clone(), 1, id, Role::Speech, format, h.peer.monitor.clone());
        let (producer, consumer) = RingBuffer::spsc(16384);
        player.init(consumer, format).unwrap();
        (player, producer)
    };
    let (mut first, mut pcm) = player(5);
    let (mut next, mut later) = player(6);
    h.mode(Speaking);
    pcm.write(&[11; 320]);
    first.on_event(Start);
    h.drive();
    h.peer.expect(id::VR_DATA).await;
    h.mode(SpeechMode::None);
    h.drive();
    h.peer.expect(id::VR_STOP).await;
    released(&mut h).await;
    pcm.write(&[12; 320]);
    first.on_event(AddedDataToRing);
    h.drive();
    assert!(!h.link.arbiter().voice().duplex.busy());
    later.write(&[13; 320]);
    next.on_event(Start);
    h.drive();
    assert_eq!(h.peer.expect(id::VR_DATA).await.body, 13i16.to_le_bytes().repeat(320));
}
