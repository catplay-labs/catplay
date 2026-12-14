use super::*;
use crate::diagnostics::Diagnostics;
use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};

#[tokio::test]
async fn stopped_call_waits_for_release_even_after_microphone_goes_inactive() {
    let link = CarManager::new(Config {
        telephony_mode: TelephonyMode::DuplexCh4Ch5,
        ..Default::default()
    });
    link.record_phone(1);
    link.0.ready.store(true, Ordering::Release);
    link.0.video_ready.store(true, Ordering::Release);
    let mut navi = link.0.outlet.take_navi().unwrap();
    // Simulate an admitted End, with OpenLife still completing the turn.
    link.arbiter().voice().releasing = true;
    link.audio_state(false, false);
    let format = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    let mut player = Player::new(link.clone(), 1, 9, Role::Telephony, format, Monitor::new(Diagnostics::new()));
    let (mut producer, consumer) = RingBuffer::spsc(4096);
    player.init(consumer, format).unwrap();
    producer.write(&[71; 330]);
    player.on_event(AudioPlayerEvent::Stop);
    link.arbiter().changed().await;
    link.drive_audio().unwrap();
    assert!(navi.is_empty());
    link.voice_released();
    tokio::time::timeout(Duration::from_millis(100), link.arbiter().changed())
        .await
        .unwrap();
    link.drive_audio().unwrap();
    assert!(matches!(navi.try_recv(), Ok(Navi::Format { .. })));
    for (time, count) in [(0, 320), (20, 10)] {
        let Navi::Pcm { timestamp_ms, data } = navi.try_recv().unwrap() else {
            panic!("missing call PCM")
        };
        assert_eq!(timestamp_ms, time);
        assert_eq!(&data[..2 * count], 71i16.to_le_bytes().repeat(count));
        assert!(data[2 * count..].iter().all(|&byte| byte == 0));
    }
    assert!(matches!(navi.try_recv(), Ok(Navi::Ended)));
    assert!(navi.is_empty());
}
