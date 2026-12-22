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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot};

pub(super) enum TxAdapterOp {
    Setup,
    Record,
    Modes {
        speech: SpeechState,
        phone_call: bool,
    },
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

type Phones = HashMap<u64, AirPlayReceiverHandleRef>;

// The RTSP callback is constructed at TCP accept, before SETUP supplies a
// close handle. Never look up a newer HU when that handshake completes.
#[derive(Clone)]
pub(crate) struct Control {
    pub(super) tx: mpsc::UnboundedSender<Request>,
    pub(super) phones: Arc<Mutex<Option<Phones>>>,
}

impl Control {
    pub(crate) fn is_active(&self) -> bool {
        self.phones
            .lock()
            .expect("phone sessions mutex poisoned")
            .is_some()
    }
}

pub(super) struct TxAdapter {
    phone: u64,
    pub(super) control: Option<Control>,
    pub(super) microphone_format: Option<(u64, Role, AudioFormat)>,
}
impl TxAdapter {
    pub(super) fn new(phone: u64, control: Option<Control>) -> Self {
        Self {
            phone,
            control,
            microphone_format: None,
        }
    }
    pub(super) fn init(&self, session: &AirPlayReceiverHandleRef) -> RtspResult<()> {
        if let Some(control) = &self.control
            && let Some(phones) = control
                .phones
                .lock()
                .expect("phone sessions mutex poisoned")
                .as_mut()
        {
            phones.insert(self.phone, session.clone());
            return Ok(());
        }
        let error = RtspError::UnexpectedState("CarLife session unavailable".into());
        session.close(error.clone());
        Err(error)
    }
    fn submit(&self, op: TxAdapterOp, done: Option<oneshot::Sender<()>>) -> RtspResult<()> {
        self.control
            .as_ref()
            .ok_or(RtspError::Closed)?
            .tx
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
        if self.control.is_some() {
            if let Err(error) = self.change(TxAdapterOp::Release).await {
                log::debug!("release phone {} after HU disconnect: {error:?}", self.phone);
            }
            self.control = None;
        }
    }
}
impl Drop for TxAdapter {
    fn drop(&mut self) {
        if self.control.is_some()
            && let Err(error) = self.submit(TxAdapterOp::Release, None)
        {
            log::error!("drop phone {}: {error:?}", self.phone);
        }
    }
}
