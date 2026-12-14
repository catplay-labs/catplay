use super::*;
use crate::config::Config;
use crate::config::TelephonyMode;
use catplay_carplay::audio::RingBuffer;

async fn wait_requested(link: &CarManager, expected: bool) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while link.microphone_requested() != expected {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("recorder request transition");
}

#[tokio::test]
async fn recorder_pause_resume_and_cancellation_release_the_live_request() {
    let link = CarManager::new(Config {
        telephony_mode: TelephonyMode::DuplexCh4Ch5,
        ..Config::default()
    });
    link.record_phone(1);
    let (producer, _consumer) = RingBuffer::<i16>::spsc(65536);
    let control = AudioRecorderControl::default();
    let task = tokio::spawn(record_microphone(
        link.clone(),
        1,
        1,
        Role::Telephony,
        AudioStreamBasicDescription::fill_pcm(24000, 16, 16, 1, false),
        control.clone(),
        producer,
    ));
    wait_requested(&link, true).await;
    control.pause();
    wait_requested(&link, false).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!link.microphone_requested());
    control.start();
    wait_requested(&link, true).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!link.microphone_requested());
}

#[tokio::test]
async fn an_unsupported_negotiated_format_cannot_arm_the_hu_recorder() {
    let link = CarManager::new(Config::default());
    let (producer, _consumer) = RingBuffer::<i16>::spsc(4096);
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        record_microphone(
            link.clone(),
            1,
            1,
            Role::Speech,
            AudioStreamBasicDescription::fill_pcm(24000, 16, 16, 3, false),
            AudioRecorderControl::default(),
            producer,
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        result
            .unwrap_err()
            .downcast_ref::<lycarplay_carlife_audio::PcmError>(),
        Some(lycarplay_carlife_audio::PcmError::UnsupportedFormat(PcmFormat { channels: 3, .. }))
    ));
    assert!(!link.microphone_requested());
}

#[tokio::test]
async fn default_telephony_produces_only_silence_without_requesting_the_hu_microphone() {
    let link = CarManager::new(Config::default());
    let (producer, mut consumer) = RingBuffer::<i16>::spsc(65536);
    let task = tokio::spawn(record_microphone(
        link.clone(),
        1,
        1,
        Role::Telephony,
        AudioStreamBasicDescription::fill_pcm(24000, 16, 16, 1, false),
        AudioRecorderControl::default(),
        producer,
    ));
    let mut samples = [1; 720];
    tokio::time::timeout(Duration::from_secs(1), async {
        while consumer.stat().readable < samples.len() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("three 10 ms telephony blocks");
    consumer.read(&mut samples).unwrap();
    assert!(samples.iter().all(|&sample| sample == 0));
    assert!(!link.microphone_requested());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!link.microphone_requested());
}

#[tokio::test(flavor = "current_thread")]
async fn siri_tcp_recorder_keeps_10ms_silence_during_reply_and_releases_after_abort() {
    use crate::config::SiriReplyChannel;
    for channel in [SiriReplyChannel::Ch5, SiriReplyChannel::Ch4] {
        tcp_turn(channel).await;
    }
}

async fn tcp_turn(channel: crate::config::SiriReplyChannel) {
    use crate::test_support::TestHu;
    use crate::{
        config::{CarLifeTransport, SiriReplyChannel},
        diagnostics::Diagnostics,
        test_support::{TCP_TEST, renderer},
    };
    use catplay_carplay::{
        carplay_rx::sink::AirPlayServerShared,
        modes::{EntityEnum, SpeechMode, SpeechState},
    };
    use openlife_md::service as id;
    use tokio::sync::{mpsc, watch};

    let _serial = TCP_TEST.lock().await;
    let link = CarManager::with_renderer(
        Config {
            carlife_transport: CarLifeTransport::TcpListen,
            siri_reply_channel: channel,
            ..Config::default()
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
    hu.send(openlife_md::service::HU_STATISTIC_INFO, b"\x22\x0820772104")
        .await;
    hu.send(id::HU_VIDEO_ENCODER_INIT, &[8, 128, 10, 16, 208, 5, 24, 30])
        .await;
    hu.expect(id::VIDEO_ENCODER_INIT_DONE).await;

    let subscribe = &[8, 1, 18, 2, 8, 0];
    hu.send(id::HU_DATA_SUBSCRIBE, subscribe).await;
    hu.expect(id::DATA_SUBSCRIBE_DONE).await;
    hu.send(id::HU_DATA_SUBSCRIBE_START, subscribe).await;
    use openlife_md::{HostCommand, HostNavigation, RouteId};
    let route = RouteId(1);
    link.send_command(HostCommand::Navigation(HostNavigation::RouteStarted(route)))
        .unwrap();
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
    mode(SpeechMode::RecognizingSpeech);
    link.open_speech(1, 2, PcmFormat::MICROPHONE);
    let (producer, mut consumer) = RingBuffer::<i16>::spsc(65536);
    let control = AudioRecorderControl::default();
    let task = tokio::spawn(record_microphone(
        link.clone(),
        1,
        2,
        Role::Speech,
        AudioStreamBasicDescription::fill_pcm(24000, 16, 16, 1, false),
        control.clone(),
        producer,
    ));
    hu.expect(id::MIC_RECOG_START).await;
    hu.send(id::VR_MIC_DATA, &[1; 640]).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while link.microphone().status().provided_samples < 320 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut captured = vec![0; consumer.stat().readable];
    consumer.read(&mut captured).unwrap();
    assert!(captured.contains(&257));

    mode(SpeechMode::Speaking);
    link.push_speech(2, &[111; 320]);
    hu.expect(id::MIC_RECORD_END).await;
    let data = match channel {
        SiriReplyChannel::Ch5 => id::VR_DATA,
        SiriReplyChannel::Ch4 => id::NAVI_TTS_DATA,
    };
    let packet = hu.expect(data).await;
    assert_eq!(packet.body.len(), 640);
    assert_eq!(packet.body[0], 111);
    let count = consumer.stat().readable;
    consumer.read_commit(count);
    tokio::time::timeout(Duration::from_secs(1), async {
        while consumer.stat().readable < 720 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut reply = [1; 720];
    consumer.read(&mut reply).unwrap();
    assert_eq!(reply, [0; 720]);
    mode(SpeechMode::RecognizingSpeech);
    hu.expect(id::MIC_RECOG_START).await;
    let turn = openlife_md::NextTurn {
        action: 1,
        next_turn: 3,
        road_name: "River Road".into(),
        total_distance: 850,
        remaining_distance: 400,
        detail: openlife_md::TurnDetail::TimeSeconds(0),
    };
    link.send_command(HostCommand::Navigation(HostNavigation::TurnChanged(route, turn)))
        .unwrap();
    let turn = hu.expect(id::NEXT_TURN).await;
    assert!(turn.body.windows(5).any(|w| w == b"River"));
    control.pause();
    hu.expect(id::MIC_RECORD_END).await;
    control.start();
    hu.expect(id::MIC_RECOG_START).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    hu.expect(id::MIC_RECORD_END).await;
    shutdown.send_replace(true);
    service.await.unwrap().unwrap();
}

impl Recorder {
    pub(crate) async fn run_test_call(link: CarManager, producer: RingProducer<i16>) -> crate::AppResult<()> {
        record_microphone(
            link,
            1,
            12,
            Role::Telephony,
            AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false),
            AudioRecorderControl::default(),
            producer,
        )
        .await
    }
}
