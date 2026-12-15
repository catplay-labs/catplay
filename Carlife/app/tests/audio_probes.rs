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
    async fn run(&mut self, mode: AudioProbe, after: Option<i16>) -> (Value, Vec<Message>) {
        let mut rx = self.start(mode).await;
        let mut messages = Vec::new();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        let mut idle = false;
        let mut recording = false;
        let mut injected = false;
        let data = timeout(Duration::from_secs(9), async {
            loop {
                tokio::select! {
                    biased;
                    m=self.hu.next()=>{
                        if m.service_type==id::MIC_RECOG_START{recording=true;}
                        if m.service_type==id::MIC_RECORD_END{recording=false;}
                        if m.service_type==id::MODULE_STATUS && m.body==proto::module_status(4,0){idle=true;}
                        if mode==TtsFirst && !injected && m.service_type==id::NAVI_TTS_DATA {
                            self.hu.send(id::VR_MIC_DATA,&200i16.to_le_bytes().repeat(320)).await;
                            injected=true;
                        }
                        messages.push(m);
                    },
                    r=&mut rx=>break r.unwrap().unwrap(),
                    _=tick.tick()=>{
                        let value=if idle {after}else{Some(700i16)};
                        if recording && let Some(sample)=value {
                            self.hu.send(id::VR_MIC_DATA,&sample.to_le_bytes().repeat(320)).await;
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
async fn release(after: Option<i16>) {
    let mut rig = Rig::new().await;
    let (r, ms) = rig.run(ReleaseVr, after).await;
    let order = [
        module(&ms, 4, 1),
        pos(&ms, id::MIC_RECOG_START),
        module(&ms, 4, 0),
        module(&ms, 2, 1),
        pos(&ms, id::NAVI_TTS_INIT),
        pos(&ms, id::NAVI_TTS_DATA),
        pos(&ms, id::MIC_RECORD_END),
    ];
    assert!(order.windows(2).all(|p| p[0] < p[1]), "{order:?}");
    assert_eq!(
        ms.iter()
            .filter(|m| m.service_type == id::MIC_RECORD_END)
            .count(),
        1
    );
    assert_eq!(
        ms.iter()
            .filter(|m| m.service_type == id::NAVI_TTS_DATA)
            .count(),
        150
    );
    let phases = &r["phases"];
    assert_eq!(phases[0]["ch5_rms_s16"], 700.0);
    assert!(phases[0]["observation_ms"].as_u64().unwrap() >= 750);
    assert!(phases[1]["observation_ms"].as_u64().unwrap() >= 2900);
    assert_eq!(phases[1]["ch5_rms_s16"], json!(after.map(f64::from)));
    assert_eq!(phases[1]["ch5_packets"].as_u64().unwrap() == 0, after.is_none());
}
#[tokio::test]
async fn vr_idle_keeps_mic_and_observes_signal() {
    release(Some(400)).await;
}
#[tokio::test]
async fn vr_idle_zero_pcm_is_distinct_from_packet_loss() {
    release(Some(0)).await;
}
#[tokio::test]
async fn vr_idle_can_stop_packets() {
    release(None).await;
}
#[tokio::test]
async fn tts_first_uses_written_frames_before_mic() {
    let mut rig = Rig::new().await;
    let (r, ms) = rig.run(TtsFirst, None).await;
    let vr = module(&ms, 4, 1);
    assert_eq!(
        ms[..vr]
            .iter()
            .filter(|m| m.service_type == id::NAVI_TTS_DATA)
            .count(),
        50
    );
    let start = pos(&ms, id::MIC_RECOG_START);
    assert!(start > vr);
    assert!(
        ms[start..]
            .iter()
            .filter(|m| m.service_type == id::NAVI_TTS_DATA)
            .count()
            >= 98
    );
    assert_eq!(r["phases"][0]["ch5_packets"], 1);
    assert_eq!(r["phases"][0]["ch5_rms_s16"], 200.0);
    assert_eq!(r["phases"][1]["ch5_rms_s16"], 700.0);
}
#[tokio::test]
async fn media_mic_is_one_stereo_call() {
    let mut rig = Rig::new().await;
    let (r, ms) = rig.run(MediaMic, None).await;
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
async fn first_packet_timeout_releases_mic_without_playing() {
    let mut rig = Rig::new().await;
    let rx = rig.start(ReleaseVr).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    assert!(result(rx).await.unwrap_err().to_string().contains("首包"));
    assert!(!rig.link.microphone_active());
    rig.hu.expect(id::MIC_RECORD_END).await;
}
#[tokio::test]
async fn stop_after_idle_closes_mic_and_rejects_parallel_tests() {
    let mut rig = Rig::new().await;
    let rx = rig.start(ReleaseVr).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    rig.hu.send(id::VR_MIC_DATA, &[0; 640]).await;
    rig.hu.expect(id::NAVI_TTS_DATA).await;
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
async fn client_gone_cleans_tts() {
    let mut rig = Rig::new().await;
    let rx = rig.start(TtsFirst).await;
    rig.hu.expect(id::NAVI_TTS_DATA).await;
    drop(rx);
    rig.hu.expect(id::NAVI_TTS_END).await;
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
async fn service_shutdown_after_vr_idle_still_ends_capture() {
    let mut rig = Rig::new().await;
    let rx = rig.start(ReleaseVr).await;
    rig.hu.expect(id::MIC_RECOG_START).await;
    rig.hu.send(id::VR_MIC_DATA, &[0; 640]).await;
    rig.hu.expect(id::NAVI_TTS_DATA).await;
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
    let active = rig.start(TtsFirst).await;
    rig.hu.expect(id::NAVI_TTS_DATA).await;
    let (reply, rx) = oneshot::channel();
    rig.actions
        .send(DiagnosticAction::CancelProbe {
            probe_id: "old".into(),
            reply,
        })
        .await
        .unwrap();
    assert!(result(rx).await.is_err());
    rig.hu.expect(id::NAVI_TTS_DATA).await;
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
        rig.hu.expect(id::NAVI_TTS_END).await;
    }
}

#[tokio::test]
async fn previous_prompt_in_fifo_is_not_part_of_the_tone() {
    let mut rig = Rig::new().await;
    rig.link
        .sink()
        .navi(Navi::Format { rate: 16000, channels: 1 });
    for i in 0..7 {
        rig.link.sink().navi(Navi::Pcm {
            timestamp_ms: i * 20,
            data: vec![17; 640],
        });
    }
    rig.link.sink().navi(Navi::Ended);
    let (reply, rx) = oneshot::channel();
    rig.link
        .begin_audio_probe(TtsFirst, "queued".into(), reply, rig.hu.monitor.clone());
    rig.link.drive_audio().unwrap();
    for _ in 0..7 {
        assert_eq!(rig.hu.expect(id::NAVI_TTS_DATA).await.body, vec![17; 640]);
    }
    rig.hu.expect(id::NAVI_TTS_END).await;
    rig.hu.expect(id::NAVI_TTS_DATA).await;
    assert!(rig.link.cancel_probe("queued"));
    assert!(result(rx).await.unwrap_err().to_string().contains("用户"));
    rig.hu.expect(id::NAVI_TTS_END).await;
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
async fn a_queued_tts_frame_does_not_advance_the_probe_clock() {
    use crate::diagnostics::capture::Observed;
    use openlife_md::{Chunk, frame, transport::Sender};
    struct Queued(oneshot::Receiver<()>);
    impl Sender for Queued {
        async fn send(&mut self, _: Chunk) -> std::io::Result<()> {
            Ok(())
        }
        async fn send_confirmed(&mut self, _: Chunk) -> std::io::Result<()> {
            (&mut self.0).await.unwrap();
            Ok(())
        }
    }
    let (link, monitor) = fixture();
    let mut outlet = link.0.outlet.take_navi().unwrap();
    let (reply, _rx) = oneshot::channel();
    link.begin_audio_probe(TtsFirst, "blocked".into(), reply, monitor.clone());
    link.drive_audio().unwrap();
    assert!(matches!(outlet.try_recv().unwrap(), Navi::Format { .. }));
    tokio::time::sleep(Duration::from_millis(25)).await;
    link.drive_audio().unwrap();
    let Navi::Pcm { timestamp_ms, data } = outlet.try_recv().unwrap() else {
        panic!("expected diagnostic audio")
    };
    let (complete, ack) = oneshot::channel();
    let mut transport = Observed {
        inner: Queued(ack),
        link: link.clone(),
        monitor,
        seen: 0,
    };
    let frame = Chunk {
        channel: 4,
        body: frame::encode(4, id::NAVI_TTS_DATA, timestamp_ms, &data),
    };
    let mut writing = std::pin::pin!(transport.send(frame.clone()));
    assert!(
        timeout(Duration::from_millis(25), &mut writing)
            .await
            .is_err()
    );
    assert_eq!(link.probe_frame(&frame), Some(id::NAVI_TTS_DATA));
    complete.send(()).unwrap();
    writing.await.unwrap();
    assert_eq!(link.probe_frame(&frame), None);
}

#[tokio::test]
async fn rejected_first_pcm_does_not_require_a_nonexistent_tts_end() {
    let (link, monitor) = fixture();
    let outlet = link.0.outlet.take_navi().unwrap();
    for i in 0..8 {
        link.sink().navi(Navi::Pcm {
            timestamp_ms: i * 20,
            data: vec![17; 640],
        });
    }
    let (reply, rx) = oneshot::channel();
    link.begin_audio_probe(TtsFirst, "full".into(), reply, monitor);
    link.drive_audio().unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    link.drive_audio().unwrap();
    assert_eq!(outlet.len(), 9);
    assert!(link.cancel_probe("full"));
    link.drive_audio().unwrap();
    assert_eq!(outlet.len(), 10);
    tokio::time::sleep(Duration::from_millis(1510)).await;
    link.drive_audio().unwrap();
    assert!(rx.await.unwrap().unwrap_err().to_string().contains("用户"));
    assert!(!link.probe_running());
    assert!(link.ready());
}
