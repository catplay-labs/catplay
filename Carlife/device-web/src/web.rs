use crate::{
    AppResult,
    config::{Config, HangupRecoveryConfig, MAX_CONFIG_BYTES, TelephonyMode},
    diagnostics::{Diagnostics, EXPORT_BUDGET},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fmt,
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};

const MAX_HEADERS: usize = 8192;
const MAX_HEADER_COUNT: usize = 32;
const MAX_JSON_RESPONSE: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const CLIENT_TIMEOUT: Duration = Duration::from_secs(35);

/// Stops ingress and all pairing/cache writers, then erases live pairing state.
/// Completion must precede removing persistent identity and reconnect files.
pub type ErasePairings = Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<usize>> + Send>> + Send + Sync>;

pub struct WebState {
    pub applied_config: Config,
    pub config: Arc<RwLock<Config>>,
    pub next_call: watch::Sender<TelephonyMode>,
    pub next_hangup_recovery: watch::Sender<HangupRecoveryConfig>,
    pub config_path: PathBuf,
    pub ram_only: bool,
    pub diagnostics: Arc<Diagnostics>,
    pub erase_pairings: ErasePairings,
    pub hu_sample: Arc<dyn Fn() -> Option<Value> + Send + Sync>,
    pub actions: mpsc::Sender<DiagnosticAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioProbe {
    MediaMic,
}

pub enum DiagnosticAction {
    DuplexTest {
        reply: oneshot::Sender<AppResult<Value>>,
    },
    AudioProbe {
        mode: AudioProbe,
        probe_id: String,
        reply: oneshot::Sender<AppResult<Value>>,
    },
    CancelProbe {
        probe_id: String,
        reply: oneshot::Sender<AppResult<Value>>,
    },
    RecordCh5 {
        reply: oneshot::Sender<AppResult<Vec<u8>>>,
    },
    TestHud {
        reply: oneshot::Sender<AppResult<Value>>,
    },
    RecoverMainAudio {
        reply: oneshot::Sender<AppResult<Value>>,
    },
    BorrowMainAudio {
        reply: oneshot::Sender<AppResult<Value>>,
    },
}

#[derive(Debug)]
struct HttpError {
    status: u16,
    message: String,
}
impl HttpError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}
impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.message)
    }
}
impl std::error::Error for HttpError {}
type HttpResult<T> = Result<T, HttpError>;

struct Request {
    method: String,
    path: String,
    body: Vec<u8>,
}
struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    attachment: Option<&'static str>,
}
impl Response {
    fn json(status: u16, value: &impl serde::Serialize) -> HttpResult<Self> {
        Self::json_bounded(status, value, MAX_JSON_RESPONSE)
    }
    fn json_bounded(status: u16, value: &impl serde::Serialize, limit: usize) -> HttpResult<Self> {
        let mut out = JsonBuffer {
            bytes: Vec::with_capacity(limit),
            limit,
        };
        serde_json::to_writer(&mut out, value).map_err(|error| HttpError::new(500, format!("encode API response: {error}")))?;
        Ok(Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: out.bytes,
            attachment: None,
        })
    }
}
struct JsonBuffer {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for JsonBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other(format!("API response exceeds {} bytes", self.limit)));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

trait WebStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> WebStream for T {}

struct SocketPath(PathBuf);
impl Drop for SocketPath {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0) {
            log::warn!("remove CarLife Web socket {} during shutdown: {error:?}", self.0.display());
        }
    }
}

/// System Web proxies application data/actions to this owner-only socket.
pub async fn serve_unix(path: &std::path::Path, state: Arc<WebState>, shutdown: watch::Receiver<bool>) -> AppResult<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let parent = path
        .parent()
        .ok_or("CarLife Web socket needs a parent directory")?;
    std::fs::create_dir_all(parent).map_err(|error| format!("create CarLife Web socket directory {}: {error:?}", parent.display()))?;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => match UnixStream::connect(path).await {
            Ok(_) => return Err(format!("CarLife Web socket {} is already served by another process", path.display()).into()),
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                log::warn!("remove stale CarLife Web socket {}: {error:?}", path.display());
                std::fs::remove_file(path).map_err(|error| format!("remove stale CarLife Web socket {}: {error:?}", path.display()))?;
            }
            Err(error) => return Err(format!("inspect existing CarLife Web socket {}: {error:?}", path.display()).into()),
        },
        Ok(_) => return Err(format!("CarLife Web socket path {} exists and is not a socket", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => log::debug!("create CarLife Web socket {}: {error}", path.display()),
        Err(error) => return Err(format!("inspect CarLife Web socket path {}: {error:?}", path.display()).into()),
    }
    let listener =
        Arc::new(UnixListener::bind(path).map_err(|error| format!("bind CarLife Web Unix socket {}: {error:?}", path.display()))?);
    let _cleanup = SocketPath(path.into());
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    serve_streams(
        move || {
            let listener = listener.clone();
            async move {
                listener
                    .accept()
                    .await
                    .map(|(stream, peer)| (stream, format!("{peer:?}")))
            }
        },
        state,
        shutdown,
    )
    .await
}

#[cfg(test)]
async fn serve(listener: tokio::net::TcpListener, state: Arc<WebState>, shutdown: watch::Receiver<bool>) -> AppResult<()> {
    let listener = Arc::new(listener);
    serve_streams(
        move || {
            let listener = listener.clone();
            async move {
                listener
                    .accept()
                    .await
                    .map(|(stream, peer)| (stream, peer.to_string()))
            }
        },
        state,
        shutdown,
    )
    .await
}

async fn serve_streams<S, F, Fut>(mut accept: F, state: Arc<WebState>, mut shutdown: watch::Receiver<bool>) -> AppResult<()>
where
    S: WebStream + 'static,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = io::Result<(S, String)>>,
{
    let mut clients = JoinSet::new();
    while !*shutdown.borrow() {
        while let Some(result) = clients.try_join_next() {
            if let Err(error) = result {
                log::error!("web client task failed: {error}");
            }
        }
        tokio::select! {
            changed = shutdown.changed() => { changed.map_err(|error| format!("web shutdown watch closed: {error}"))?; }
            finished = clients.join_next(), if !clients.is_empty() => {
                if let Some(Err(error)) = finished { log::error!("web client task failed: {error}"); }
            }
            incoming = accept() => {
                let (mut socket, peer) = incoming.map_err(|error| format!("accept web client: {error}"))?;
                if clients.len() == 4 {
                        log::warn!("web client {peer} rejected: all four client slots busy");
                        let response = Response::json(503, &json!({"error":"four web clients are already active"}))?;
                        let reject = async {
                            write_response(&mut socket, &response).await?;
                            close_rejected_request(&mut socket).await
                        };
                        match timeout(Duration::from_millis(500), reject).await {
                            Ok(Ok(())) => (),
                            Ok(Err(error)) => log::warn!("write busy response to {peer}: {error}"),
                            Err(error) => log::warn!("write busy response to {peer} timed out: {error}"),
                        }
                        continue;
                }
                let state = state.clone();
                clients.spawn(async move {
                    match timeout(CLIENT_TIMEOUT, handle_client(socket, state)).await {
                        Ok(Ok(())) => (),
                        Ok(Err(error)) => log::warn!("web client {peer}: {error}"),
                        Err(error) => log::warn!("web client {peer} exceeded 35 second lifetime: {error}"),
                    }
                });
            }
        }
    }
    clients.abort_all();
    while let Some(result) = clients.join_next().await {
        if let Err(error) = result {
            if error.is_cancelled() {
                log::debug!("web client cancelled during shutdown: {error}");
            } else {
                log::error!("web client failed during shutdown: {error}");
            }
        }
    }
    Ok(())
}

async fn handle_client(mut socket: impl WebStream, state: Arc<WebState>) -> AppResult<()> {
    let request = match timeout(READ_TIMEOUT, read_request(&mut socket)).await {
        Ok(result) => result,
        Err(error) => Err(HttpError::new(408, format!("request read timed out: {error}"))),
    };
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            return send_error(&mut socket, &error).await;
        }
    };
    let response = match route(&request, &state).await {
        Ok(response) => response,
        Err(error) => {
            return send_error(&mut socket, &error).await;
        }
    };
    timeout(WRITE_TIMEOUT, write_response(&mut socket, &response))
        .await
        .map_err(|error| format!("HTTP response write timed out: {error}"))??;
    Ok(())
}

async fn send_error(socket: &mut impl WebStream, error: &HttpError) -> AppResult<()> {
    log::warn!("web request rejected: {error}");
    let response = Response::json(error.status, &json!({"error":error.message}))?;
    timeout(WRITE_TIMEOUT, write_response(socket, &response))
        .await
        .map_err(|error| format!("HTTP error response timed out: {error}"))??;
    close_rejected_request(socket).await?;
    Ok(())
}

// A close with unread request bytes can send RST and hide the HTTP error. Send
// FIN first, then drain only a bounded amount/time before closing the read side.
async fn close_rejected_request(socket: &mut impl WebStream) -> io::Result<()> {
    socket.shutdown().await?;
    let drain = async {
        let mut bytes = [0; 1024];
        let mut remaining = MAX_HEADERS + MAX_CONFIG_BYTES;
        while remaining != 0 {
            let limit = remaining.min(bytes.len());
            let count = socket.read(&mut bytes[..limit]).await?;
            if count == 0 {
                return Ok::<_, io::Error>(());
            }
            remaining -= count;
        }
        log::warn!("rejected HTTP request exceeded bounded close drain; closing read side");
        Ok(())
    };
    match timeout(Duration::from_millis(200), drain).await {
        Ok(result) => result,
        Err(error) => {
            log::debug!("rejected HTTP request did not close within bounded drain time: {error}");
            Ok(())
        }
    }
}

async fn read_request(socket: &mut impl WebStream) -> HttpResult<Request> {
    let mut received = Vec::with_capacity(MAX_HEADERS + 1024);
    let header_end = loop {
        if let Some(at) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            if at + 4 > MAX_HEADERS {
                return Err(HttpError::new(431, "headers exceed 8 KiB"));
            }
            break at + 4;
        }
        if received.len() >= MAX_HEADERS {
            return Err(HttpError::new(431, "headers exceed 8 KiB"));
        }
        let mut bytes = [0; 1024];
        let count = socket
            .read(&mut bytes)
            .await
            .map_err(|error| HttpError::new(400, format!("read request headers: {error}")))?;
        if count == 0 {
            return Err(HttpError::new(400, "incomplete request headers"));
        }
        received.extend_from_slice(&bytes[..count]);
    };
    let headers =
        std::str::from_utf8(&received[..header_end]).map_err(|error| HttpError::new(400, format!("headers are not UTF-8: {error}")))?;
    let parsed = parse_headers(headers)?;
    let buffered = received.len() - header_end;
    if buffered > parsed.length {
        return Err(HttpError::new(400, "unexpected bytes after request body"));
    }
    let mut body = Vec::with_capacity(parsed.length);
    body.extend_from_slice(&received[header_end..]);
    body.resize(parsed.length, 0);
    socket
        .read_exact(&mut body[buffered..])
        .await
        .map_err(|error| HttpError::new(400, format!("read request body: {error}")))?;
    Ok(Request {
        method: parsed.method,
        path: parsed.path,
        body,
    })
}

struct ParsedHeaders {
    method: String,
    path: String,
    length: usize,
}
fn parse_headers(headers: &str) -> HttpResult<ParsedHeaders> {
    let mut lines = headers.split("\r\n");
    let mut start = lines
        .next()
        .ok_or_else(|| HttpError::new(400, "missing request line"))?
        .split(' ');
    let method = start.next().unwrap_or_default();
    let path = start.next().unwrap_or_default();
    let version = start.next().unwrap_or_default();
    if start.next().is_some() || !["HTTP/1.0", "HTTP/1.1"].contains(&version) || !["GET", "POST"].contains(&method) {
        return Err(HttpError::new(405, "only GET and POST using HTTP/1.0 or HTTP/1.1 are supported"));
    }
    if !path.starts_with('/') || path.len() > 256 || !path.bytes().all(|c| (33..=126).contains(&c)) {
        return Err(HttpError::new(400, "invalid request target"));
    }
    let mut host = None;
    let mut origin = None;
    let mut content_type = None;
    let mut length = None;
    for (index, line) in lines.take_while(|line| !line.is_empty()).enumerate() {
        if index >= MAX_HEADER_COUNT {
            return Err(HttpError::new(431, "more than 32 headers"));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HttpError::new(400, "malformed header"))?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c))
            || value.bytes().any(|c| c < 32 && c != b'\t' || c == 127)
        {
            return Err(HttpError::new(400, "invalid header characters"));
        }
        let value = value.trim();
        let slot = match name.to_ascii_lowercase().as_str() {
            "host" => Some(&mut host),
            "origin" => Some(&mut origin),
            "content-type" => Some(&mut content_type),
            "content-length" => {
                if length.is_some() || value.is_empty() || !value.bytes().all(|c| c.is_ascii_digit()) {
                    return Err(HttpError::new(400, "invalid or duplicate Content-Length"));
                }
                let size: usize = value
                    .parse()
                    .map_err(|error| HttpError::new(413, format!("invalid Content-Length: {error}")))?;
                if size > MAX_CONFIG_BYTES {
                    return Err(HttpError::new(413, "request body exceeds 16 KiB"));
                }
                length = Some(size);
                None
            }
            "transfer-encoding" => {
                return Err(HttpError::new(400, "Transfer-Encoding is unsupported"));
            }
            _ => None,
        };
        if let Some(slot) = slot {
            if slot.replace(value).is_some() {
                return Err(HttpError::new(400, "duplicate security or framing header"));
            }
        }
    }
    let host = host.ok_or_else(|| HttpError::new(400, "Host is required"))?;
    let host = authority(host)?;
    if let Some(origin) = origin {
        let origin = origin
            .strip_prefix("http://")
            .ok_or_else(|| HttpError::new(403, "Origin must match this HTTP server"))?;
        if authority(origin)? != host {
            return Err(HttpError::new(403, "cross-origin request rejected"));
        }
    }
    if method == "POST" {
        if length.is_none() {
            return Err(HttpError::new(411, "Content-Length is required for JSON mutations"));
        }
        if !content_type.is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        }) {
            return Err(HttpError::new(415, "mutations require application/json"));
        }
    } else if length.is_some_and(|length| length != 0) {
        return Err(HttpError::new(400, "GET requests must not have a body"));
    }
    Ok(ParsedHeaders {
        method: method.into(),
        path: path.into(),
        length: length.unwrap_or(0),
    })
}

fn authority(value: &str) -> HttpResult<String> {
    if value.is_empty()
        || value.len() > 255
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
    {
        return Err(HttpError::new(403, "invalid Host or Origin authority"));
    }
    Ok(value
        .to_ascii_lowercase()
        .strip_suffix(":80")
        .unwrap_or(value)
        .to_ascii_lowercase())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DebugUpdate {
    capture_id: Option<u64>,
    debug_mode: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyRequest {}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum DuplexRequest {
    Original {},
    WithMode { mode: String, probe_id: String },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetRequest {
    erase_pairings: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CarTestMarker {
    label: String,
}
fn json_body<T: serde::de::DeserializeOwned>(request: &Request) -> HttpResult<T> {
    serde_json::from_slice(&request.body).map_err(|error| HttpError::new(400, format!("invalid JSON request: {error}")))
}

fn web_config(config: &Config) -> Value {
    let mut value = json!(config);
    value
        .as_object_mut()
        .expect("config object")
        .remove("password");
    value
}

fn status_response(state: &WebState) -> HttpResult<Response> {
    let mut status = state.diagnostics.status();
    status["sections"]["configuration"]["applied_siri_reply_channel"] = json!(state.applied_config.siri_reply_channel);
    Response::json(200, &status)
}

async fn route(request: &Request, state: &Arc<WebState>) -> HttpResult<Response> {
    let path = request
        .path
        .strip_prefix("/carlife")
        .filter(|path| path.starts_with('/'))
        .unwrap_or("");
    match (request.method.as_str(), path) {
        ("GET", "/api/status") => status_response(state),
        ("GET", "/api/timeline") => Response::json_bounded(200, &state.diagnostics.timeline_snapshot(), EXPORT_BUDGET),
        ("GET", "/api/diagnostics") => Response::json_bounded(200, &state.diagnostics.export(), EXPORT_BUDGET),
        ("POST", "/api/status") => {
            let update: DebugUpdate = json_body(request)?;
            state
                .diagnostics
                .set_capture(update.debug_mode, update.capture_id);
            status_response(state)
        }
        ("POST", "/api/diag/mark") => {
            let marker: CarTestMarker = json_body(request)?;
            let label = marker.label.trim();
            if label.is_empty() || label.len() > 240 || label.chars().any(char::is_control) {
                return Err(HttpError::new(
                    400,
                    "marker must contain 1–240 UTF-8 bytes without control characters",
                ));
            }
            state
                .diagnostics
                .record(log::Level::Warn, "car-test-marker", label);
            state
                .diagnostics
                .event(json!({"event":"car_test_marker","label":label}));
            Response::json(200, &json!({"recorded":true,"label":label}))
        }
        ("GET", "/api/config") => Response::json(200, &web_config(&state.config.read().expect("config poisoned"))),
        ("POST", "/api/config") => {
            let body: Value = json_body(request)?;
            let keep_password = body.get("password").is_none();
            let mut replacement: Config =
                serde_json::from_value(body).map_err(|error| HttpError::new(400, format!("invalid configuration: {error}")))?;
            let config_state = state.config.clone();
            let next_call = state.next_call.clone();
            let next_hangup_recovery = state.next_hangup_recovery.clone();
            let path = state.config_path.clone();
            let ram_only = state.ram_only;
            let result = tokio::task::spawn_blocking(move || -> HttpResult<(bool, Config)> {
                let mut guard = config_state.write().expect("config poisoned");
                if keep_password {
                    replacement.password.clone_from(&guard.password);
                }
                replacement
                    .validate(ram_only)
                    .map_err(|error| HttpError::new(400, format!("invalid configuration: {error}")))?;
                let changed = replacement
                    .save(&path, ram_only)
                    .map_err(|error| HttpError::new(500, format!("save config atomically: {error}")))?;
                *guard = replacement.clone();
                next_call.send_replace(replacement.telephony_mode);
                next_hangup_recovery.send_replace(replacement.hangup_recovery);
                Ok((changed, replacement))
            })
            .await
            .map_err(|error| HttpError::new(500, format!("configuration worker failed: {error}")))??;
            let restart_required = result.1.restart_required_from(&state.applied_config);
            let network_requires_system_apply = result
                .1
                .network_requires_system_apply(&state.applied_config);
            let applied_network = json!({"ssid":state.applied_config.ssid,"iface":state.applied_config.iface,"wifi_channel":state.applied_config.wifi_channel});
            state.diagnostics.set_status("configuration",json!({"requires_restart":restart_required,"network_requires_system_apply":network_requires_system_apply,"applied_network":applied_network,"network_source":"system-provided c2a Wi-Fi snapshot","live_fields":["telephony_mode","hangup_recovery"]}));
            Response::json(
                200,
                &json!({"changed":result.0,"requires_restart":restart_required,"network_requires_system_apply":network_requires_system_apply,"applied_network":applied_network,"live_fields":["telephony_mode","hangup_recovery"],"config":web_config(&result.1)}),
            )
        }
        ("POST", "/api/restart") => {
            let _: EmptyRequest = json_body(request)?;
            Response::json(
                200,
                &json!({"requires_restart":true,"managed_by":"system","restart_uri":"/system/api/app/restart"}),
            )
        }
        ("POST", "/api/factory-reset") => {
            let reset: ResetRequest = json_body(request)?;
            let removed = if reset.erase_pairings {
                (state.erase_pairings)().await.map_err(|error| {
                    HttpError::new(
                        500,
                        format!("quiesce ingress and erase pairings before configuration reset: {error:#?}"),
                    )
                })?
            } else {
                0
            };
            let config_state = state.config.clone();
            let next_call = state.next_call.clone();
            let next_hangup_recovery = state.next_hangup_recovery.clone();
            let path = state.config_path.clone();
            let ram_only = state.ram_only;
            let applied = state.applied_config.clone();
            let config = tokio::task::spawn_blocking(move || -> HttpResult<Config> {
                let mut guard = config_state.write().expect("config poisoned");
                if reset.erase_pairings && applied.persist_dir != guard.persist_dir {
                    // A saved directory change takes effect only after restart;
                    // the just-stopped ingress still owned files in the old directory.
                    applied
                        .erase_pairing_files(ram_only)
                        .map_err(|error| HttpError::new(500, format!("erase applied CarLife pairing files: {error:#?}")))?;
                }
                Config::restore_defaults(&path, reset.erase_pairings, ram_only)
                    .map_err(|error| HttpError::new(500, format!("restore CarLife configuration and pairing files: {error:#?}")))?;
                let config = Config::load(&path, ram_only)
                    .map_err(|error| HttpError::new(500, format!("reload restored CarLife configuration: {error:#?}")))?;
                *guard = config.clone();
                next_call.send_replace(config.telephony_mode);
                next_hangup_recovery.send_replace(config.hangup_recovery);
                Ok(config)
            })
            .await
            .map_err(|error| HttpError::new(500, format!("CarLife reset worker failed: {error:?}")))??;
            state.diagnostics.event(json!({"event":"carlife_defaults_restored","erase_pairings":reset.erase_pairings,"bluetooth_pairings_removed":removed,"requires_restart":true}));
            Response::json(
                200,
                &json!({"restored":true,"erase_pairings":reset.erase_pairings,"bluetooth_pairings_removed":removed,"requires_restart":true,"network_requires_system_apply":config.network_requires_system_apply(&state.applied_config)}),
            )
        }
        ("POST", "/api/diag/ch4_ch5_duplex") => {
            let (reply, receiver) = oneshot::channel();
            let action = match json_body(request)? {
                DuplexRequest::Original {} => DiagnosticAction::DuplexTest { reply },
                DuplexRequest::WithMode { mode, probe_id } => {
                    if probe_id.trim().is_empty() || probe_id.len() > 64 {
                        return Err(HttpError::new(400, "probe_id must be nonblank and at most 64 bytes"));
                    }
                    if mode == "cancel" {
                        DiagnosticAction::CancelProbe { probe_id, reply }
                    } else {
                        let mode = serde_json::from_value(Value::String(mode))
                            .map_err(|error| HttpError::new(400, format!("invalid audio probe mode: {error}")))?;
                        DiagnosticAction::AudioProbe { mode, probe_id, reply }
                    }
                }
            };
            enqueue(state, action)?;
            Response::json(200, &action_reply(receiver).await?)
        }
        ("POST", "/api/diag/hu-sample.json") => {
            let _: EmptyRequest = json_body(request)?;
            let sample = state.hu_sample.clone();
            tokio::task::spawn_blocking(move || {
                let value = sample().ok_or_else(|| HttpError::new(409, "尚未收到 CarLife 握手报文"))?;
                let mut response = Response::json_bounded(200, &value, 256 * 1024)?;
                response.attachment = Some("hu-sample.json");
                Ok(response)
            })
            .await
            .map_err(|error| HttpError::new(500, format!("encode CarLife handshake sample: {error:?}")))?
        }
        ("GET", "/api/diag/record_ch5.wav") => {
            let (reply, receiver) = oneshot::channel();
            enqueue(state, DiagnosticAction::RecordCh5 { reply })?;
            let bytes = action_reply(receiver).await?;
            if bytes.len() > 1024 * 1024 {
                return Err(HttpError::new(500, "CH5 WAV action exceeds 1 MiB limit"));
            }
            Ok(Response {
                status: 200,
                content_type: "audio/wav",
                body: bytes,
                attachment: Some("ch5-5s.wav"),
            })
        }
        ("POST", "/api/diag/test_hud") => {
            let _: EmptyRequest = json_body(request)?;
            let (reply, receiver) = oneshot::channel();
            enqueue(state, DiagnosticAction::TestHud { reply })?;
            Response::json(200, &action_reply(receiver).await?)
        }
        ("POST", "/api/diag/recover_main_audio") => {
            let _: EmptyRequest = json_body(request)?;
            let (reply, receiver) = oneshot::channel();
            enqueue(state, DiagnosticAction::RecoverMainAudio { reply })?;
            Response::json(200, &action_reply(receiver).await?)
        }
        ("POST", "/api/diag/borrow_main_audio") => {
            let _: EmptyRequest = json_body(request)?;
            let (reply, receiver) = oneshot::channel();
            enqueue(state, DiagnosticAction::BorrowMainAudio { reply })?;
            Response::json(200, &action_reply(receiver).await?)
        }
        _ => Err(HttpError::new(404, "route not found")),
    }
}

fn enqueue(state: &WebState, action: DiagnosticAction) -> HttpResult<()> {
    state.actions.try_send(action).map_err(|error| match error {
        mpsc::error::TrySendError::Full(_) => HttpError::new(503, "diagnostic action queue is full"),
        mpsc::error::TrySendError::Closed(_) => HttpError::new(409, "hardware action bridge is unavailable"),
    })
}
async fn action_reply<T>(receiver: oneshot::Receiver<AppResult<T>>) -> HttpResult<T> {
    timeout(ACTION_TIMEOUT, receiver)
        .await
        .map_err(|error| HttpError::new(504, format!("hardware action exceeded 10 seconds: {error}")))?
        .map_err(|error| HttpError::new(503, format!("hardware action reply channel closed: {error}")))?
        .map_err(|error| HttpError::new(409, format!("hardware action could not run: {error}")))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Internal Server Error",
    }
}
fn headers(status: u16, content_type: &str) -> String {
    format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'\r\n",
        reason(status)
    )
}
async fn write_response(socket: &mut impl WebStream, response: &Response) -> io::Result<()> {
    let mut head = headers(response.status, response.content_type);
    if let Some(name) = response.attachment {
        head.push_str(&format!("Content-Disposition: attachment; filename=\"{name}\"\r\n"));
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", response.body.len()));
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(&response.body).await?;
    socket.flush().await
}

#[cfg(test)]
#[path = "../tests/web_http.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/web_unix.rs"]
mod unix_tests;
