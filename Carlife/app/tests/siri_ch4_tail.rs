use super::*;

async fn ch4() -> Hu {
    Hu::configured(Config {
        siri_reply_channel: SiriReplyChannel::Ch4,
        ..Default::default()
    })
    .await
}

async fn reply() -> Hu {
    let mut h = ch4().await;
    h.listen(5).await;
    h.mode(Speaking);
    h.link.push_speech(5, &[131; 320]);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    h.drive();
    h.peer.expect(id::NAVI_TTS_INIT).await;
    h.peer.expect(id::NAVI_TTS_DATA).await;
    h
}

// Do not let expect(DATA) silently skip an early END and a second INIT.
pub(super) async fn next_tts(h: &mut Hu, expected: u32) -> openlife_md::Message {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let packet = h.peer.next().await;
            if matches!(packet.service_type, id::NAVI_TTS_INIT | id::NAVI_TTS_DATA | id::NAVI_TTS_END) {
                assert_eq!(packet.service_type, expected);
                return packet;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn early_none_keeps_all_800ms_of_late_24k_player_audio() {
    let mut h = ch4().await;
    let (mut player, mut pcm) = h.player(5, Role::Speech, 24000);
    h.mode(Listen);
    h.link.speech_microphone(5, Some(&mut [0; 160]));
    h.drive();
    h.peer.expect(id::MIC_RECOG_START).await;
    h.mode(Speaking);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    for i in 0..50 {
        if i == 10 {
            h.link.speech_mode(1, SpeechState::default());
            h.drive();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        pcm.write(&[if i < 10 { 1000 } else { 1500 }; 480]);
        player.on_event(if i == 0 {
            AudioPlayerEvent::Start
        } else {
            AudioPlayerEvent::AddedDataToRing
        });
        h.drive();
        if i == 0 {
            next_tts(&mut h, id::NAVI_TTS_INIT).await;
        }
        let packet = next_tts(&mut h, id::NAVI_TTS_DATA).await;
        assert_eq!(packet.timestamp_ms, Some(i * 20));
        assert_eq!(packet.body.len(), 640);
        if i >= 10 {
            assert_eq!(&packet.body[32..], 1500i16.to_le_bytes().repeat(304));
        }
    }
    player.on_event(AudioPlayerEvent::Stop);
    h.drive();
    next_tts(&mut h, id::NAVI_TTS_END).await;
    let stats = h.link.audio(Role::Speech);
    assert_eq!(stats.samples.load(Ordering::Relaxed), 50 * 320);
    assert_eq!(stats.dropped.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn either_stop_order_preserves_buffered_tail() {
    for stop_first in [false, true] {
        let mut h = reply().await;
        h.link.push_speech(5, &[132; 120]);
        if stop_first {
            h.link.stop_speech(5, true);
        }
        h.mode(SpeechMode::None);
        if !stop_first {
            h.link.stop_speech(5, true);
        }
        h.drive();
        let data = next_tts(&mut h, id::NAVI_TTS_DATA).await;
        assert_eq!(&data.body[..240], 132i16.to_le_bytes().repeat(120));
        next_tts(&mut h, id::NAVI_TTS_END).await;
    }
}

#[tokio::test]
async fn missing_stop_expires_without_reopening_on_stale_pcm() {
    let mut h = reply().await;
    h.mode(SpeechMode::None);
    h.drive();
    tokio::time::timeout(Duration::from_secs(2), async {
        while h.link.owns_voice(SIRI) {
            h.link.arbiter().changed().await;
            h.drive();
        }
    })
    .await
    .unwrap();
    next_tts(&mut h, id::NAVI_TTS_END).await;
    h.link.push_speech(5, &[132; 320]);
    h.drive();
    assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 320);
}

#[tokio::test]
async fn cancellation_and_new_listen_discard_the_old_tail() {
    for listen in [false, true] {
        let mut h = reply().await;
        h.mode(SpeechMode::None);
        h.link.push_speech(5, &[132; 320]);
        if listen {
            h.mode(Listen);
        } else {
            h.link.stop_speech(5, false);
        }
        h.drive();
        next_tts(&mut h, id::NAVI_TTS_END).await;
        assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 320);
        if listen {
            h.drive();
            h.peer.expect(id::MIC_RECOG_START).await;
        }
    }
}

#[tokio::test]
async fn call_preempts_pending_reply_before_more_pcm() {
    let mut h = reply().await;
    h.mode(SpeechMode::None);
    h.link.push_speech(5, &[132; 320]);
    let (mut call, mut pcm) = h.player(12, Role::Telephony, 16000);
    pcm.write(&[77; 320]);
    call.on_event(AudioPlayerEvent::Start);
    h.drive();
    next_tts(&mut h, id::NAVI_TTS_END).await;
    next_tts(&mut h, id::NAVI_TTS_INIT).await;
    h.link.push_speech(5, &[133; 320]);
    h.drive();
    assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 77i16.to_le_bytes().repeat(320));
    call.on_event(AudioPlayerEvent::Stop);
    h.drive();
    next_tts(&mut h, id::NAVI_TTS_END).await;
    h.call_done().await;
    assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 640);
}

#[tokio::test]
async fn none_before_first_pcm_still_accepts_the_current_reply() {
    let mut h = ch4().await;
    h.listen(5).await;
    h.mode(Speaking);
    h.mode(SpeechMode::None);
    h.drive();
    h.peer.expect(id::MIC_RECORD_END).await;
    h.peer.expect(id::MODULE_STATUS).await;
    h.link.push_speech(5, &[77; 320]);
    h.link.stop_speech(5, true);
    h.drive();
    next_tts(&mut h, id::NAVI_TTS_INIT).await;
    assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 77i16.to_le_bytes().repeat(320));
    next_tts(&mut h, id::NAVI_TTS_END).await;
}

#[tokio::test]
async fn replacing_the_player_or_phone_never_replays_a_pending_reply() {
    for phone in [1, 2] {
        let mut h = reply().await;
        h.mode(SpeechMode::None);
        h.link.push_speech(5, &[132; 320]);
        h.link.record_phone(phone);
        h.link.open_speech(phone, 6, PcmFormat::MICROPHONE);
        h.drive();
        next_tts(&mut h, id::NAVI_TTS_END).await;
        h.link.push_speech(5, &[133; 320]);
        h.link.stop_speech(5, true);
        for mode in [Listen, Speaking] {
            h.link.speech_mode(
                phone,
                SpeechState {
                    entity: EntityEnum::Controller,
                    mode,
                },
            );
        }
        h.link.push_speech(6, &[77; 320]);
        h.link.stop_speech(6, true);
        h.drive();
        next_tts(&mut h, id::NAVI_TTS_INIT).await;
        assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 77i16.to_le_bytes().repeat(320));
        next_tts(&mut h, id::NAVI_TTS_END).await;
    }
}

#[tokio::test]
async fn disconnect_forgets_pending_ch4_audio_and_deadline() {
    let mut h = reply().await;
    h.mode(SpeechMode::None);
    h.link.push_speech(5, &[132; 320]);
    let handle = h.link.session().unwrap();
    drop(h.peer);
    tokio::time::timeout(Duration::from_secs(2), handle.closed())
        .await
        .unwrap();
    h.peer = Peer::connect(&h.link).await;
    h.link.push_speech(5, &[133; 320]);
    h.drive();
    assert!(!h.link.owns_voice(SIRI));
    assert!(h.link.arbiter().voice().ch4_tail_deadline.is_none());
    assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 640);
}

#[tokio::test]
async fn gap_while_still_speaking_can_restart_ch4() {
    let mut h = reply().await;
    next_tts(&mut h, id::NAVI_TTS_END).await;
    h.link.push_speech(5, &[132; 320]);
    h.drive();
    next_tts(&mut h, id::NAVI_TTS_INIT).await;
    assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 132i16.to_le_bytes().repeat(320));
}

#[tokio::test]
async fn assistant_tts_uses_the_configured_mono_sample_rate() {
    let mut h = Hu::configured(Config {
        siri_reply_channel: SiriReplyChannel::Ch4,
        ch4_sample_rate: 24000,
        ..Default::default()
    })
    .await;
    let (mut player, mut pcm) = h.player(5, Role::Speech, 24000);
    h.mode(Listen);
    h.mode(Speaking);
    pcm.write(&[33; 480]);
    player.on_event(AudioPlayerEvent::Stop);
    h.drive();
    assert_eq!(
        next_tts(&mut h, id::NAVI_TTS_INIT).await.body,
        openlife_md::proto::media_init(24000, 1)
    );
    assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 33i16.to_le_bytes().repeat(480));
    next_tts(&mut h, id::NAVI_TTS_END).await;
}

#[tokio::test]
async fn idle_during_tts_does_not_complete_an_assistant_end() {
    let mut h = reply().await;
    let start = Instant::now();
    h.link.stop_speech(5, true);
    h.drive();
    h.mode(SpeechMode::None);
    h.link.voice_released();
    tokio::time::sleep(Duration::from_millis(550)).await;
    h.drive();
    assert!(h.link.owns_voice(SIRI));
    assert!(!h.link.arbiter().voice().ending_assistant);
    next_tts(&mut h, id::NAVI_TTS_END).await;
    assert!(start.elapsed() >= Duration::from_millis(1450));
    wait_for_exit(&mut h, 350).await;
}

async fn wait_for_exit(h: &mut Hu, ms: u64) {
    tokio::time::timeout(Duration::from_millis(ms), async {
        loop {
            h.drive();
            if !h.link.owns_voice(SIRI) && !h.link.arbiter().voice().ending_assistant {
                return;
            }
            h.link.arbiter().changed().await;
        }
    })
    .await
    .expect("assistant release");
}

#[tokio::test]
async fn empty_reply_waits_for_confirmation_and_exit_debounce() {
    for expire in [true, false] {
        let mut h = ch4().await;
        h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
        h.mode(Listen);
        h.mode(Speaking);
        h.link.stop_speech(5, true);
        let start = Instant::now();
        h.drive();
        assert_eq!(h.link.arbiter().voice().ch4_pending_ends, 1);
        if expire {
            h.link.arbiter().voice().ch4_exit_until = Some(Instant::now());
        }
        h.drive();
        assert!(h.link.owns_voice(SIRI));
        wait_for_exit(&mut h, 900).await;
        if !expire {
            assert!(start.elapsed() >= Duration::from_millis(500));
        }
    }
}

#[tokio::test]
async fn ch4_reuses_the_open_prompt_then_listening_interrupts_it() {
    let mut h = reply().await;
    h.link.stop_speech(5, true);
    h.drive();
    h.mode(SpeechMode::None);
    h.link.open_speech(1, 6, PcmFormat::MICROPHONE);
    h.drive();
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.mode(Speaking);
    h.link.push_speech(6, &[132; 320]);
    h.link.stop_speech(6, true);
    h.drive();
    assert_eq!(next_tts(&mut h, id::NAVI_TTS_DATA).await.body, 132i16.to_le_bytes().repeat(320));
    h.mode(SpeechMode::None);
    h.link.open_speech(1, 7, PcmFormat::MICROPHONE);
    h.mode(Listen);
    h.drive();
    assert!(!h.link.arbiter().voice().ending_assistant);
    h.link.speech_microphone(7, Some(&mut [0; 160]));
    h.drive();
    tokio::time::timeout(Duration::from_millis(450), async {
        next_tts(&mut h, id::NAVI_TTS_END).await;
        h.peer.expect(id::MIC_RECOG_START).await;
    })
    .await
    .unwrap();
    assert_eq!(h.link.arbiter().voice().assistant_releases, 0);
}

#[tokio::test]
async fn full_fifo_preserves_short_reply_and_reopened_player_clock() {
    for (reopen, fill) in [(false, 5), (false, 6), (true, 6)] {
        let mut h = ch4().await;
        h.link.open_speech(1, 5, PcmFormat::MICROPHONE);
        h.mode(Listen);
        h.mode(Speaking);
        h.link.push_speech(5, &[131; 320]);
        h.link.stop_speech(5, true);
        for _ in 0..fill {
            h.link
                .send_command(HostCommand::Navigation(openlife_md::HostNavigation::SourceChanged))
                .unwrap();
        }
        h.drive();
        assert_eq!(h.link.audio(Role::Speech).full.load(Ordering::Relaxed), 1);
        if reopen {
            h.link.open_speech(1, 6, PcmFormat::MICROPHONE);
            h.link.push_speech(6, &[132; 320]);
            h.link.stop_speech(6, true);
        }
        tokio::task::yield_now().await;
        h.drive();
        next_tts(&mut h, id::NAVI_TTS_INIT).await;
        let first = next_tts(&mut h, id::NAVI_TTS_DATA).await;
        assert_eq!(first.body, 131i16.to_le_bytes().repeat(320));
        if reopen {
            h.drive();
            let second = next_tts(&mut h, id::NAVI_TTS_DATA).await;
            assert_eq!(second.body, 132i16.to_le_bytes().repeat(320));
            assert_eq!(second.timestamp_ms, Some(0));
        }
        next_tts(&mut h, id::NAVI_TTS_END).await;
        assert_eq!(h.link.audio(Role::Speech).dropped.load(Ordering::Relaxed), 0);
    }
}
