//! Translate the PCM crate's framed output into the corresponding OpenLife feed.
use super::Role;
use crate::{AppResult, proxy_rpc::car_manager::CarManager};
use lycarplay_carlife_audio::{Packet, PcmError, PcmFormat, PcmReport, PcmWriter, Role as PcmRole};
use openlife_md::{AssistantCommand, AudioCommand, HostCommand, Media as Music, Navi};
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;

impl CarManager {
    pub(crate) fn pcm_writer(&self, role: PcmRole, input: PcmFormat) -> Result<PcmWriter, PcmError> {
        self.framed_writer(role, input, false)
    }
    pub(super) fn duplex_writer(&self, input: PcmFormat) -> Result<PcmWriter, PcmError> {
        self.framed_writer(PcmRole::Vr, input, true)
    }
    fn framed_writer(&self, role: PcmRole, input: PcmFormat, duplex: bool) -> Result<PcmWriter, PcmError> {
        let sink = self.sink().clone();
        let session = self.session();
        PcmWriter::new(
            move |packet| {
                match (role, packet) {
                    (PcmRole::Media, Packet::Format(f)) => sink.media(Music::Format {
                        rate: f.sample_rate,
                        channels: f.channels.into(),
                    }),
                    (PcmRole::Media, Packet::Data { timestamp_ms, data }) => sink.media(Music::Pcm { timestamp_ms, data }),
                    (PcmRole::Media, Packet::Ended { .. }) => sink.media(Music::Ended),
                    (PcmRole::Voice, Packet::Format(f)) => sink.navi(Navi::Format {
                        rate: f.sample_rate,
                        channels: f.channels.into(),
                    }),
                    (PcmRole::Voice, Packet::Data { timestamp_ms, data }) => sink.navi(Navi::Pcm { timestamp_ms, data }),
                    (PcmRole::Voice, Packet::Ended { .. }) => sink.navi(Navi::Ended),
                    (PcmRole::Vr, Packet::Data { timestamp_ms, data }) => {
                        let cmd = if duplex {
                            HostCommand::Audio(AudioCommand::VrData { timestamp_ms, data })
                        } else {
                            HostCommand::Assistant(AssistantCommand::Data { timestamp_ms, data })
                        };
                        session
                            .as_ref()
                            .expect("VR requires a session")
                            .try_send(cmd)
                            .map_err(|e| {
                                std::io::Error::new(
                                    match e {
                                        mpsc::error::TrySendError::Full(_) => std::io::ErrorKind::WouldBlock,
                                        _ => std::io::ErrorKind::BrokenPipe,
                                    },
                                    e,
                                )
                            })?;
                    }
                    // The arbiter owns VR_INIT and VR_STOP, including cancellation.
                    (PcmRole::Vr, _) => {}
                }
                Ok(())
            },
            role,
            input,
            self.config().ch4_sample_rate,
        )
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
