use super::*;
use crate::{
    audio::{Role, audio_proxy::Player},
    config::TelephonyMode,
};
use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};
use serde_json::{Value, json};

fn start_call(link: &CarManager, peer: &peer::Peer, id: u64) -> Player {
    let fmt = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    let mut player = Player::new(link.clone(), 1, id, Role::Telephony, fmt, peer.monitor.clone());
    let (mut tx, rx) = RingBuffer::<i16>::spsc(4096);
    player.init(rx, fmt).unwrap();
    tx.write(&[42; 320]);
    player.on_event(AudioPlayerEvent::Start);
    player
}

async fn wait_for_route(link: &CarManager, peer: &peer::Peer, expected: Value) {
    let status = || peer.monitor.diagnostics().status()["sections"]["call"].clone();
    tokio::time::timeout(Duration::from_secs(2), async {
        while status() != expected {
            link.drive_audio().unwrap();
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {expected}, observed {}", status()));
}

#[tokio::test]
async fn saving_a_route_only_changes_the_next_call_on_the_same_connection() {
    use TelephonyMode::*;
    let link = CarManager::new(Config::default());
    let peer = peer::Peer::connect(&link).await;
    link.record_phone(1);
    let modes = [Auto, DuplexCh5, DuplexCh3Ch5, DuplexCh4Ch5, DownlinkOnly, Muted, Auto];
    for (id, pair) in modes.windows(2).enumerate() {
        let mut player = start_call(&link, &peer, id as u64 + 1);
        let mode = if pair[0] == Auto { DownlinkOnly } else { pair[0] };
        let expected = json!({"mode":mode, "overridden": pair[0] != Auto});
        wait_for_route(&link, &peer, expected.clone()).await;
        link.0.next_call.send_replace(pair[1]);
        link.drive_audio().unwrap();
        tokio::task::yield_now().await;
        assert_eq!(peer.monitor.diagnostics().status()["sections"]["call"], expected);
        player.on_event(AudioPlayerEvent::Stop);
        wait_for_route(&link, &peer, Value::Null).await;
    }
}

#[tokio::test]
async fn disconnect_clears_live_selection_without_an_end_callback() {
    let link = CarManager::new(Config::default());
    let peer = peer::Peer::connect(&link).await;
    link.record_phone(1);
    let _player = start_call(&link, &peer, 1);
    wait_for_route(&link, &peer, json!({"mode":"downlink_only", "overridden":false})).await;
    let monitor = peer.monitor.clone();
    let handle = link.session().unwrap();
    drop(peer);
    tokio::time::timeout(Duration::from_secs(2), handle.closed())
        .await
        .unwrap();
    assert!(monitor.diagnostics().status()["sections"]["call"].is_null());
}

#[tokio::test]
async fn saving_after_start_is_queued_does_not_change_the_admitted_route() {
    let link = CarManager::new(Config {
        telephony_mode: TelephonyMode::DuplexCh3Ch5,
        ..Default::default()
    });
    let peer = peer::Peer::connect(&link).await;
    link.record_phone(1);
    let mut player = start_call(&link, &peer, 1);
    // The current-thread runtime cannot consume Start before we yield.
    link.drive_audio().unwrap();
    link.0.next_call.send_replace(TelephonyMode::Muted);
    wait_for_route(&link, &peer, json!({"mode":"duplex_ch3_ch5","overridden":true})).await;
    player.on_event(AudioPlayerEvent::Stop);
    wait_for_route(&link, &peer, Value::Null).await;
}

#[tokio::test]
async fn media_probe_stays_out_of_call_status_and_preserves_a_waiting_auto_call() {
    let link = CarManager::new(Config::default());
    let mut peer = peer::Peer::connect(&link).await;
    link.record_phone(1);
    let (reply, mut result) = tokio::sync::oneshot::channel();
    link.begin_audio_probe(crate::web::AudioProbe::MediaMic, "probe".into(), reply, peer.monitor.clone());
    link.drive_audio().unwrap();
    peer.expect(id::MEDIA_INIT).await;
    peer.expect(id::MIC_RECOG_START).await;
    assert!(peer.monitor.diagnostics().status()["sections"]["call"].is_null());

    let mut player = start_call(&link, &peer, 1);
    // The phone has requested Auto, but Start must wait for the probe's End.
    link.0.next_call.send_replace(TelephonyMode::DuplexCh5);
    wait_for_route(&link, &peer, json!({"mode":"downlink_only","overridden":false})).await;
    assert!(result.try_recv().unwrap().is_err());
    player.on_event(AudioPlayerEvent::Stop);
    wait_for_route(&link, &peer, Value::Null).await;
}

#[tokio::test]
async fn cancelled_call_still_takes_over_a_listening_duplex_assistant() {
    use catplay_carplay::modes::{EntityEnum, SpeechMode, SpeechState};
    let link = CarManager::new(Config {
        siri_reply_channel: crate::config::SiriReplyChannel::Ch5Duplex,
        ..Default::default()
    });
    let mut peer = peer::Peer::connect(&link).await;
    link.record_phone(1);
    link.open_speech(1, 1, lycarplay_carlife_audio::PcmFormat::MICROPHONE);
    link.speech_mode(
        1,
        SpeechState {
            entity: EntityEnum::Controller,
            mode: SpeechMode::RecognizingSpeech,
        },
    );
    link.speech_microphone(1, Some(&mut [0; 160]));
    link.drive_audio().unwrap();
    peer.expect(id::MIC_RECOG_START).await;

    // No reply has opened. Cancelling before the next drive discards all call PCM.
    drop(start_call(&link, &peer, 2));
    wait_for_route(&link, &peer, json!({"mode":"downlink_only","overridden":false})).await;
    peer.expect(id::MIC_RECORD_END).await;
    wait_for_route(&link, &peer, Value::Null).await;
    assert!(!link.microphone_active());
}
