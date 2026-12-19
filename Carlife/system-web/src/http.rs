use crate::{State, diagnostics, helper, proxy, system_status, unavailable};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};
const HEADERS: usize = 8192;
const BODY: usize = 16 * 1024;
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}
pub(crate) struct Response {
    pub status: u16,
    pub kind: &'static str,
    pub body: Vec<u8>,
    pub reboot: bool,
}
impl Response {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            kind: "application/json; charset=utf-8",
            body: serde_json::to_vec(&value).expect("serialize JSON Value"),
            reboot: false,
        }
    }
    fn error(status: u16, message: impl Into<String>) -> Self {
        let message = message.into();
        unavailable("HTTP request", &message);
        Self::json(status, json!({"error":message}))
    }
}
type Job = (TcpStream, Request);
fn pool<T: Send + 'static>(
    name: &str,
    count: usize,
    capacity: usize,
    stack: usize,
    run: impl Fn(T) + Send + Sync + 'static,
) -> io::Result<SyncSender<T>> {
    let (tx, rx) = mpsc::sync_channel(capacity);
    let rx = Arc::new(Mutex::new(rx));
    let run = Arc::new(run);
    for index in 0..count {
        let rx = rx.clone();
        let run = run.clone();
        thread::Builder::new()
            .name(format!("{name}-{index}"))
            .stack_size(stack)
            .spawn(move || {
                loop {
                    let job = rx.lock().expect("worker queue mutex").recv();
                    match job {
                        Ok(job) => run(job),
                        Err(error) => {
                            unavailable("worker queue closed during server shutdown", error);
                            break;
                        }
                    }
                }
            })?;
    }
    Ok(tx)
}
fn enqueue(sender: &SyncSender<Job>, job: Job) {
    if let Err(error) = sender.try_send(job) {
        let (mut stream, _) = match error {
            TrySendError::Full(job) | TrySendError::Disconnected(job) => job,
        };
        if let Err(error) = write_response(&mut stream, &Response::error(503, "request pool is busy")) {
            unavailable("write pool busy response", error);
        }
    }
}
pub(crate) fn serve(listener: TcpListener, state: Arc<State>, shutdown: Arc<AtomicBool>) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let proxy_state = state.clone();
    let proxies = pool("app-proxy", 2, 2, 512 * 1024, move |(mut socket, request): Job| {
        let mut mode_request = false;
        if request.method == "POST" && request.path == "/carlife/api/status" {
            let value: Value = serde_json::from_slice(&request.body).expect("validated proxy JSON");
            if value.as_object().expect("validated object").len() == 1 {
                if let Some(enabled) = value.get("debug_mode").and_then(Value::as_bool) {
                    if let Err(error) = diagnostics::track_app_debug(&proxy_state, enabled) {
                        if let Err(error) = write_response(
                            &mut socket,
                            &Response::error(503, format!("start bounded detailed logging: {error:?}")),
                        ) {
                            unavailable("send diagnostic lease failure", error);
                        }
                        return;
                    }
                    mode_request = true;
                }
            }
        }
        let upstream = if mode_request {
            diagnostics::apply_app_debug(&proxy_state).1
        } else {
            proxy::exchange(&proxy_state.config, &request)
        };
        let response = match upstream {
            Ok(response) => response,
            Err(error) => Response::error(
                if error.kind() == io::ErrorKind::TimedOut { 504 } else { 503 },
                format!("CarLife unavailable: {error:?}"),
            ),
        };
        if request.method == "GET" && request.path == "/carlife/api/status" && response.status == 200 {
            if let Err(error) = diagnostics::cache_business(&proxy_state, &response) {
                let error = unavailable("cache requested CarLife status", error);
                proxy_state.business.lock().expect("business cache mutex").1 = Some(error);
            }
        }
        if let Err(error) = write_response(&mut socket, &response) {
            unavailable("send CarLife proxy response", error);
        }
    })?;
    let archive_state = state.clone();
    let archives = pool("archive", 1, 0, 2 * 1024 * 1024, move |(mut socket, _request): Job| {
        if let Err(error) = diagnostics::send_bundle(&mut socket, &archive_state) {
            unavailable("stream diagnostic bundle", error);
        }
    })?;
    let systems = pool("system", 4, 4, 512 * 1024, move |mut socket: TcpStream| {
        match read_request(&mut socket) {
            Ok(request) if proxy::allowed(&request.method, &request.path) => enqueue(&proxies, (socket, request)),
            Ok(request) if request.method == "GET" && request.path == "/system/api/diagnostics/bundle.tar.gz" => {
                enqueue(&archives, (socket, request))
            }
            Ok(request) => {
                let response = route(&state, &request);
                match write_response(&mut socket, &response) {
                    Ok(()) if response.reboot => {
                        if let Err(error) = helper::command(&state.config.reboot, &[], state.config.helper_timeout, 4096) {
                            unavailable("reboot after HTTP acknowledgement", error);
                        }
                    }
                    Ok(()) => (),
                    Err(error) => {
                        unavailable("send system HTTP response", error);
                    }
                }
            }
            Err((status, error)) => {
                if let Err(error) = write_response(&mut socket, &Response::error(status, error)) {
                    unavailable("send invalid request response", error);
                }
                if let Err(error) = drain_rejected(&mut socket) {
                    unavailable("drain rejected request after response", error);
                }
            }
        }
    })?;
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut socket, _)) => {
                // BSD accepts inherit listener O_NONBLOCK; request reads use timeouts.
                socket.set_nonblocking(false)?;
                socket.set_read_timeout(Some(Duration::from_secs(2)))?;
                socket.set_write_timeout(Some(Duration::from_secs(2)))?;
                match systems.try_send(socket) {
                    Ok(()) => (),
                    Err(TrySendError::Full(stream)) => {
                        socket = stream;
                        socket.set_write_timeout(Some(Duration::from_millis(50)))?;
                        if let Err(error) = write_response(&mut socket, &Response::error(503, "system request pool is busy")) {
                            unavailable("reject system request", error);
                        }
                    }
                    Err(TrySendError::Disconnected(_)) => return Err(io::Error::other("system worker queue disconnected")),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                use std::os::fd::AsRawFd;
                let mut fd = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut fd, 1, -1) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                    unavailable("wait for HTTP client interrupted", error);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
fn drain_rejected(socket: &mut TcpStream) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_millis(50)))?;
    let end = Instant::now() + Duration::from_millis(100);
    let mut left = HEADERS + BODY;
    let mut buffer = [0; 1024];
    while left > 0 && Instant::now() < end {
        let limit = left.min(buffer.len());
        let count = socket.read(&mut buffer[..limit])?;
        if count == 0 {
            return Ok(());
        }
        left -= count;
    }
    Ok(())
}
fn read_request(socket: &mut TcpStream) -> Result<Request, (u16, String)> {
    let end = Instant::now() + Duration::from_secs(3);
    let mut data = Vec::new();
    let mut byte = [0];
    while !data.ends_with(b"\r\n\r\n") {
        if data.len() >= HEADERS {
            return Err((431, "headers exceed 8 KiB".into()));
        }
        if Instant::now() >= end {
            return Err((408, "request deadline exceeded".into()));
        }
        if socket
            .read(&mut byte)
            .map_err(|e| (408, format!("read HTTP header: {e:?}")))?
            == 0
        {
            return Err((400, "incomplete headers".into()));
        }
        data.push(byte[0]);
    }
    let headers = std::str::from_utf8(&data).map_err(|e| (400, format!("headers are not UTF-8: {e:?}")))?;
    let mut lines = headers.split("\r\n");
    let parts: Vec<_> = lines.next().expect("request line").split(' ').collect();
    if parts.len() != 3 || parts[2] != "HTTP/1.1" || !parts[1].starts_with('/') || parts[1].len() > 512 {
        return Err((400, "invalid HTTP/1.1 request line".into()));
    }
    let method = parts[0].to_string();
    let path = parts[1].to_string();
    if method != "GET" && method != "POST" {
        return Err((405, "only GET and POST are supported".into()));
    }
    let mut length = None;
    let mut control = false;
    let mut control_seen = false;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (key, value) = line
            .split_once(':')
            .ok_or((400, "invalid HTTP header".into()))?;
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err((400, "duplicate Content-Length".into()));
            }
            length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| (400, format!("invalid Content-Length: {e:?}")))?,
            );
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err((400, "Transfer-Encoding is unsupported".into()));
        }
        if key.eq_ignore_ascii_case("x-p2l-control") {
            if control_seen {
                return Err((400, "duplicate X-P2L-Control".into()));
            }
            control_seen = true;
            control = value.trim() == "1";
        }
    }
    let length = length.unwrap_or(0);
    if length > BODY {
        return Err((413, "JSON request body exceeds 16 KiB".into()));
    }
    // Read a bounded body before sending an error, avoiding TCP reset hiding the response.
    let mut body = vec![0; length];
    let mut offset = 0;
    while offset < length {
        if Instant::now() >= end {
            return Err((408, "request deadline exceeded".into()));
        }
        let n = socket
            .read(&mut body[offset..])
            .map_err(|e| (408, format!("read HTTP body: {e:?}")))?;
        if n == 0 {
            return Err((400, "incomplete request body".into()));
        }
        offset += n;
    }
    if method == "POST" && !control {
        return Err((403, "POST requires X-P2L-Control: 1".into()));
    }
    if method == "POST" {
        let value: Value = serde_json::from_slice(&body).map_err(|e| (400, format!("invalid JSON: {e:?}")))?;
        if path == "/carlife/api/status" && value.get("capture_id").is_some() {
            return Err((400, "capture_id is assigned by the diagnostic session".into()));
        }
        if !value.is_object() {
            return Err((400, "JSON body must be an object".into()));
        }
    } else if length != 0 {
        return Err((400, "GET request body is unsupported".into()));
    }
    Ok(Request { method, path, body })
}
struct TimedSocket<'a> {
    socket: &'a mut TcpStream,
    end: Instant,
}
impl Write for TimedSocket<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "HTTP response exceeded 5 seconds"));
        }
        self.socket
            .set_write_timeout(Some(left.min(Duration::from_secs(2))))?;
        self.socket.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
pub(crate) fn write_response(socket: &mut TcpStream, response: &Response) -> io::Result<()> {
    let mut writer = TimedSocket {
        socket,
        end: Instant::now() + Duration::from_secs(5),
    };
    write!(
        writer,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        response.status,
        reason(response.status),
        response.kind,
        response.body.len()
    )?;
    writer.write_all(&response.body)?;
    writer.flush()?;
    writer.socket.shutdown(Shutdown::Write)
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
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Response",
    }
}
fn route(state: &Arc<State>, request: &Request) -> Response {
    let path = request.path.as_str();
    if request.method == "GET" {
        let asset = match path {
            "/" | "/system/" => Some(("system.html", "text/html; charset=utf-8")),
            "/carlife/" => Some(("carlife.html", "text/html; charset=utf-8")),
            "/system/diagnostics/" => Some(("diagnostics.html", "text/html; charset=utf-8")),
            "/assets/common.css" => Some(("common.css", "text/css; charset=utf-8")),
            "/assets/common.js" => Some(("common.js", "text/javascript; charset=utf-8")),
            "/assets/system.js" => Some(("system.js", "text/javascript; charset=utf-8")),
            "/assets/carlife.js" => Some(("carlife.js", "text/javascript; charset=utf-8")),
            "/assets/diagnostics.js" => Some(("diagnostics.js", "text/javascript; charset=utf-8")),
            _ => None,
        };
        if let Some((name, kind)) = asset {
            return match diagnostics::read_bounded(&state.config.assets.join(name), 256 * 1024) {
                Ok((body, false)) => Response {
                    status: 200,
                    kind,
                    body,
                    reboot: false,
                },
                Ok((_, true)) => Response::error(500, "static asset exceeds 256 KiB"),
                Err(error) => Response::error(503, format!("read asset {name}: {error:?}")),
            };
        }
        match path {
            "/system/api/identity" => return helper_result(helper::json(&state.config.device_helper, &["status"], &state.config), 200),
            "/system/api/status" => {
                let (device, device_error) = optional(
                    helper::json(&state.config.device_helper, &["status"], &state.config),
                    "device status",
                );
                let (app, app_error) = optional(helper::json(&state.config.app_helper, &["status"], &state.config), "app status");
                let (snapshot, snapshot_error) = diagnostics::business_status(state);
                return Response::json(
                    200,
                    json!({"device":device,"device_error":device_error,"app":app,"app_error":app_error,"system":system_status(),"services":{},"services_error":"no independent service-status helper provided","carlife_snapshot":snapshot,"snapshot_error":snapshot_error}),
                );
            }
            "/system/api/diagnostics/status" => return Response::json(200, diagnostics::session_status(state)),
            "/system/api/logs" | "/system/api/logs?source=app" | "/system/api/logs?source=system" | "/system/api/logs?source=kernel" => {
                return Response {
                    status: 200,
                    kind: "text/plain; charset=utf-8",
                    body: diagnostics::logs(&state.config, path),
                    reboot: false,
                };
            }
            _ => return Response::error(404, "unknown endpoint"),
        }
    }
    let body: Value = serde_json::from_slice(&request.body).expect("validated request JSON");
    if path.starts_with("/system/api/diagnostics/") {
        return match diagnostics::action(state, path, &body) {
            Ok(value) => Response::json(200, value),
            Err((status, error)) => Response::error(status, error),
        };
    }
    let _action = match state.action.try_lock() {
        Ok(lock) => lock,
        Err(std::sync::TryLockError::WouldBlock) => return Response::error(409, "another system action is running"),
        Err(error) => panic!("system action mutex poisoned: {error}"),
    };
    match path {
        "/system/api/name" => {
            let Some(name) = body.get("name").and_then(Value::as_str) else {
                return Response::error(400, "name must be a string");
            };
            if name.is_empty() || name.len() > 32 || !name.bytes().all(|b| (0x20..=0x7e).contains(&b)) || name.trim().is_empty() {
                return Response::error(400, "name must contain 1–32 printable ASCII bytes and not be blank");
            }
            helper_result(helper::json(&state.config.device_helper, &["set-name", name], &state.config), 200)
        }
        "/system/api/wifi-password" => {
            let Some(password) = body.get("password").and_then(Value::as_str) else {
                return Response::error(400, "password must be a string");
            };
            if !(8..=63).contains(&password.len()) || !password.bytes().all(|b| (0x20..=0x7e).contains(&b)) || password.trim().is_empty() {
                return Response::error(400, "password must contain 8–63 printable ASCII bytes and not be blank");
            }
            helper_result(
                helper::json_timeout(
                    &state.config.device_helper,
                    &["set-wifi-password"],
                    state.config.helper_timeout,
                    Some(password.as_bytes()),
                ),
                200,
            )
        }
        "/system/api/app/start" | "/system/api/app/stop" | "/system/api/app/restart" => helper_result(
            helper::json(
                &state.config.app_helper,
                &[path.rsplit('/').next().expect("action suffix")],
                &state.config,
            ),
            202,
        ),
        "/system/api/reboot" | "/system/api/reset-app" | "/system/api/factory-reset" => {
            if body.get("confirm") != Some(&Value::Bool(true)) {
                return Response::error(400, "confirm:true is required");
            }
            if path.ends_with("reset-app") {
                return helper_result(
                    helper::json_timeout(&state.config.device_helper, &["reset-app"], Duration::from_secs(15), None),
                    202,
                );
            }
            let mut response = if path.ends_with("factory-reset") {
                helper_result(
                    helper::json(&state.config.device_helper, &["request-factory-reset"], &state.config),
                    202,
                )
            } else {
                Response::json(202, json!({"accepted":true,"action":"reboot"}))
            };
            response.reboot = response.status == 202;
            response
        }
        _ => Response::error(404, "unknown endpoint"),
    }
}
fn helper_result(result: io::Result<Value>, status: u16) -> Response {
    match result {
        Ok(value) => Response::json(status, value),
        Err(error) => Response::error(503, format!("system helper failed: {error:?}")),
    }
}
fn optional(result: io::Result<Value>, operation: &str) -> (Value, Value) {
    match result {
        Ok(value) => (value, Value::Null),
        Err(error) => (Value::Null, Value::String(unavailable(operation, error))),
    }
}
