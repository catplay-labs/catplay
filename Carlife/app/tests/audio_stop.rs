use super::*;
use crate::{audio::audio_proxy::Player, diagnostics::Diagnostics};
use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer, RingProducer};
use openlife_md::service as id;
fn player(link: &CarManager, id: u64, role: Role) -> (Player, RingProducer<i16>) {
    let format = AudioStreamBasicDescription::fill_pcm(48000, 16, 16, 2, false);
    let mut player = Player::new(link.clone(), 1, id, role, format, Monitor::new(Diagnostics::new()));
    let (producer, consumer) = RingBuffer::spsc(16384);
    player.init(consumer, format).unwrap();
    (player, producer)
}
fn fixture() -> CarManager {
    let link = CarManager::new(Config::default());
    link.record_phone(1);
    link.0.ready.store(true, Ordering::Release);
    link.0.video_ready.store(true, Ordering::Release);
    link
}
#[test]
fn completed_media_before_start_keeps_all_pcm_and_orders_stop_after_tail() {
    let link = fixture();
    let mut media = link.0.outlet.take_media().unwrap();
    let (mut p, mut pcm) = player(&link, 1, Role::Media);
    pcm.write(&[123; 9600]);
    p.on_event(AudioPlayerEvent::AddedDataToRing);
    assert!(media.is_empty());
    p.on_event(AudioPlayerEvent::Stop);
    assert!(matches!(media.try_recv().unwrap().1, Music::Format { rate: 48000, channels: 2 }));
    let mut bytes = vec![];
    while let Music::Pcm { data, .. } = media.try_recv().unwrap().1 {
        bytes.extend(data);
    }
    assert_eq!(bytes.len(), 5 * 4096);
    assert_eq!(&bytes[..19200], 123i16.to_le_bytes().repeat(9600));
    assert!(bytes[19200..].iter().all(|&b| b == 0));
    assert!(media.is_empty());
}
#[test]
fn consecutive_short_clips_and_split_stereo_frame_finish_once() {
    let link = fixture();
    let mut media = link.0.outlet.take_media().unwrap();
    for n in 1..=2 {
        let (mut p, mut pcm) = player(&link, n, Role::Media);
        pcm.write(&[n as i16; 3]);
        p.on_event(AudioPlayerEvent::Stop);
    }
    for n in 1..=2 {
        assert!(matches!(media.try_recv(), Ok((_, Music::Format { .. }))));
        let Music::Pcm { data, timestamp_ms } = media.try_recv().unwrap().1 else {
            panic!()
        };
        assert_eq!(timestamp_ms, 0);
        assert_eq!(&data[..8], &[n, 0, n, 0, n, 0, 0, 0]);
        assert!(matches!(media.try_recv(), Ok((_, Music::Ended))));
    }
    assert!(media.is_empty());
}
#[test]
fn preemption_closes_navigation_and_stale_drop_cannot_stop_alert() {
    let link = fixture();
    let mut navi = link.0.outlet.take_navi().unwrap();
    let (mut nav, mut a) = player(&link, 1, Role::Nav);
    let (mut alert, mut b) = player(&link, 2, Role::Alert);
    a.write(&[1; 1920]);
    nav.on_event(AudioPlayerEvent::Start);
    b.write(&[2; 1920]);
    alert.on_event(AudioPlayerEvent::Start);
    drop(nav);
    drop(alert);
    for _ in 0..2 {
        assert!(matches!(navi.try_recv(), Ok(Navi::Format { .. })));
        assert!(matches!(navi.try_recv(), Ok(Navi::Pcm { .. })));
        assert!(matches!(navi.try_recv(), Ok(Navi::Ended)));
    }
    assert!(navi.is_empty());
    assert!(link.owns_voice(0));
}
#[test]
fn repeated_record_and_screen_stop_preserve_music_but_replacement_retires_it() {
    let link = fixture();
    let mut media = link.0.outlet.take_media().unwrap();
    let (mut p, mut pcm) = player(&link, 1, Role::Media);
    pcm.write(&[41; 2048]);
    p.on_event(AudioPlayerEvent::Start);
    link.phone_screen_started(1, 1);
    link.record_phone(1);
    link.phone_screen_stopped(1, 1);
    assert_eq!(media.len(), 2);
    link.record_phone(2);
    pcm.write(&[72; 2048]);
    p.on_event(AudioPlayerEvent::AddedDataToRing);
    drop(p);
    assert!(matches!(media.try_recv(), Ok((_, Music::Format { .. }))));
    assert!(matches!(media.try_recv(),Ok((_, Music::Pcm{data,..})) if data[0]==41));
    assert!(matches!(media.try_recv(), Ok((_, Music::Ended))));
    assert!(media.is_empty());
}
#[test]
fn stalled_openlife_media_preserves_end_and_next_format_at_capacity() {
    let link = fixture();
    let mut media = link.0.outlet.take_media().unwrap();
    let (mut p, mut pcm) = player(&link, 1, Role::Media);
    pcm.write(&[1; 14336]);
    p.on_event(AudioPlayerEvent::Start);
    for _ in 0..4 {
        pcm.write(&[1; 5 * 2048]);
        p.on_event(AudioPlayerEvent::AddedDataToRing);
    }
    assert_eq!(media.len(), 28);
    p.on_event(AudioPlayerEvent::Stop);
    let (mut next, mut samples) = player(&link, 2, Role::Media);
    samples.write(&[2; 2048]);
    next.on_event(AudioPlayerEvent::Start);
    assert!(matches!(media.try_recv(), Ok((_, Music::Format { .. }))));
    for _ in 0..27 {
        assert!(matches!(media.try_recv(), Ok((_, Music::Pcm { .. }))));
    }
    assert!(matches!(media.try_recv(), Ok((_, Music::Ended))));
    assert!(matches!(media.try_recv(), Ok((_, Music::Format { rate: 48000, channels: 2 }))));
    assert!(media.is_empty());
}

#[tokio::test]
async fn consecutive_short_clips_reach_the_honda_session_with_tail_stop_and_fresh_init() {
    let link = CarManager::new(Config::default());
    let mut hu = crate::proxy_rpc::car_manager::peer::Peer::connect(&link).await;
    link.record_phone(1);
    for n in 1..=2 {
        let (mut clip, mut pcm) = player(&link, n, Role::Media);
        pcm.write(&[n as i16; 3]);
        clip.on_event(AudioPlayerEvent::Stop);
    }
    for n in 1..=2 {
        for expected in [id::MEDIA_INIT, id::MEDIA_STOP, id::MEDIA_INIT, id::MEDIA_DATA, id::MEDIA_STOP] {
            let message = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    let message = hu.next().await;
                    if message.service_type >> 16 == 3 {
                        return message;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(message.service_type, expected);
            if expected == id::MEDIA_DATA {
                assert_eq!(message.timestamp_ms, Some(0));
                assert_eq!(message.body.len(), 4096);
                assert_eq!(&message.body[..6], &[n, 0, n, 0, n, 0]);
                assert!(message.body[6..].iter().all(|&b| b == 0));
            }
        }
    }
}

#[test]
fn reconnect_discards_unstarted_music_before_playing_new_pcm() {
    let link = fixture();
    let mut media = link.0.outlet.take_media().unwrap();
    let (mut music, mut samples) = player(&link, 1, Role::Media);
    samples.write(&[11; 2048]);
    music.on_event(AudioPlayerEvent::AddedDataToRing);
    link.reset_speech();
    samples.write(&[42; 2048]);
    music.on_event(AudioPlayerEvent::Start);
    assert!(matches!(media.try_recv(), Ok((_, Music::Format { .. }))));
    let Music::Pcm { data, .. } = media.try_recv().unwrap().1 else {
        panic!()
    };
    assert_eq!(data[0], 42);
}

#[test]
fn navigation_sends_variable_chunks_without_padding_while_alert_pads_twenty_ms() {
    let link = fixture();
    let mut navi = link.0.outlet.take_navi().unwrap();
    let fmt = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    for (id, role, expected_bytes, expected_padded) in [(1, Role::Nav, 200usize, 0u64), (2, Role::Alert, 640usize, 220u64)] {
        let mut p = Player::new(link.clone(), 1, id, role, fmt, Monitor::new(Diagnostics::new()));
        let (mut pcm, rx) = RingBuffer::spsc(4096);
        p.init(rx, fmt).unwrap();
        pcm.write(&[id as i16; 100]);
        p.on_event(AudioPlayerEvent::Stop);
        assert!(matches!(navi.try_recv(), Ok(Navi::Format { rate: 16000, channels: 1 })));
        let Ok(Navi::Pcm { timestamp_ms, data }) = navi.try_recv() else {
            panic!("expected Navi::Pcm for {role:?}");
        };
        assert_eq!(timestamp_ms, 0);
        assert_eq!(data.len(), expected_bytes);
        assert!(matches!(navi.try_recv(), Ok(Navi::Ended)));
        assert_eq!(link.audio(role).padded.load(Ordering::Relaxed), expected_padded);
    }
    let mut p = Player::new(link.clone(), 1, 3, Role::Nav, fmt, Monitor::new(Diagnostics::new()));
    let (mut pcm, rx) = RingBuffer::spsc(8192);
    p.init(rx, fmt).unwrap();
    pcm.write(&[3; 6000]);
    p.on_event(AudioPlayerEvent::Stop);
    assert!(matches!(navi.try_recv(), Ok(Navi::Format { rate: 16000, channels: 1 })));
    assert!(matches!(navi.try_recv(), Ok(Navi::Pcm { timestamp_ms: 0, data }) if data.len() == 10_240));
    assert!(matches!(navi.try_recv(), Ok(Navi::Pcm { timestamp_ms: 320, data }) if data.len() == 1760));
    assert!(matches!(navi.try_recv(), Ok(Navi::Ended)));
    assert!(navi.is_empty());
}
