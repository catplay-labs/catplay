use super::*;
use crate::web::AudioProbe::{self, *};
use openlife_md::proto;
use serde_json::Value;
use tokio::task::JoinHandle;

type ResultRx = oneshot::Receiver<AppResult<Value>>;
struct Rig {
    link: CarManager,
    hu: Peer,
    actions: mpsc::Sender<DiagnosticAction>,
    driver: JoinHandle<()>,
    worker: JoinHandle<AppResult<()>>,
}
impl Drop for Rig {
    fn drop(&mut self) {
        self.driver.abort();
        self.worker.abort();
    }
}
impl Rig {
    async fn new() -> Self {
        let link = CarManager::new(Config::default());
        let hu = Peer::connect(&link).await;
        link.record_phone(1);
        let (actions, rx) = mpsc::channel(4);
        let worker = tokio::spawn(link.clone().diagnostics(rx, hu.monitor.clone()));
        let drive = link.clone();
        let driver = tokio::spawn(async move {
            loop {
                drive.arbiter().changed().await;
                drive.drive_audio().unwrap();
            }
        });
        Self {
            link,
            hu,
            actions,
            driver,
            worker,
        }
    }
    async fn start(&self, mode: AudioProbe) -> ResultRx {
        let (reply, rx) = oneshot::channel();
        self.actions
            .send(DiagnosticAction::AudioProbe {
                mode,
                probe_id: "active".into(),
                reply,
            })
            .await
            .unwrap();
        rx
    }
    async fn cancel(&self) {
        let (reply, rx) = oneshot::channel();
        self.actions
            .send(DiagnosticAction::CancelProbe {
                probe_id: "active".into(),
                reply,
            })
            .await
            .unwrap();
        assert_eq!(result(rx).await.unwrap()["stop_requested"], true);
    }
    async fn run(&mut self, mode: AudioProbe) -> (Value, Vec<Message>) {
        let mut rx = self.start(mode).await;
        let mut messages = Vec::new();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        let mut recording = false;
        let data = timeout(Duration::from_secs(9), async {
            loop {
                tokio::select! {
                    biased;
                    m=self.hu.next()=>{
                        if m.service_type==id::MIC_RECOG_START{recording=true;}
                        if m.service_type==id::MIC_RECORD_END{recording=false;}
                        messages.push(m);
                    },
                    r=&mut rx=>break r.unwrap().unwrap(),
                    _=tick.tick()=>{
                        if recording {
                            self.hu.send(id::VR_MIC_DATA,&700i16.to_le_bytes().repeat(320)).await;
                        }
                    }
                }
            }
        })
        .await
        .unwrap();
        assert!(!recording && !self.link.microphone_active() && !self.link.probe_running());
        assert_eq!(data["queued_packets"], 150);
        assert_eq!(data["written_packets"], 150);
        assert_eq!(data["peer_playback_confirmed"], false);
        (data, messages)
    }
}
async fn result(rx: ResultRx) -> AppResult<Value> {
    timeout(Duration::from_secs(3), rx).await.unwrap().unwrap()
}
fn pos(ms: &[Message], service: u32) -> usize {
    ms.iter().position(|m| m.service_type == service).unwrap()
}
fn module(ms: &[Message], n: i32, status: i32) -> usize {
    ms.iter()
        .position(|m| m.service_type == id::MODULE_STATUS && m.body == proto::module_status(n, status))
        .unwrap()
}
#[tokio::test]
async fn media_mic_is_one_stereo_call() {
    let mut rig = Rig::new().await;
    let (r, ms) = rig.run(MediaMic).await;
    let init = pos(&ms, id::MEDIA_INIT);
    assert_eq!(ms[init].body, proto::media_init(48000, 2));
    assert!(module(&ms, 4, 1) < init && init < pos(&ms, id::MIC_RECOG_START));
    assert!(pos(&ms, id::MIC_RECORD_END) < pos(&ms, id::MEDIA_STOP));
    assert_eq!(r["phases"][0]["ch5_rms_s16"], 700.0);
    for (i, m) in ms
        .iter()
        .filter(|m| m.service_type == id::MEDIA_DATA)
        .enumerate()
    {
        assert_eq!(m.timestamp_ms, Some(i as u32 * 20));
        assert_eq!(m.body.len(), 3840);
        assert!(m.body.chunks_exact(4).all(|pair| pair[..2] == pair[2..]));
    }
}
#[tokio::test]
async fn stop_media_closes_mic_and_rejects_parallel_tests() {
    let mut rig = Rig::new().await;
    let rx = rig.start(MediaMic).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    rig.hu.send(id::VR_MIC_DATA, &[0; 640]).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    assert!(result(rig.start(MediaMic).await).await.is_err());
    rig.cancel().await;
    assert!(result(rx).await.is_err());
    rig.hu.expect(id::MIC_RECORD_END).await;
    assert!(!rig.link.microphone_active());
}
#[tokio::test]
async fn real_request_preempts_media_call() {
    let mut rig = Rig::new().await;
    let rx = rig.start(MediaMic).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    let _lease = rig.link.request_microphone();
    rig.hu.expect(id::MIC_RECORD_END).await;
    rig.hu.expect(id::MEDIA_STOP).await;
    assert!(result(rx).await.is_err());
    rig.hu.expect(id::MIC_RECOG_START).await;
}
#[tokio::test]
async fn client_gone_cleans_media() {
    let mut rig = Rig::new().await;
    let rx = rig.start(MediaMic).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    drop(rx);
    rig.hu.expect(id::MEDIA_STOP).await;
    assert!(!rig.link.microphone_active());
}

#[tokio::test]
async fn disconnected_media_probe_cannot_own_the_next_session() {
    let (link, monitor) = fixture();
    let mut hu = Peer::connect(&link).await;
    let handle = link.session().unwrap();
    let (reply, rx) = oneshot::channel();
    link.begin_audio_probe(MediaMic, "active".into(), reply, monitor);
    link.drive_audio().unwrap();
    hu.expect(id::MIC_RECOG_START).await;
    drop(hu);
    timeout(Duration::from_secs(1), handle.closed())
        .await
        .unwrap();
    assert!(result(rx).await.unwrap_err().to_string().contains("断开"));
    assert!(!link.probe_running());
    let _hu = Peer::connect(&link).await;
    link.drive_audio().unwrap();
    assert!(!link.microphone_active());
}

#[tokio::test]
async fn service_shutdown_during_media_still_ends_capture() {
    let mut rig = Rig::new().await;
    let rx = rig.start(MediaMic).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    rig.hu.send(id::VR_MIC_DATA, &[0; 640]).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    rig.driver.abort();
    timeout(Duration::from_millis(250), rig.link.release_recorder())
        .await
        .unwrap()
        .unwrap();
    assert!(result(rx).await.is_err());
    rig.hu.expect(id::MIC_RECORD_END).await;
    assert!(!rig.link.microphone_active());
}

#[tokio::test]
async fn delayed_cancel_cannot_stop_a_new_probe() {
    let mut rig = Rig::new().await;
    let active = rig.start(MediaMic).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    let (reply, rx) = oneshot::channel();
    rig.actions
        .send(DiagnosticAction::CancelProbe {
            probe_id: "old".into(),
            reply,
        })
        .await
        .unwrap();
    assert!(result(rx).await.is_err());
    rig.hu.expect(id::MEDIA_DATA).await;
    rig.cancel().await;
    assert!(result(active).await.is_err());
}

#[tokio::test]
async fn consecutive_prompts_preempt_media_probe_in_stop_order() {
    for first in [Role::Alert, Role::Nav] {
        consecutive_prompts(first).await;
    }
}
async fn consecutive_prompts(first: Role) {
    use crate::audio::audio_proxy::Player;
    use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};
    let mut rig = Rig::new().await;
    let active = rig.start(MediaMic).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    let fmt = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    for (id, role) in [(44, first), (45, Role::Nav)] {
        let mut player = Player::new(rig.link.clone(), 1, id, role, fmt, rig.hu.monitor.clone());
        let (mut tx, rx) = RingBuffer::spsc(4096);
        player.init(rx, fmt).unwrap();
        tx.write(&[id as i16; 160]);
        player.on_event(AudioPlayerEvent::Stop);
    }
    rig.hu.expect(id::MEDIA_STOP).await;
    assert!(result(active).await.is_err());
    for sample in [44i16, 45] {
        let packet = rig.hu.expect(id::NAVI_TTS_DATA).await;
        assert_eq!(&packet.body[..320], sample.to_le_bytes().repeat(160));
    }
    // Consecutive prompts can share a player. The final stop follows both packets.
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let packet = rig.hu.next().await;
            if packet.service_type >> 16 == 4 {
                assert_eq!(packet.service_type, id::NAVI_TTS_END);
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn paused_music_allows_a_probe_and_resume_reopens_the_player() {
    use crate::audio::audio_proxy::Player;
    use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};
    let mut rig = Rig::new().await;
    let fmt = AudioStreamBasicDescription::fill_pcm(48000, 16, 16, 2, false);
    let mut player = Player::new(rig.link.clone(), 1, 43, Role::Media, fmt, rig.hu.monitor.clone());
    let (mut tx, rx) = RingBuffer::spsc(8192);
    player.init(rx, fmt).unwrap();
    tx.write(&[123; 2048]);
    player.on_event(AudioPlayerEvent::Start);
    rig.hu.expect(id::MEDIA_DATA).await;
    assert!(result(rig.start(MediaMic).await).await.is_err());
    player.on_event(AudioPlayerEvent::Pause);
    let active = rig.start(MediaMic).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    rig.hu.expect(id::MEDIA_DATA).await;
    tx.write(&[456; 2048]);
    player.on_event(AudioPlayerEvent::Start);
    rig.hu.expect(id::MIC_RECORD_END).await;
    rig.hu.expect(id::MEDIA_STOP).await;
    assert!(result(active).await.is_err());
    rig.hu.expect(id::MEDIA_INIT).await;
    assert_eq!(rig.hu.expect(id::MEDIA_DATA).await.body, 456i16.to_le_bytes().repeat(2048));
}

// TCP-like transport which accepts a frame immediately but holds its local
// write acknowledgement until the test releases it.
#[tokio::test]
async fn a_queued_media_frame_does_not_advance_the_probe_clock() {
    use crate::diagnostics::capture::Capture;
    use openlife_md::{Chunk, frame, transport::Sender};
    struct Queued(Option<oneshot::Receiver<()>>);
    impl Sender for Queued {
        async fn send(&mut self, _: Chunk) -> std::io::Result<()> {
            panic!("expected a confirmed call write")
        }
        async fn start_confirmed(&mut self, _: Chunk) -> std::io::Result<openlife_md::transport::WriteCompletion> {
            let ack = self.0.take().unwrap();
            Ok(Box::pin(async move {
                ack.await.unwrap();
                Ok(())
            }))
        }
    }
    let (link, monitor) = fixture();
    let _hu = Peer::connect(&link).await;
    let (reply, _rx) = oneshot::channel();
    link.begin_audio_probe(MediaMic, "blocked".into(), reply, monitor.clone());
    link.drive_audio().unwrap();
    link.audio_state(true, false);
    link.drive_audio().unwrap();
    let data = (0..960)
        .flat_map(|i| {
            let sample = ((i as f64 * std::f64::consts::TAU * 1000.0 / 48000.0).sin() * 4096.0).round() as i16;
            sample.to_le_bytes().repeat(2)
        })
        .collect::<Vec<_>>();
    let (complete, ack) = oneshot::channel();
    let mut transport = link.0.trace.wrap_sender(
        Queued(Some(ack)),
        link.trace_mode(),
        Capture {
            link: link.clone(),
            monitor,
        },
    );
    let frame = Chunk {
        channel: 3,
        body: frame::encode(3, id::MEDIA_DATA, 0, &data),
    };
    let mut writing = transport.start_confirmed(frame.clone()).await.unwrap();
    // Poll the fake transport without yielding to the real peer's FIFO.
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(writing.as_mut().poll(&mut cx).is_pending());
    link.probe_written("previous-probe");
    assert_eq!(link.probe_matches(0, &data).as_deref(), Some("blocked"));
    complete.send(()).unwrap();
    writing.await.unwrap();
    assert!(link.probe_matches(0, &data).is_none());
}

#[tokio::test]
async fn queued_probe_keeps_media_route_until_the_real_ch5_call_takes_over() {
    use crate::{audio::audio_proxy::Player, config::TelephonyMode};
    use catplay_carplay::audio::{AudioPlayer, AudioPlayerEvent, AudioStreamBasicDescription, RingBuffer};
    let mut rig = Rig::new().await;
    rig.link.0.next_call.send_replace(TelephonyMode::DuplexCh5);
    let (reply, rx) = oneshot::channel();
    rig.link
        .begin_audio_probe(MediaMic, "queued".into(), reply, rig.hu.monitor.clone());
    rig.link.drive_audio().unwrap();
    // The phone requests a real call before MD has consumed the probe's Start.
    let fmt = AudioStreamBasicDescription::fill_pcm(16000, 16, 16, 1, false);
    let mut call = Player::new(rig.link.clone(), 1, 48, Role::Telephony, fmt, rig.hu.monitor.clone());
    let (mut tx, input) = RingBuffer::spsc(4096);
    call.init(input, fmt).unwrap();
    tx.write(&[42; 320]);
    call.on_event(AudioPlayerEvent::Start);
    assert_eq!(rig.hu.expect(id::MEDIA_INIT).await.body, proto::media_init(48000, 2));
    rig.hu.expect(id::MIC_RECORD_END).await;
    rig.hu.expect(id::MEDIA_STOP).await;
    assert!(result(rx).await.is_err());
    assert_eq!(rig.hu.expect(id::VR_INIT).await.body, proto::media_init(16000, 1));
    assert_eq!(rig.hu.expect(id::VR_DATA).await.body, 42i16.to_le_bytes().repeat(320));
    call.on_event(AudioPlayerEvent::Stop);
    rig.hu.expect(id::VR_STOP).await;
}
