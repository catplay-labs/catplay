//! Connection UI scheduling using the existing framebuffer/H.264 pipeline.
use crate::{
    AppResult,
    proxy_rpc::avc::{ParameterSets, is_idr},
};
use bytes::Bytes;
#[derive(Clone, PartialEq, Eq)]
pub enum UiState {
    Hidden,
    WaitingForConnection,
    WaitingNamed { name: String },
    Connecting { device: String, ticks: usize },
    Pairing { device: String, pin: String },
}
impl std::fmt::Debug for UiState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(state_label(self))
    }
}
pub type RenderFrame = std::sync::Arc<dyn Fn(&Path, u32, UiState) -> AppResult<catplay_carplay::video::EncodedVideoFrame> + Send + Sync>;
use std::path::{Path, PathBuf};
use tokio::sync::watch;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum DisplaySource {
    #[default]
    None,
    Ui,
    Phone,
}
#[derive(Default)]
pub(crate) struct VideoSource {
    pub owner: Option<u64>,
    // Initial SETUP selects the receiver before RECORD selects the input owner.
    pub receiver: Option<u64>,
    pub stream: Option<u64>,
    pub last_phone_idr: Option<std::time::Instant>,
    pub displaying: DisplaySource,
    pub ui_touches: u32,
}
impl VideoSource {
    pub fn phone_ready(&self) -> bool {
        self.last_phone_idr.is_some()
    }
    pub fn screen_open(&self) -> bool {
        self.stream.is_some()
    }
}

#[derive(Clone)]
struct Rendered {
    state: UiState,
    frame: Result<Bytes, String>,
}

pub(crate) struct ConnectionUi {
    requests: watch::Sender<Option<UiState>>,
    results: watch::Receiver<Option<Rendered>>,
    worker: Option<tokio::task::JoinHandle<AppResult<()>>>,
    desired: UiState,
    current: Option<Bytes>,
}

pub fn state_label(state: &UiState) -> &'static str {
    match state {
        UiState::Hidden => "phone",
        UiState::WaitingForConnection | UiState::WaitingNamed { .. } => "waiting",
        UiState::Connecting { .. } => "connecting",
        UiState::Pairing { .. } => "pairing",
    }
}

fn render(renderer: &RenderFrame, cache: &Path, fps: u32, state: UiState) -> AppResult<Bytes> {
    let frame = renderer(cache, fps, state)?;
    let config = frame.config.ok_or("CatPlay UI keyframe has no SPS/PPS")?;
    let mut parameters = ParameterSets::default();
    parameters.configure(Bytes::copy_from_slice(&config.avcc.sps_pps))?;
    let bytes = parameters
        .prepare(frame.data.freeze())?
        .ok_or("CatPlay UI encoder returned no picture")?;
    if !is_idr(&bytes)? {
        return Err("CatPlay UI encoder returned a non-IDR picture".into());
    }
    Ok(bytes)
}

impl ConnectionUi {
    pub fn spawn(fps: u32, renderer: RenderFrame) -> AppResult<Self> {
        let cache = PathBuf::from(format!("/tmp/p2l/ui-{fps}"));
        crate::storage::validate_path(&cache.join("catplay_welcome.h264"), true)?;
        std::fs::create_dir_all(&cache)?;
        let warm = std::env::current_exe()?
            .parent()
            .expect("executable parent")
            .join(format!("ui-cache/{fps}/catplay_welcome.h264"));
        match std::fs::read(&warm) {
            Ok(bytes) => {
                crate::storage::atomic_write_if_changed(&cache.join("catplay_welcome.h264"), &bytes, true)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => log::info!(
                "UI packaged welcome cache unavailable {}: {e}; CatPlay renders it once",
                warm.display()
            ),
            Err(e) => {
                return Err(format!("read packaged UI cache {}: {e:?}", warm.display()).into());
            }
        }
        let (requests, mut next) = watch::channel::<Option<UiState>>(Some(UiState::WaitingForConnection));
        let (reply, results) = watch::channel(None);
        // Rendering runs on the existing runtime's blocking pool, not a second executor.
        let worker = tokio::spawn(async move {
            loop {
                let state = next.borrow_and_update().clone();
                let Some(state) = state else {
                    return Ok(());
                };
                if state != UiState::Hidden {
                    let render_state = state.clone();
                    let renderer = renderer.clone();
                    let cache = cache.clone();
                    let frame = tokio::task::spawn_blocking(move || render(&renderer, &cache, fps, render_state))
                        .await
                        .map_err(|error| format!("connection UI render worker failed: {error:?}"))?
                        .map_err(|error| format!("CatPlay connection UI render: {error:#?}"));
                    reply.send_replace(Some(Rendered { state, frame }));
                }
                if let Err(error) = next.changed().await {
                    log::info!("connection UI stopped after control channel closed: {error}");
                    return Ok(());
                }
            }
        });
        Ok(Self {
            requests,
            results,
            worker: Some(worker),
            desired: UiState::WaitingForConnection,
            current: None,
        })
    }
    pub fn select(&mut self, state: UiState) {
        if state != self.desired {
            self.current = None;
            self.desired = state.clone();
            self.requests.send_replace(Some(state));
        }
    }
    pub async fn poll(&mut self) -> AppResult<Option<String>> {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.worker
                .take()
                .unwrap()
                .await
                .map_err(|e| format!("connection UI worker panic: {e:?}"))??;
            return Err("connection UI worker stopped unexpectedly".into());
        }
        if self.results.has_changed()? {
            if let Some(result) = self.results.borrow_and_update().clone() {
                if result.state == self.desired {
                    match result.frame {
                        Ok(frame) => self.current = Some(frame),
                        Err(error) => return Ok(Some(error)),
                    }
                }
            }
        }
        Ok(None)
    }
    pub fn frame(&self) -> Option<Bytes> {
        self.current.clone()
    }
    pub fn state(&self) -> &UiState {
        &self.desired
    }
    pub async fn shutdown(mut self) -> AppResult<()> {
        self.requests.send_replace(None);
        let worker = self.worker.take().expect("owned UI worker");
        worker
            .await
            .map_err(|error| format!("connection UI worker failed during shutdown: {error:?}"))?
    }
}
impl Drop for ConnectionUi {
    fn drop(&mut self) {
        self.requests.send_replace(None);
    }
}
