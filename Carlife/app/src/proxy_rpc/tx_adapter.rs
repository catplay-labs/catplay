//! A phone owns its commands and duplex SETUP pairing. Only control work
//! crosses this channel. The returned streams send media directly.
use crate::audio::Role;
use catplay_carplay::{
    audio::{AudioPlayerBox, AudioRecorderBox, AudioStreamBasicDescription},
    carplay_rx::AirPlayReceiverHandleRef,
    modes::SpeechState,
    msg::AudioFormat,
    rtsp_frame::{RtspError, RtspResult},
    screen::rx::ScreenReceiverSinkBox,
};
use catplay_iap2_client::CsmSessionBox;
use tokio::sync::{mpsc, oneshot};

pub(super) enum TxAdapterOp {
    Setup,
    Record,
    Speech(SpeechState),
    Release,
    Screen(oneshot::Sender<ScreenReceiverSinkBox>),
    Audio {
        id: u64,
        role: Role,
        pcm: AudioStreamBasicDescription,
        duplex: bool,
        reply: oneshot::Sender<AudioPlayerBox<i16>>,
    },
    Microphone {
        id: u64,
        role: Role,
        session: AirPlayReceiverHandleRef,
        reply: oneshot::Sender<AudioRecorderBox<i16>>,
    },
    Iap2(catplay_mfi::MfiDeficeRef, oneshot::Sender<CsmSessionBox>),
}

pub(crate) struct Request {
    pub(super) phone: u64,
    pub(super) op: TxAdapterOp,
    pub(super) done: Option<oneshot::Sender<()>>,
}
pub(crate) type Control = mpsc::UnboundedSender<Request>;

pub(super) struct TxAdapter {
    phone: u64,
    control: Control,
    released: bool,
    pub(super) microphone_format: Option<(u64, Role, AudioFormat)>,
}
impl TxAdapter {
    pub(super) fn new(phone: u64, control: Control) -> Self {
        Self {
            phone,
            control,
            released: false,
            microphone_format: None,
        }
    }
    fn submit(&self, op: TxAdapterOp, done: Option<oneshot::Sender<()>>) -> RtspResult<()> {
        self.control
            .send(Request {
                phone: self.phone,
                op,
                done,
            })
            .map_err(|_| RtspError::Closed)
    }
    pub(super) async fn change(&self, op: TxAdapterOp) -> RtspResult<()> {
        let (done, wait) = oneshot::channel();
        self.submit(op, Some(done))?;
        wait.await.map_err(|_| RtspError::Closed)
    }
    pub(super) async fn open<T>(&self, op: impl FnOnce(oneshot::Sender<T>) -> TxAdapterOp) -> RtspResult<T> {
        let (reply, wait) = oneshot::channel();
        self.submit(op(reply), None)?;
        wait.await.map_err(|_| RtspError::Closed)
    }
    pub(super) async fn shutdown(&mut self) {
        if let Err(error) = self.change(TxAdapterOp::Release).await {
            log::error!("release phone {}: {error:?}", self.phone);
        }
        self.released = true;
    }
}
impl Drop for TxAdapter {
    fn drop(&mut self) {
        if !self.released
            && let Err(error) = self.submit(TxAdapterOp::Release, None)
        {
            log::error!("drop phone {}: {error:?}", self.phone);
        }
    }
}
