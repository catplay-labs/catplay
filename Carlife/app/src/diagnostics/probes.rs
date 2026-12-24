use crate::{
    AppResult,
    audio::{DIAGNOSTIC_VOICE, Role},
    monitor::Monitor,
    proxy_rpc::car_manager::CarManager,
    web::DiagnosticAction,
};
use lycarplay_carlife_audio::{PcmReport, PcmWriter};
use openlife_md::{HostCommand, HostNavigation, NextTurn, RouteId, TurnDetail};
use serde_json::json;
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::mpsc;
const TEST_ROUTE: RouteId = RouteId(u64::MAX);
use lycarplay_carlife_audio::{PcmFormat, Role as PcmRole};
use tokio::time::{Instant as Deadline, sleep, sleep_until, timeout};

const POLL: Duration = Duration::from_millis(5);
const RECORD_BYTES: usize = 16_000 * 2 * 5;

#[derive(Default)]
pub(crate) struct MicMeasurements {
    packets: AtomicU64,
    bytes: AtomicU64,
    squares: AtomicU64,
    pub(crate) dropped_bytes: AtomicU64,
    tone_active: AtomicBool,
    concurrent_packets: AtomicU64,
    concurrent_bytes: AtomicU64,
    concurrent_squares: AtomicU64,
}
impl MicMeasurements {
    pub(crate) fn reset(&self) {
        self.tone_active.store(false, Ordering::Release);
        for counter in [
            &self.packets,
            &self.bytes,
            &self.squares,
            &self.dropped_bytes,
            &self.concurrent_packets,
            &self.concurrent_bytes,
            &self.concurrent_squares,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }
    pub(crate) fn record(&self, pcm: &[u8]) {
        let squares = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| {
                let sample = i64::from(i16::from_le_bytes(*bytes));
                (sample * sample) as u64
            })
            .sum::<u64>();
        self.packets.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(pcm.len() as u64, Ordering::Relaxed);
        self.squares.fetch_add(squares, Ordering::Relaxed);
        if self.tone_active.load(Ordering::Acquire) {
            self.concurrent_packets.fetch_add(1, Ordering::Relaxed);
            self.concurrent_bytes
                .fetch_add(pcm.len() as u64, Ordering::Relaxed);
            self.concurrent_squares
                .fetch_add(squares, Ordering::Relaxed);
        }
    }
    fn value(&self) -> serde_json::Value {
        let bytes = self.bytes.load(Ordering::Relaxed);
        let concurrent_bytes = self.concurrent_bytes.load(Ordering::Relaxed);
        let rms = |sum: u64, bytes: u64| (bytes != 0).then(|| (sum as f64 / (bytes / 2) as f64).sqrt());
        json!({
            "ch5_packets":self.packets.load(Ordering::Relaxed), "ch5_bytes":bytes,
            "ch5_rms_s16":rms(self.squares.load(Ordering::Relaxed),bytes),
            "concurrent_ch5_packets":self.concurrent_packets.load(Ordering::Relaxed),
            "concurrent_ch5_bytes":concurrent_bytes,
            "concurrent_ch5_rms_s16":rms(self.concurrent_squares.load(Ordering::Relaxed),concurrent_bytes),
            "capture_dropped_bytes":self.dropped_bytes.load(Ordering::Relaxed)
        })
    }
}

struct DiagnosticCapture {
    link: CarManager,
    monitor: Monitor,
    microphone: bool,
    writer: Option<PcmWriter>,
}
impl DiagnosticCapture {
    fn begin(link: &CarManager, monitor: &Monitor) -> AppResult<Self> {
        link.require_diagnostic_hu()?;
        link.begin_diagnostic_capture()?;
        Ok(Self {
            link: link.clone(),
            monitor: monitor.clone(),
            microphone: true,
            writer: None,
        })
    }
    fn check(&self) -> AppResult<()> {
        self.link.require_diagnostic_hu()?;
        self.link.check_diagnostic_capture()
    }
    async fn wait_for_start(&mut self) -> AppResult<()> {
        timeout(Duration::from_secs(1), async {
            loop {
                self.check()?;
                if self.link.microphone_active() {
                    return Ok(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .map_err(|error| format!("CarLife HU microphone START write deadline: {error}"))?
    }
    fn begin_tone(&mut self) -> AppResult<()> {
        self.check()?;
        self.writer = Some(
            self.link
                .pcm_writer(PcmRole::Voice, PcmFormat::MICROPHONE)?,
        );
        self.link
            .arbiter()
            .diagnostic_stats
            .tone_active
            .store(true, Ordering::Release);
        Ok(())
    }
    fn end_tone(&mut self) -> AppResult<PcmReport> {
        self.link
            .arbiter()
            .diagnostic_stats
            .tone_active
            .store(false, Ordering::Release);
        let writer = self.writer.as_mut().expect("diagnostic tone has a writer");
        let report = writer.finish()?;
        self.link.account(Role::Speech, report);
        let totals = writer.stats();
        self.writer = None;

        Ok(totals)
    }
    fn stop_capture(&mut self) {
        if std::mem::take(&mut self.microphone) {
            self.link.stop_diagnostic_capture();
        }
    }
    async fn release_microphone(&mut self) -> AppResult<()> {
        let before = self.link.voice_releases();
        self.link
            .arbiter()
            .diagnostic_stats
            .tone_active
            .store(false, Ordering::Release);
        self.stop_capture();
        timeout(Duration::from_millis(250), async {
            loop {
                self.link.require_diagnostic_hu()?;
                if self.link.voice_releases() != before && !self.link.microphone_active() {
                    return Ok(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .map_err(|error| format!("CarLife diagnostic microphone release deadline: {error}"))?
    }
}
impl Drop for DiagnosticCapture {
    fn drop(&mut self) {
        self.link
            .arbiter()
            .diagnostic_stats
            .tone_active
            .store(false, Ordering::Release);
        self.stop_capture();
        if let Some(writer) = self.writer.take() {
            // A preempting phone stream already closed this segment.
            if self.link.owns_voice(DIAGNOSTIC_VOICE) {
                match self
                    .link
                    .finish_audio(writer, DIAGNOSTIC_VOICE, Role::Speech)
                {
                    Ok(()) => return,
                    Err(error) => self
                        .monitor
                        .error("finish diagnostic Ch4 tail/STOP", &error),
                }
            }
        }
        self.link.release_voice(DIAGNOSTIC_VOICE);
    }
}

fn wav(pcm: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    out
}

impl CarManager {
    fn require_diagnostic_hu(&self) -> AppResult<()> {
        if !self.ready() || !self.0.video_ready.load(Ordering::Acquire) {
            return Err("CarLife HU is not connected with video negotiated".into());
        }
        Ok(())
    }
    pub(crate) fn expire_diagnostic_hud(&self) -> AppResult<()> {
        let deadline = self
            .0
            .diagnostic_navigation_until_ms
            .load(Ordering::Acquire);
        if deadline != 0 && self.start().elapsed().as_millis() as u64 >= deadline {
            let metadata = self.metadata_state();
            if !metadata.route_active()
                && let Err(error) = self.send_command(HostCommand::Navigation(HostNavigation::RouteEnded(TEST_ROUTE)))
            {
                if matches!(
                    error.downcast_ref::<mpsc::error::TrySendError<HostCommand>>(),
                    Some(mpsc::error::TrySendError::Full(_))
                ) {
                    log::debug!("retry OpenLife HUD diagnostic expiry on next tick: {error:#?}");
                    return Ok(());
                }
                return Err(error);
            }
            self.0
                .diagnostic_navigation_until_ms
                .store(0, Ordering::Release);
        }
        Ok(())
    }
    async fn diagnostic_hud(&self) -> AppResult<serde_json::Value> {
        self.require_diagnostic_hu()?;
        // Honda requests TBT after NAVI_RUNNING. This test route expires even
        // after HTTP cancellation and does not replace real navigation state.
        {
            let metadata = self.metadata_state();
            if metadata.route_active() {
                return Err("active navigation owns the HUD".into());
            }
            self.send_command(HostCommand::Navigation(HostNavigation::RouteStarted(TEST_ROUTE)))?;
            self.0
                .diagnostic_navigation_until_ms
                .store(self.start().elapsed().as_millis() as u64 + 5000, Ordering::Release);
        }
        timeout(Duration::from_secs(2), async {
            loop {
                self.require_diagnostic_hu()?;
                if self.0.tbt_subscribed.load(Ordering::Acquire) {
                    return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(());
                }
                sleep(POLL).await;
            }
        })
        .await
        .map_err(|error| format!("HU has not started CarLife turn-by-turn subscription: {error}"))??;
        let metadata = self.metadata_state();
        if metadata.route_active() {
            return Err("phone navigation interrupted HUD test".into());
        }
        self.send_command(HostCommand::Navigation(HostNavigation::TurnChanged(
            TEST_ROUTE,
            NextTurn {
                action: 1,
                next_turn: 7,
                road_name: "LY8952 HUD test".into(),
                total_distance: 500,
                remaining_distance: 300,
                detail: TurnDetail::TimeSeconds(0),
            },
        )))?;
        Ok(json!({"queued":true,"subscribed":true,"peer_display_confirmed":false}))
    }
    async fn diagnostic_duplex(&self, monitor: &Monitor) -> AppResult<serde_json::Value> {
        let mut capture = DiagnosticCapture::begin(self, monitor)?;
        let started = Deadline::now();
        capture.wait_for_start().await?;
        capture.begin_tone()?;
        let tone_started = Deadline::now();
        let tone: [i16; 320] =
            std::array::from_fn(|i| ((i as f64 * std::f64::consts::TAU * 1000.0 / 16_000.0).sin() * 4096.0).round() as i16);
        for packet in 0..150 {
            sleep_until(tone_started + Duration::from_millis(packet * 20)).await;
            capture.check()?;
            while self.arbiter().mic_capture.pop().is_some() {}
            let report = capture
                .writer
                .as_mut()
                .expect("live diagnostic tone")
                .push(&tone)?;
            self.account(Role::Speech, report);
        }
        sleep_until(tone_started + Duration::from_secs(3)).await;
        capture.check()?;
        let tone_observation = tone_started.elapsed();
        let output = capture.end_tone()?;
        while Deadline::now() < started + Duration::from_secs(5) {
            capture.check()?;
            while self.arbiter().mic_capture.pop().is_some() {}
            sleep(POLL).await;
        }
        let observation = started.elapsed();
        capture.release_microphone().await?;
        let mut result = self.arbiter().diagnostic_stats.value();
        result["tone_hz"] = json!(1000);
        result["tone_ms"] = json!(3000);
        result["observation_ms"] = json!(observation.as_millis() as u64);
        result["ch5_bytes_per_second"] = json!(
            self.arbiter()
                .diagnostic_stats
                .bytes
                .load(Ordering::Relaxed) as f64
                / observation.as_secs_f64()
        );
        result["concurrent_observation_ms"] = json!(tone_observation.as_millis() as u64);
        result["concurrent_ch5_bytes_per_second"] = json!(
            self.arbiter()
                .diagnostic_stats
                .concurrent_bytes
                .load(Ordering::Relaxed) as f64
                / tone_observation.as_secs_f64()
        );
        result["ch4_queued_packets"] = json!(output.accepted_packets);
        result["ch4_queued_samples"] = json!(output.accepted_samples);
        result["ch4_sample_rate"] = json!(self.config().ch4_sample_rate);
        result["microphone_release_written"] = json!(true);
        result["peer_playback_confirmed"] = json!(false);
        monitor
            .diagnostics()
            .set_status("ch4_ch5_duplex", result.clone());
        monitor.emit(json!({"event":"ch4_ch5_duplex","result":result}));
        if self
            .arbiter()
            .diagnostic_stats
            .concurrent_bytes
            .load(Ordering::Relaxed)
            == 0
        {
            return Err(format!("No Ch5 PCM received during the Ch4 tone: {result}").into());
        }
        Ok(result)
    }
    async fn diagnostic_record(&self, monitor: &Monitor) -> AppResult<Vec<u8>> {
        let mut capture = DiagnosticCapture::begin(self, monitor)?;
        let started = Deadline::now();
        let deadline = started + Duration::from_secs(6);
        capture.wait_for_start().await?;
        let mut pcm = Vec::with_capacity(RECORD_BYTES);
        while pcm.len() < RECORD_BYTES && Deadline::now() < deadline {
            capture.check()?;
            while let Some(packet) = self.arbiter().mic_capture.pop() {
                let count = packet.len().min(RECORD_BYTES - pcm.len());
                pcm.extend_from_slice(&packet[..count]);
            }
            if self
                .arbiter()
                .diagnostic_stats
                .dropped_bytes
                .load(Ordering::Relaxed)
                != 0
            {
                return Err("Ch5 recording capture overflowed; WAV would contain missing PCM".into());
            }
            if pcm.len() < RECORD_BYTES {
                sleep(POLL).await;
            }
        }
        let observation = started.elapsed();
        capture.release_microphone().await?;
        let mut result = self.arbiter().diagnostic_stats.value();
        result["wav_pcm_bytes"] = json!(pcm.len());
        result["observation_ms"] = json!(observation.as_millis() as u64);
        result["ch5_bytes_per_second"] = json!(
            self.arbiter()
                .diagnostic_stats
                .bytes
                .load(Ordering::Relaxed) as f64
                / observation.as_secs_f64()
        );
        monitor
            .diagnostics()
            .set_status("record_ch5", result.clone());
        monitor.emit(json!({"event":"record_ch5","result":result}));
        if pcm.is_empty() {
            return Err("No Ch5 PCM received from the HU during the six-second recording observation".into());
        }
        if pcm.len() != RECORD_BYTES {
            return Err(format!(
                "Incomplete Ch5 recording: received {} of {RECORD_BYTES} bytes of five-second 16 kHz mono PCM",
                pcm.len()
            )
            .into());
        }
        Ok(wav(pcm))
    }
    pub(crate) async fn diagnostics(self, mut actions: mpsc::Receiver<DiagnosticAction>, monitor: Monitor) -> AppResult<()> {
        while let Some(action) = actions.recv().await {
            if let DiagnosticAction::CancelProbe { probe_id, reply } = action {
                let result = if self.cancel_probe(&probe_id) {
                    Ok(json!({"stop_requested":true}))
                } else {
                    Err("当前没有音频对比测试".into())
                };
                if reply.send(result).is_err() {
                    log::debug!("probe stop requester disconnected");
                }
                continue;
            }
            if self.probe_running() {
                reject_busy(action);
                continue;
            }
            if let DiagnosticAction::AudioProbe { mode, probe_id, reply } = action {
                self.begin_audio_probe(mode, probe_id, reply, monitor.clone());
                continue;
            }
            let mut run = std::pin::pin!(async {
                match action {
                    DiagnosticAction::CancelProbe { .. } | DiagnosticAction::AudioProbe { .. } => unreachable!(),
                    DiagnosticAction::TestHud { mut reply } => {
                        let result = tokio::select! {
                            _ = reply.closed() => Err("HUD diagnostic cancelled by HTTP client".into()),
                            result = self.diagnostic_hud() => result,
                        };
                        if let Err(error) = &result {
                            monitor.error("CarLife HUD diagnostic", error);
                        }
                        reply.send(result).is_ok()
                    }
                    DiagnosticAction::RecoverMainAudio { reply } => {
                        let result = self.diagnostic_recover_main_audio(&monitor).await;
                        if let Err(error) = &result {
                            monitor.error("CarPlay MainAudio recovery (Take)", error);
                        }
                        reply.send(result).is_ok()
                    }
                    DiagnosticAction::BorrowMainAudio { reply } => {
                        let result = self.diagnostic_borrow_main_audio(&monitor).await;
                        if let Err(error) = &result {
                            monitor.error("CarPlay MainAudio recovery (Borrow)", error);
                        }
                        reply.send(result).is_ok()
                    }
                    DiagnosticAction::DuplexTest { mut reply } => {
                        let result = tokio::select! {
                            _ = reply.closed() => Err("Duplex diagnostic cancelled by HTTP client".into()),
                            result = self.diagnostic_duplex(&monitor) => result,
                        };
                        if let Err(error) = &result {
                            monitor.error("CarLife Ch4/Ch5 diagnostic", error);
                        }
                        reply.send(result).is_ok()
                    }
                    DiagnosticAction::RecordCh5 { mut reply } => {
                        let result = tokio::select! {
                            _ = reply.closed() => Err("Ch5 recording cancelled by HTTP client".into()),
                            result = self.diagnostic_record(&monitor) => result,
                        };
                        if let Err(error) = &result {
                            monitor.error("CarLife Ch5 recording", error);
                        }
                        reply.send(result).is_ok()
                    }
                }
            });
            let delivered = loop {
                tokio::select! {
                    done=&mut run=>break done,
                    pending=actions.recv()=>match pending{Some(other)=>reject_busy(other),None=>return Ok(())},
                }
            };
            if !delivered {
                monitor.error("CarLife diagnostic response", &"HTTP client closed before its result");
            }
        }
        Ok(())
    }
    pub(crate) async fn diagnostic_recover_main_audio(&self, monitor: &Monitor) -> AppResult<serde_json::Value> {
        self.diagnostic_main_audio_recovery(monitor, crate::proxy_rpc::rx_bridge::RecoveryMode::Take).await
    }
    pub(crate) async fn diagnostic_borrow_main_audio(&self, monitor: &Monitor) -> AppResult<serde_json::Value> {
        self.diagnostic_main_audio_recovery(monitor, crate::proxy_rpc::rx_bridge::RecoveryMode::Borrow).await
    }
    async fn diagnostic_main_audio_recovery(
        &self,
        monitor: &Monitor,
        mode: crate::proxy_rpc::rx_bridge::RecoveryMode,
    ) -> AppResult<serde_json::Value> {
        let phone = self.active_carplay_phone()?;
        let session = self
            .phone_session(phone)
            .ok_or_else(|| "当前未连接 CarPlay 会话，无法恢复主音频".to_string())?;
        let rx = self.start_main_audio_recovery(phone, session, monitor, mode, "manual", Duration::ZERO)?;
        rx.await
            .map_err(|_| "CarPlay 会话已断开，主音频恢复被中断".to_string())?
    }
}

fn reject_busy(action: DiagnosticAction) {
    use DiagnosticAction::*;
    let error = "已有硬件测试正在运行".into();
    let sent = match action {
        AudioProbe { reply, .. }
        | CancelProbe { reply, .. }
        | DuplexTest { reply }
        | TestHud { reply }
        | RecoverMainAudio { reply }
        | BorrowMainAudio { reply } => reply.send(Err(error)).is_ok(),
        RecordCh5 { reply } => reply.send(Err(error)).is_ok(),
    };
    if !sent {
        log::debug!("busy hardware diagnostic requester disconnected");
    }
}

#[cfg(test)]
#[path = "../../tests/carlife_diagnostics.rs"]
mod tests;
