use super::*;
use crate::{
    config::{CarLifeTransport, Config, SiriReplyChannel, TelephonyMode},
    diagnostics::Diagnostics,
    test_support::{TCP_TEST, TestHu, renderer},
};
use catplay_carplay::{
    audio::RingBuffer,
    carplay_rx::sink::AirPlayServerShared,
    modes::{EntityEnum, SpeechMode, SpeechState},
};
use openlife_md::service as id;
use tokio::sync::{mpsc, watch};

#[tokio::test(flavor = "current_thread")]
async fn ch5_playback_and_live_microphone_overlap_for_calls_and_siri() {
    let _serial = TCP_TEST.lock().await;
    for honda in [false, true] {
        for role in [Role::Telephony, Role::Speech] {
            run_turn(role, honda).await;
        }
    }
}

async fn run_turn(role: Role, honda: bool) {
    let (telephony_mode, siri_reply_channel) = match role {
        Role::Telephony => (TelephonyMode::DuplexCh5, SiriReplyChannel::default()),
        Role::Speech => (TelephonyMode::default(), SiriReplyChannel::Ch5Duplex),
        _ => unreachable!(),
    };
    let link = CarManager::with_renderer(
        Config {
            carlife_transport: CarLifeTransport::TcpListen,
            telephony_mode,
            siri_reply_channel,
            ..Default::default()
        },
        renderer(),
    );
    let (shutdown, stop) = watch::channel(false);
    let (_actions, actions) = mpsc::channel(4);
    let service_link = link.clone();
    let service = tokio::spawn(async move {
        service_link
            .run(AirPlayServerShared::new(), Monitor::new(Diagnostics::new()), actions, stop)
            .await
    });
    tokio::task::yield_now().await;
    let mut hu = TestHu::connect().await;
    hu.send(id::HU_PROTOCOL_VERSION, &[8, 2, 16, 0]).await;
    if honda {
        hu.send(id::HU_STATISTIC_INFO, b"\x22\x0820772104").await;
    }
    hu.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    hu.expect(id::VIDEO_ENCODER_INIT_DONE).await;
    hu.send(id::HU_VIDEO_ENCODER_START, &[]).await;
    link.record_phone(1);
    let mode = |mode| {
        link.speech_mode(
            1,
            SpeechState {
                entity: EntityEnum::Controller,
                mode,
            },
        )
    };
    let fmt = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    let mut player = Player::new(link.clone(), 1, 2, role, fmt, Monitor::new(Diagnostics::new()));
    if matches!(role, Role::Speech) {
        mode(SpeechMode::RecognizingSpeech);
        player.enable_duplex_speech(1);
    }
    let (mut tx, rx) = RingBuffer::<i16>::spsc(4096);
    player.init(rx, fmt).unwrap();
    let (prod, mut rec) = RingBuffer::<i16>::spsc(65536);
    let task = tokio::spawn(record_microphone(
        link.clone(),
        1,
        2,
        role,
        fmt,
        AudioRecorderControl::default(),
        prod,
    ));
    hu.expect(id::MIC_RECOG_START).await;
    if matches!(role, Role::Speech) {
        mode(SpeechMode::Speaking);
    }
    player.on_event(AudioPlayerEvent::Start);
    for n in 1..=3 {
        tx.write(&[n; 320]);
        player.on_event(AudioPlayerEvent::AddedDataToRing);
        let data = hu.expect(id::VR_DATA).await;
        assert_eq!(data.timestamp_ms, Some((n as u32 - 1) * 20));
        assert_eq!(data.body[..], n.to_le_bytes().repeat(320));
        hu.send(id::VR_MIC_DATA, &[n as u8 + 6; 640]).await;
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let mut pcm = vec![0; rec.stat().readable];
                rec.read(&mut pcm).unwrap();
                if pcm.contains(&((n + 6) * 257)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("expected non-silent mic during VR playback");
    }
    // A trailing None may arrive before the audio task drains the last partial packet.
    tx.write(&[99; 100]);
    player.on_event(AudioPlayerEvent::Stop);
    if matches!(role, Role::Speech) {
        mode(SpeechMode::None);
    }
    let tail = hu.expect(id::VR_DATA).await;
    assert_eq!(tail.timestamp_ms, Some(60));
    assert_eq!(tail.body.len(), 640);
    assert!(tail.body[200..].iter().all(|&b| b == 0));
    assert_eq!(tail.body[..200], 99i16.to_le_bytes().repeat(100));
    if matches!(role, Role::Telephony) {
        assert!(link.microphone_active());
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    if matches!(role, Role::Telephony) {
        hu.expect(id::VR_STOP).await;
        hu.expect(id::MIC_RECORD_END).await;
        assert_eq!(hu.expect(id::VR_MODULE_STATUS).await.body, openlife_md::proto::module_status(4, 0));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        while link.microphone_active() || (matches!(role, Role::Speech) && link.voice_releases() == 0) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(2), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
