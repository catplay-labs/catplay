use super::*;
use crate::config::TelephonyMode;
use crate::diagnostics::Diagnostics;
use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};

#[tokio::test]
async fn stopped_call_waits_for_release_even_after_microphone_goes_inactive() {
    let link = CarManager::new(Config {
        telephony_mode: TelephonyMode::DuplexCh4Ch5,
        ..Default::default()
    });
    use openlife_md::service as id;
    let mut peer = crate::proxy_rpc::car_manager::peer::Peer::connect(&link).await;
    link.record_phone(1);
    // Simulate an admitted End, with OpenLife still completing the turn.
    link.arbiter().voice().mic.releasing = true;
    link.audio_state(false, false);
    let format = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    let mut player = Player::new(link.clone(), 1, 9, Role::Telephony, format, Monitor::new(Diagnostics::new()));
    let (mut producer, consumer) = RingBuffer::spsc(4096);
    player.init(consumer, format).unwrap();
    producer.write(&[71; 330]);
    player.on_event(AudioPlayerEvent::Stop);
    link.arbiter().changed().await;
    link.drive_audio().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.expect(id::NAVI_TTS_INIT))
            .await
            .is_err()
    );
    link.voice_released();
    tokio::time::timeout(Duration::from_millis(100), link.arbiter().changed())
        .await
        .unwrap();
    link.drive_audio().unwrap();
    peer.expect(id::NAVI_TTS_INIT).await;
    link.drive_audio().unwrap();
    for (time, count) in [(0, 320), (20, 10)] {
        let packet = peer.expect(id::NAVI_TTS_DATA).await;
        assert_eq!(packet.timestamp_ms, Some(time));
        assert_eq!(&packet.body[..2 * count], 71i16.to_le_bytes().repeat(count));
        assert!(packet.body[2 * count..].iter().all(|&byte| byte == 0));
    }
    peer.expect(id::NAVI_TTS_END).await;
    assert_eq!(peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(2, 0));
    assert_eq!(peer.expect(id::MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
    tokio::time::timeout(Duration::from_secs(1), async {
        while link.arbiter().voice().calls.busy() {
            link.arbiter().changed().await;
        }
    })
    .await
    .expect("MD released TTS call");
}
