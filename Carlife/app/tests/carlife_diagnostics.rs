use super::*;
use crate::config::Config;
use crate::diagnostics::Diagnostics;
use openlife_md::{
    Chunk, Message, Navi, frame, service as id,
    transport::{Multiplexed, Receiver, Sender, Transport},
};
use openlife_trace::{Diagnostics as Trace, Mode, Role as TraceRole};
use tokio::io::DuplexStream;
use tokio::sync::oneshot;
use tokio::sync::watch;

fn fixture() -> (CarManager, Monitor) {
    let link = CarManager::new(Config::default());
    link.0.ready.store(true, Ordering::Release);
    link.0.video_ready.store(true, Ordering::Release);
    (link, Monitor::new(Diagnostics::new()))
}

use crate::proxy_rpc::car_manager::peer::Peer;
async fn hu_owner(link: CarManager, stop: watch::Receiver<bool>, sample: Option<i16>) -> Vec<Message> {
    let mut hu = Peer::connect(&link).await;
    let mut messages = Vec::new();

    let mut tick = tokio::time::interval(Duration::from_millis(20));
    loop {
        tokio::select! {
          m=hu.next()=>messages.push(m),
          _=tick.tick()=>{
           if *stop.borrow(){break;}
           link.drive_audio().unwrap();
           if link.recording() && let Some(sample)=sample{hu.send(id::VR_MIC_DATA,&sample.to_le_bytes().repeat(320)).await;}
          }
        }
    }
    messages
}

#[test]
fn diagnostic_rejects_absent_hu_and_busy_phone_without_releasing_phone_lease() {
    let (link, monitor) = fixture();
    link.0.ready.store(false, Ordering::Release);
    assert!(
        DiagnosticCapture::begin(&link, &monitor)
            .err()
            .unwrap()
            .to_string()
            .contains("not connected")
    );
    link.0.ready.store(true, Ordering::Release);
    let phone = link.request_microphone();
    assert!(
        DiagnosticCapture::begin(&link, &monitor)
            .err()
            .unwrap()
            .to_string()
            .contains("busy")
    );
    assert!(link.microphone_requested());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    assert!(!link.diagnostic_mic());
    drop(phone);
    assert!(link.claim_voice(11));
    assert!(DiagnosticCapture::begin(&link, &monitor).is_err());
    assert!(link.owns_voice(11));
}

#[test]
fn original_packets_and_rms_survive_bounded_capture_overflow() {
    let (link, monitor) = fixture();
    let capture = DiagnosticCapture::begin(&link, &monitor).unwrap();
    link.arbiter()
        .diagnostic_stats
        .tone_active
        .store(true, Ordering::Release);

    let pcm: Vec<_> = (0..320)
        .flat_map(|i| if i % 2 == 0 { 1000i16 } else { -1000i16 }.to_le_bytes())
        .collect();
    for _ in 0..20 {
        link.receive_microphone(&pcm).unwrap();
    }
    let result = link.arbiter().diagnostic_stats.value();
    assert_eq!(result["ch5_packets"], 20);
    assert_eq!(result["ch5_bytes"], 12_800);
    assert_eq!(result["concurrent_ch5_packets"], 20);
    assert_eq!(result["ch5_rms_s16"], 1000.0);
    assert_eq!(result["capture_dropped_bytes"], 12 * 640);
    assert_eq!(link.arbiter().mic_capture.len(), 8);
    drop(capture);
    assert!(!link.microphone_requested());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
}

#[tokio::test(flavor = "current_thread")]
async fn task_abort_releases_recorder_and_submits_ch4_stop() {
    let (link, monitor) = fixture();
    let mut navi = link.0.outlet.take_navi().unwrap();
    let running = link.clone();
    let task = tokio::spawn(async move {
        let mut capture = DiagnosticCapture::begin(&running, &monitor).unwrap();
        capture.begin_tone().unwrap();
        capture.writer.as_mut().unwrap().push(&[100; 320]).unwrap();
        std::future::pending::<()>().await;
    });
    tokio::task::yield_now().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(!link.diagnostic_mic());
    assert!(!link.microphone_requested());
    assert!(matches!(navi.try_recv().unwrap(), Navi::Format { .. }));
    assert!(matches!(navi.try_recv().unwrap(), Navi::Pcm { .. }));
    assert!(matches!(navi.try_recv().unwrap(), Navi::Ended));
    assert!(link.owns_voice(0));
}

#[tokio::test(flavor = "current_thread")]
async fn http_cancel_drops_pending_microphone_request() {
    let (link, monitor) = fixture();
    let (actions, receiver) = mpsc::channel(1);
    let worker = tokio::spawn(link.clone().diagnostics(receiver, monitor));
    let (reply, result) = oneshot::channel();
    actions
        .send(DiagnosticAction::RecordCh5 { reply })
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(link.microphone_requested());
    drop(result);
    tokio::task::yield_now().await;
    assert!(!link.microphone_requested());
    assert!(!link.diagnostic_mic());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    drop(actions);
    worker.await.unwrap().unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn hud_activates_navigation_before_waiting_for_actual_tbt_start() {
    let (link, _) = fixture();
    let mut hu = Peer::connect(&link).await;
    let running = link.clone();
    let task = tokio::spawn(async move { running.diagnostic_hud().await });
    let status = hu.expect(id::MODULE_STATUS).await;
    assert_eq!(status.body, [8, 1, 18, 4, 8, 2, 16, 1]);
    assert!(!task.is_finished());
    for id in [id::HU_DATA_SUBSCRIBE, id::HU_DATA_SUBSCRIBE_START] {
        hu.send(id, &[8, 1, 18, 2, 8, 0]).await;
    }
    assert!(task.await.unwrap().unwrap()["subscribed"] == true);
    hu.expect(id::NEXT_TURN).await;
    link.0
        .diagnostic_navigation_until_ms
        .store(1, Ordering::Release);
    for _ in 0..8 {
        link.send_command(HostCommand::Navigation(HostNavigation::RouteStarted(TEST_ROUTE)))
            .unwrap();
    }
    link.expire_diagnostic_hud().unwrap();
    assert_eq!(
        link.0
            .diagnostic_navigation_until_ms
            .load(Ordering::Acquire),
        1
    );
    tokio::task::yield_now().await;
    link.expire_diagnostic_hud().unwrap();
    assert_eq!(
        link.0
            .diagnostic_navigation_until_ms
            .load(Ordering::Acquire),
        0
    );
}

#[tokio::test(flavor = "current_thread")]
async fn duplex_measures_original_ch5_while_queuing_three_seconds_of_1khz_ch4() {
    let (link, monitor) = fixture();
    let (stop, receiver) = watch::channel(false);
    let owner = tokio::spawn(hu_owner(link.clone(), receiver, Some(1234)));
    let result = link.diagnostic_duplex(&monitor).await.unwrap();
    assert_eq!(result["ch4_queued_packets"], 150);
    assert_eq!(result["ch4_queued_samples"], 48_000);
    assert!(result["concurrent_ch5_packets"].as_u64().unwrap() > 100);
    assert_eq!(result["concurrent_ch5_rms_s16"], 1234.0);
    assert_eq!(result["microphone_release_written"], true);
    assert_eq!(result["peer_playback_confirmed"], false);
    assert!(result["observation_ms"].as_u64().unwrap() < 6000);
    assert!(!link.microphone_requested());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    stop.send_replace(true);
    let messages = owner.await.unwrap();
    let samples: Vec<_> = messages
        .iter()
        .filter(|message| message.service_type == id::NAVI_TTS_DATA)
        .flat_map(|message| {
            message
                .body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| i16::from_le_bytes(*bytes))
        })
        .collect();
    assert_eq!(samples.len(), 48_000);
    assert_eq!(
        samples
            .iter()
            .zip(samples.iter().skip(16))
            .filter(|(a, b)| a != b)
            .count(),
        0
    );
    let end = messages
        .iter()
        .position(|message| message.service_type == id::MIC_RECORD_END)
        .unwrap();
    assert_eq!(messages[end + 1].body, [8, 1, 18, 4, 8, 4, 16, 0]);
}

#[tokio::test(flavor = "current_thread")]
async fn duplex_with_no_ch5_returns_measured_error_and_releases_hu() {
    let (link, monitor) = fixture();
    let (stop, receiver) = watch::channel(false);
    let owner = tokio::spawn(hu_owner(link.clone(), receiver, None));
    let error = link
        .diagnostic_duplex(&monitor)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("No Ch5 PCM"));
    assert_eq!(monitor.diagnostics().status()["sections"]["ch4_ch5_duplex"]["ch5_bytes"], 0);
    assert!(!link.microphone_active());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    stop.send_replace(true);
    owner.await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn recording_exports_exactly_five_seconds_of_real_16khz_mono_pcm() {
    let (link, monitor) = fixture();
    let (stop, receiver) = watch::channel(false);
    let owner = tokio::spawn(hu_owner(link.clone(), receiver, Some(-2345)));
    let bytes = link.diagnostic_record(&monitor).await.unwrap();
    assert_eq!(bytes.len(), 160_044);
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[8..16], b"WAVEfmt ");
    assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 16_000);
    assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1);
    assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16);
    assert!(
        bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .all(|sample| i16::from_le_bytes(*sample) == -2345)
    );
    assert!(!link.microphone_requested());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    stop.send_replace(true);
    let messages = owner.await.unwrap();
    assert!(
        !messages
            .iter()
            .any(|message| message.service_type == id::NAVI_TTS_INIT || message.service_type == id::VR_INIT)
    );
}

fn traced_transport(trace: &Trace, link: &CarManager, monitor: &Monitor) -> (impl Receiver, impl Sender, Multiplexed<DuplexStream>) {
    let (md, hu) = tokio::io::duplex(8192);
    let capture = crate::diagnostics::capture::Capture {
        link: link.clone(),
        monitor: monitor.clone(),
    };
    let (rx, tx) = trace.wrap(Multiplexed(md), Mode::Usb, capture).split();
    (rx, tx, Multiplexed(hu))
}

async fn transfer(tx: &mut impl Sender, rx: &mut impl Receiver, service: u32, pts_ms: u32, body: &[u8]) {
    let channel = service >> 16;
    let chunk = Chunk {
        channel,
        body: frame::encode(channel, service, pts_ms, body),
    };
    let ((), received) = tokio::try_join!(tx.send(chunk), rx.recv()).unwrap();
    assert_eq!(received.unwrap().channel, channel);
}

#[tokio::test(flavor = "current_thread")]
async fn manual_handshake_is_bounded_and_available_with_debug_disabled() {
    let (link, monitor) = fixture();
    let trace = Trace::new(TraceRole::Md);
    let (mut rx, _tx, mut hu) = traced_transport(&trace, &link, &monitor);
    transfer(&mut hu, &mut rx, id::HU_PROTOCOL_VERSION, 0, &[8, 2, 16, 0]).await;
    for _ in 0..30 {
        transfer(&mut hu, &mut rx, id::HU_INFO, 0, &[0xff; 4096]).await;
    }
    let status = monitor.diagnostics().status();
    assert_eq!(status["debug_mode"], false);
    let handshake = trace.handshake().unwrap();
    assert_eq!(handshake["frames"][0]["id"], id::HU_PROTOCOL_VERSION);
    assert_eq!(handshake["frames"][0]["direction"], "hu_to_md");
    assert!(handshake["omitted"].as_u64().unwrap() > 0);
    assert!(status["rings"]["protocol"].is_null());
}

#[tokio::test(flavor = "current_thread")]
async fn recording_without_pcm_times_out_without_a_wav_or_recorder_latch() {
    let (link, monitor) = fixture();
    let (stop, receiver) = watch::channel(false);
    let owner = tokio::spawn(hu_owner(link.clone(), receiver, None));
    let started = Deadline::now();
    let error = link
        .diagnostic_record(&monitor)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("No Ch5 PCM"));
    assert!(started.elapsed() < Duration::from_millis(6500));
    assert!(!link.microphone_requested());
    assert!(!link.diagnostic_mic());
    assert!(!link.microphone_active());
    assert!(!link.owns_voice(DIAGNOSTIC_VOICE));
    stop.send_replace(true);
    owner.await.unwrap();
}

#[test]
fn active_diagnostic_samples_do_not_enter_the_call_fifo() {
    let (link, monitor) = fixture();
    link.record_phone(1);
    let capture = DiagnosticCapture::begin(&link, &monitor).unwrap();
    link.audio_state(true, false);

    link.receive_microphone(&[1; 640]).unwrap();
    let _call = link.request_microphone();
    assert_eq!(link.arbiter().mic_capture.len(), 1);
    assert_eq!(link.microphone().status().queued_samples, 0);
    assert!(!link.call_microphone(1, &mut [0; 160]));
    assert!(capture.check().is_err());
    drop(capture);
    link.receive_microphone(&[2; 640]).unwrap();
    assert!(!link.call_microphone(1, &mut [0; 160]));
    assert_eq!(link.microphone().status().queued_samples, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn manual_main_audio_recovery_rejects_disconnected_and_in_call_sessions() {
    let (link, monitor) = fixture();
    let err = link
        .diagnostic_recover_main_audio(&monitor, crate::config::MainAudioRecoveryAction::Take)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("未连接 CarPlay"), "{err}");

    link.record_phone(1);
    link.phone_call_mode(1, true);
    let err = link
        .diagnostic_recover_main_audio(&monitor, crate::config::MainAudioRecoveryAction::Take)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("通话中"), "{err}");
}

#[path = "audio_probes.rs"]
mod audio_probes;

#[path = "timeline_anchors.rs"]
mod timeline_anchors;
