use super::*;
use crate::{audio::audio_proxy::Recorder, config::TelephonyMode};
use AudioPlayerEvent::{AddedDataToRing, Start, Stop};
async fn setup() -> Hu {
    Hu::configured(Config {
        telephony_mode: TelephonyMode::DuplexCh3Ch5,
        ..Default::default()
    })
    .await
}
#[tokio::test]
async fn interrupted_music_resumes_with_fresh_clock_and_late_call_stop_is_harmless() {
    let mut hu = setup().await;
    let (mut music, mut m) = hu.player(1, Role::Media, 16000);
    m.write(&[11; 640]);
    music.on_event(Start);
    hu.peer.expect(id::MEDIA_DATA).await;
    let (mut call, mut c) = hu.player(2, Role::Telephony, 16000);
    c.write(&[77; 640]);
    call.on_event(Start);
    hu.drive();
    hu.peer.expect(id::MEDIA_STOP).await;
    assert_eq!(hu.peer.expect(id::MEDIA_INIT).await.body, openlife_md::proto::media_init(48000, 2));
    hu.drive();
    let data = hu.peer.expect(id::MEDIA_DATA).await;
    assert_eq!(&data.body[12..], 77i16.to_le_bytes().repeat(1914));
    m.write(&[22; 640]);
    music.on_event(AddedDataToRing);
    call.on_event(Stop);
    hu.drive();
    let tail = hu.peer.expect(id::MEDIA_DATA).await;
    assert_eq!(tail.timestamp_ms, Some(20));
    assert_eq!(tail.body, 77i16.to_le_bytes().repeat(1920));
    hu.peer.expect(id::MEDIA_STOP).await;
    hu.call_done().await;
    drop(call);
    m.write(&[33; 640]);
    music.on_event(AddedDataToRing);
    let data = hu.peer.expect(id::MEDIA_DATA).await;
    assert_eq!(data.timestamp_ms, Some(0));
    assert_eq!(&data.body[12..], 33i16.to_le_bytes().repeat(2042));
}
#[tokio::test]
async fn ordinary_call_uses_real_recorder_and_releases_siri() {
    let mut hu = setup().await;
    hu.listen(5).await;
    let (mut call, mut c) = hu.player(12, Role::Telephony, 16000);
    c.write(&[77; 640]);
    call.on_event(Start);
    let (producer, mut consumer) = RingBuffer::spsc(16384);
    let task = tokio::spawn(Recorder::run_test_call(hu.link.clone(), producer));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !hu.link.microphone_requested() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    hu.drive();
    hu.drive();
    hu.peer.expect(id::MIC_RECORD_END).await;
    hu.peer.expect(id::MODULE_STATUS).await;
    hu.drive();
    hu.peer.expect(id::MIC_RECOG_START).await;
    hu.peer.send(id::VR_MIC_DATA, &[1; 640]).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while hu.link.microphone().status().provided_samples < 320 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut samples = vec![0; consumer.stat().readable];
    consumer.read(&mut samples).unwrap();
    assert!(samples.contains(&257));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    call.on_event(Stop);
    hu.drive();
    hu.peer.expect(id::MIC_RECORD_END).await;
}

#[tokio::test]
async fn configured_600ms_call_startup_reaches_md_without_truncation() {
    let mut config = Config {
        telephony_mode: TelephonyMode::DuplexCh3Ch5,
        ..Default::default()
    };
    config.playback.telephony_start_ms = 600;
    let mut hu = Hu::configured(config).await;
    let (mut call, mut pcm) = hu.player(2, Role::Telephony, 16000);
    for n in 1..=30 {
        pcm.write(&[n; 320]);
    }
    call.on_event(AddedDataToRing);
    call.on_event(Stop);
    hu.drive();
    hu.peer.expect(id::MEDIA_INIT).await;
    for n in 1i16..=30 {
        if n % 2 == 1 {
            hu.drive();
        }
        let packet = hu.peer.expect(id::MEDIA_DATA).await;
        assert_eq!(packet.timestamp_ms, Some((n as u32 - 1) * 20));
        assert_eq!(&packet.body[12..], n.to_le_bytes().repeat(1914));
    }
    hu.peer.expect(id::MEDIA_STOP).await;
    hu.call_done().await;
    assert_eq!(
        hu.link
            .audio(Role::Telephony)
            .dropped
            .load(Ordering::Relaxed),
        0
    );
}
