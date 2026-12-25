//! Translate the PCM crate's framed output into the corresponding OpenLife feed.
use super::Role;
use crate::diagnostics::AudioPath;
use crate::{AppResult, proxy_rpc::car_manager::CarManager};
use lycarplay_carlife_audio::{Packet, PcmError, PcmFormat, PcmReport, PcmWriter, Role as PcmRole};
use openlife_md::{AssistantCommand, AssistantMode, HostCommand, Media as Music, Navi};
use serde_json::json;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, atomic::Ordering},
};
use tokio::sync::mpsc;

impl CarManager {
    pub(crate) fn pcm_writer(&self, role: PcmRole, input: PcmFormat) -> Result<PcmWriter, PcmError> {
        let sink = self.sink().clone();
        let diag = self.trace_diagnostics().cloned();
        PcmWriter::new(
            move |packet| {
                if matches!(role, PcmRole::Voice | PcmRole::Navi)
                    && let Some(d) = &diag
                    && d.timeline_enabled()
                {
                    match &packet {
                        Packet::Format(f) => {
                            d.audio_boundary(AudioPath::Navi, "new_format");
                            d.timeline(
                                "app->MD",
                                "navi.format",
                                || json!({"rate":f.sample_rate,"channels":f.channels,"stage":"submitted"}),
                            );
                        }
                        Packet::Data { timestamp_ms, data } => d.audio_packet(AudioPath::Navi, *timestamp_ms, data.len(), "submitted"),
                        Packet::Ended { timestamp_ms } => {
                            d.audio_boundary(AudioPath::Navi, "ended");
                            d.timeline("app->MD", "navi.ended", || json!({"pts_ms":timestamp_ms,"stage":"submitted"}));
                        }
                    }
                }
                match (role, packet) {
                    (PcmRole::Media, Packet::Format(f)) => sink.media(Music::Format {
                        rate: f.sample_rate,
                        channels: f.channels.into(),
                    }),
                    (PcmRole::Media, Packet::Data { timestamp_ms, data }) => sink.media(Music::Pcm { timestamp_ms, data }),
                    (PcmRole::Media, Packet::Ended { .. }) => sink.media(Music::Ended),
                    (PcmRole::Voice | PcmRole::Navi, Packet::Format(f)) => sink.navi(Navi::Format {
                        rate: f.sample_rate,
                        channels: f.channels.into(),
                    }),
                    (PcmRole::Voice | PcmRole::Navi, Packet::Data { timestamp_ms, data }) => sink.navi(Navi::Pcm { timestamp_ms, data }),
                    (PcmRole::Voice | PcmRole::Navi, Packet::Ended { .. }) => sink.navi(Navi::Ended),
                    (PcmRole::Vr, _) => unreachable!("assistant audio uses assistant_writer"),
                }
                Ok(())
            },
            role,
            input,
            self.config().ch4_sample_rate,
        )
    }
    pub(super) fn assistant_writer(&self, mode: AssistantMode, input: PcmFormat) -> Result<AssistantWriter, PcmError> {
        let role = match mode {
            AssistantMode::TtsHalfDuplex => PcmRole::Voice,
            AssistantMode::VrHalfDuplex | AssistantMode::VrFullDuplex => PcmRole::Vr,
        };
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let output = pending.clone();
        let writer = PcmWriter::new(
            move |packet| {
                if let Packet::Data { timestamp_ms, data } = packet {
                    output
                        .lock()
                        .expect("assistant frames")
                        .push_back((timestamp_ms, data));
                }
                Ok(())
            },
            role,
            input,
            self.config().ch4_sample_rate,
        )?;
        Ok(AssistantWriter { writer, pending })
    }
    pub fn account(&self, role: Role, report: PcmReport) {
        let s = self.audio(role);
        s.samples
            .fetch_add(report.accepted_samples, Ordering::Relaxed);
        s.dropped
            .fetch_add(report.dropped_samples, Ordering::Relaxed);
        s.padded.fetch_add(report.padded_samples, Ordering::Relaxed);
        s.full
            .fetch_add(report.queue_full_events, Ordering::Relaxed);
    }
    pub(super) fn pad_split_frame(&self, writer: &mut PcmWriter, role: Role) -> AppResult<()> {
        // Split frames are valid between callbacks. Only at EOF is the
        // missing right channel known to be absent.
        if writer.stats().partial_input_samples != 0 {
            log::warn!("CarLife {role:?} ended with a split stereo frame, padding right channel with silence");
            match writer.push(&[0]) {
                Ok(report) => self.account(role, report),
                Err(error) if error.full() => {
                    self.account(role, error.report());
                    log::warn!("CarLife {role:?} final split frame dropped: {error:#?}");
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
    pub(super) fn finish_pcm(&self, mut writer: PcmWriter, role: Role) -> AppResult<bool> {
        self.pad_split_frame(&mut writer, role)?;
        self.account(role, writer.finish()?);
        Ok(writer.stats().accepted_packets != 0)
    }
}

// Stage only one conversion at a time. PcmWriter consumes its input even
// when a real-time sink is full, so retry the framed bytes, never the input.
pub(super) struct AssistantWriter {
    pub(super) writer: PcmWriter,
    pending: Arc<Mutex<VecDeque<(u32, Vec<u8>)>>>,
}

impl AssistantWriter {
    pub(super) fn buffered_samples(&self) -> usize {
        self.writer.stats().buffered_samples
            + self
                .pending
                .lock()
                .expect("assistant frames")
                .iter()
                .map(|(_, data)| data.len() / 2)
                .sum::<usize>()
    }

    pub(super) fn flush(&mut self, link: &CarManager, role: Role) -> AppResult<bool> {
        let mut pending = self.pending.lock().expect("assistant frames");
        while let Some((timestamp_ms, data)) = pending.pop_front() {
            let samples = data.len() / 2;
            match link
                .session()
                .ok_or("assistant session unavailable")?
                .try_send(HostCommand::Assistant(AssistantCommand::Data { timestamp_ms, data }))
            {
                Ok(()) => {
                    link.audio(role)
                        .samples
                        .fetch_add(samples as u64, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Full(HostCommand::Assistant(AssistantCommand::Data { timestamp_ms, data }))) => {
                    pending.push_front((timestamp_ms, data));
                    link.audio(role).full.fetch_add(1, Ordering::Relaxed);
                    log::debug!("retry assistant PCM: session command queue full");
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(true)
    }
}
