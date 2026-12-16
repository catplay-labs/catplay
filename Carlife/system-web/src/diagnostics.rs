use crate::{Config, State, helper, http::Request, proxy, unavailable};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Weak,
        mpsc::{Receiver, RecvTimeoutError, TrySendError},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const SOURCE_BUDGET: usize = 128 * 1024;
pub const BUNDLE_INPUT_BUDGET: usize = 1024 * 1024;
const ARCHIVE_OUTPUT_BUDGET: usize = 2 * 1024 * 1024;
const MAX_EVENTS: usize = 128;
const TAGS: &[&str] = &["dbus", "bluetooth", "wifi", "ssh", "web", "adb", "usb-console", "radio"];

#[derive(Default)]
pub(crate) struct Session {
    capture_id: Option<u64>,
    active: bool,
    id: Option<String>,
    detailed: bool,
    started_ms: Option<u64>,
    expires_ms: Option<u64>,
    deadline: Option<Instant>,
    app_available: Option<bool>,
    last_error: Option<String>,
    events: Vec<Value>,
}
fn capture_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after Unix epoch")
        .as_nanos() as u64
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after Unix epoch")
        .as_millis() as u64
}
fn session_json(session: &Session) -> Value {
    json!({"active":session.active,"id":session.id,"detailed":session.detailed,"started_ms":session.started_ms,"expires_ms":session.expires_ms,"app_available":session.app_available,"last_error":session.last_error})
}
fn expire(session: &mut Session) {
    if session
        .deadline
        .is_some_and(|deadline| Instant::now() >= deadline)
    {
        session.active = false;
        session.detailed = false;
        session.deadline = None;
        session
            .events
            .push(json!({"at_ms":now_ms(),"event":"collection expired"}));
        if session.events.len() > MAX_EVENTS {
            session.events.remove(0);
        }
    }
}
fn notify(state: &Arc<State>) -> io::Result<()> {
    let mut lease = state.lease.lock().expect("lease mutex");
    if let Some(sender) = lease.as_ref() {
        match sender.try_send(()) {
            Ok(()) => (),
            Err(TrySendError::Full(_)) => {
                eprintln!("p2l-system-web: diagnostic lease update coalesced");
            }
            Err(error @ TrySendError::Disconnected(_)) => {
                let message = unavailable("notify diagnostic lease", error);
                state.session.lock().expect("session mutex").last_error = Some(message.clone());
                return Err(io::Error::other(message));
            }
        }
    } else {
        let detailed = {
            let session = state.session.lock().expect("session mutex");
            session.active && session.detailed
        };
        if !detailed {
            return Ok(());
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        match start_lease(Arc::downgrade(state), rx) {
            Ok(()) => *lease = Some(tx),
            Err(error) => {
                let mut session = state.session.lock().expect("session mutex");
                session.active = false;
                session.detailed = false;
                session.deadline = None;
                let message = unavailable("start diagnostic lease timer", error);
                session.last_error = Some(message.clone());
                return Err(io::Error::other(message));
            }
        }
    }
    Ok(())
}
pub(crate) fn session_status(state: &State) -> Value {
    let mut session = state.session.lock().expect("session mutex");
    expire(&mut session);
    let mut value = session_json(&session);
    drop(session);
    value["sources"] = Value::Array(source_status(state));
    value
}
pub(crate) fn action(state: &Arc<State>, path: &str, body: &Value) -> Result<Value, (u16, String)> {
    let mut session = state.session.lock().expect("session mutex");
    expire(&mut session);
    match path {
        "/system/api/diagnostics/start" => {
            let detailed = body
                .get("detailed")
                .and_then(Value::as_bool)
                .ok_or((400, "detailed must be boolean".into()))?;
            if session.active {
                return Err((409, "a diagnostic session is already active".into()));
            }
            let now = now_ms();
            let duration = if detailed {
                state.config.detailed_timeout
            } else {
                Duration::from_secs(1800)
            };
            *session = Session {
                capture_id: detailed.then(capture_id),
                active: true,
                id: Some(format!("{now}-{}", std::process::id())),
                detailed,
                started_ms: Some(now),
                expires_ms: Some(now + duration.as_millis() as u64),
                deadline: Some(Instant::now() + duration),
                app_available: None,
                last_error: None,
                events: vec![json!({"at_ms":now,"event":"collection started","detailed":detailed})],
            };
        }
        "/system/api/diagnostics/mark" => {
            if !session.active {
                return Err((409, "no diagnostic session is active".into()));
            }
            let label = body
                .get("label")
                .and_then(Value::as_str)
                .ok_or((400, "label must be a string".into()))?;
            if label.trim().is_empty() || label.len() > 240 || label.chars().any(char::is_control) {
                return Err((400, "label must contain 1–240 bytes without control characters".into()));
            }
            if session.events.len() == MAX_EVENTS {
                session.events.remove(0);
            }
            session
                .events
                .push(json!({"at_ms":now_ms(),"event":"marker","label":redact_text(label.as_bytes())}));
        }
        "/system/api/diagnostics/stop" => {
            if session.active {
                session
                    .events
                    .push(json!({"at_ms":now_ms(),"event":"collection stopped"}));
                if session.events.len() > MAX_EVENTS {
                    session.events.remove(0);
                }
            }
            session.active = false;
            session.detailed = false;
            session.deadline = None;
        }
        _ => return Err((404, "unknown diagnostic action".into())),
    }
    let result = session_json(&session);
    drop(session);
    notify(state).map_err(|error| (503, format!("diagnostic lease failed: {error:?}")))?;
    Ok(result)
}

pub(crate) fn track_app_debug(state: &Arc<State>, enabled: bool) -> io::Result<()> {
    let mut session = state.session.lock().expect("session mutex");
    if enabled {
        let now = now_ms();
        if !session.active {
            session.id = Some(format!("{now}-{}", std::process::id()));
            session.started_ms = Some(now);
            session.events.clear();
        }
        if !session.detailed {
            session.capture_id = Some(capture_id());
        }
        session.active = true;
        session.detailed = true;
        session.expires_ms = Some(now + state.config.detailed_timeout.as_millis() as u64);
        session.deadline = Some(Instant::now() + state.config.detailed_timeout);
    } else if session.detailed {
        session.active = false;
        session.detailed = false;
        session.deadline = None;
    }
    if session.events.len() == MAX_EVENTS {
        session.events.remove(0);
    }
    session
        .events
        .push(json!({"at_ms":now_ms(),"event":"legacy app detailed-mode request","detailed":enabled}));
    drop(session);
    notify(state)
}

pub(crate) fn read_bounded(path: &Path, limit: usize) -> io::Result<(Vec<u8>, bool)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!("{} is not a regular file", path.display())));
    }
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    let truncated = data.len() > limit;
    data.truncate(limit);
    Ok((data, truncated))
}
fn sensitive(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "psk",
        "secret",
        "credential",
        "token",
        "private",
        "pairing",
        "pair_key",
        "link_key",
        "linkkey",
        "link key",
        "passphrase",
        "authentication",
        "auth_payload",
        "certificate",
        "raw_audio",
        "audio_frame",
        "video_frame",
        "h264",
        "pcm",
        "-----begin",
    ]
    .iter()
    .any(|needle| s.contains(needle))
        || s.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "pin" || word == "key")
        || s.split_whitespace().any(|word| word.len() > 256)
}
pub(crate) fn redact_text(bytes: &[u8]) -> String {
    filter_lines(&String::from_utf8_lossy(bytes), false)
}
fn filter_lines(text: &str, app_log: bool) -> String {
    let mut output = String::new();
    for line in text.lines() {
        // The RAM logger writes elapsed milliseconds, level and module before the message.
        let openlife = app_log
            && line
                .split_whitespace()
                .nth(2)
                .is_some_and(|target| target.starts_with("openlife_"));
        let line = if !openlife && sensitive(line) {
            "[redacted sensitive or binary log line]"
        } else {
            line
        };
        if output.len() + line.len() + 1 > SOURCE_BUDGET {
            output.push_str("[redacted text output budget reached]\n");
            break;
        }
        output.push_str(line);
        output.push('\n');
    }
    output
}
fn redact_json(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if matches!(key.as_str(), "protocol_tail" | "raw_hex") && value.is_string() {
                    continue;
                }
                if key == "log_tail"
                    && let Value::String(text) = value
                {
                    *text = filter_lines(text, true);
                } else if sensitive(key) || key.to_ascii_lowercase().contains("key") {
                    *value = Value::String("[redacted]".into());
                } else {
                    redact_json(value);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_json(item);
            }
        }
        Value::String(text) => {
            *text = redact_text(text.as_bytes()).trim_end().into();
        }
        _ => (),
    }
}
pub(crate) fn snapshot(config: &Config) -> io::Result<Value> {
    let (bytes, truncated) = read_bounded(&config.runtime.join("carlife-status.json"), SOURCE_BUDGET)?;
    if truncated {
        return Err(io::Error::other("CarLife snapshot exceeds 128 KiB"));
    }
    let mut value: Value = serde_json::from_slice(&bytes).map_err(|e| io::Error::other(format!("decode CarLife snapshot: {e:?}")))?;
    if value.get("schema_version").and_then(Value::as_u64) != Some(1) || !value.get("status").is_some_and(Value::is_object) {
        return Err(io::Error::other("unsupported or invalid CarLife snapshot schema"));
    }
    redact_json(&mut value);
    Ok(value)
}
// Missing rotations, snapshots and offline app sockets are normal. Report them to the caller without
// feeding the same message back into web.log on every poll.
fn optional_source_error(operation: &str, error: io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        format!("{operation}: {error:?}")
    } else {
        unavailable(operation, error)
    }
}
pub(crate) fn business_status(state: &State) -> (Value, Value) {
    let cache = state.business.lock().expect("business cache mutex");
    if let Some(value) = &cache.0 {
        return (value.clone(), cache.1.clone().map(Value::String).unwrap_or(Value::Null));
    }
    drop(cache);
    match snapshot(&state.config) {
        Ok(value) => (value, Value::Null),
        Err(error) => (
            Value::Null,
            Value::String(optional_source_error("last CarLife snapshot unavailable", error)),
        ),
    }
}
fn business_snapshot(state: &State) -> io::Result<Value> {
    let cache = state.business.lock().expect("business cache mutex");
    if let Some(value) = &cache.0 {
        return Ok(value.clone());
    }
    drop(cache);
    snapshot(&state.config)
}
fn app_diagnostics(config: &Config, budget: usize) -> io::Result<(Vec<u8>, bool)> {
    let response = proxy::exchange(
        config,
        &Request {
            method: "GET".into(),
            path: "/carlife/api/diagnostics".into(),
            body: Vec::new(),
        },
    )?;
    if response.status != 200 {
        return Err(io::Error::other(format!("CarLife diagnostics returned HTTP {}", response.status)));
    }
    if response.body.len() > budget {
        return Err(io::Error::other("CarLife diagnostics exceeds remaining archive budget"));
    }
    let value: Value = serde_json::from_slice(&response.body).map_err(io::Error::other)?;
    if value.get("schema_version").and_then(Value::as_u64) != Some(1) || !value.get("status").is_some_and(Value::is_object) {
        return Err(io::Error::other("unsupported or invalid CarLife diagnostics schema"));
    }
    let truncated = ["log", "protocol"].into_iter().any(|name| {
        value[name]["omitted_records"]
            .as_u64()
            .is_some_and(|count| count > 0)
    });
    Ok((response.body, truncated))
}
fn app_timeline(config: &Config, budget: usize, capture_id: Option<u64>, stopped: bool) -> io::Result<(Vec<u8>, bool)> {
    let response = proxy::exchange(
        config,
        &Request {
            method: "GET".into(),
            path: "/carlife/api/timeline".into(),
            body: Vec::new(),
        },
    )?;
    if response.status != 200 || response.body.len() > budget {
        return Err(io::Error::other(format!(
            "CarLife timeline HTTP {}, {} bytes (limit {budget})",
            response.status,
            response.body.len()
        )));
    }
    let value: Value = serde_json::from_slice(&response.body).map_err(io::Error::other)?;
    if value["schema_version"] != 1 || !value["events"].is_array() {
        return Err(io::Error::other("invalid CarLife timeline schema"));
    }
    if value["capture_id"].as_u64() != capture_id || (stopped && value["stop_us"].is_null()) {
        return Err(io::Error::other("timeline does not match the requested capture or stop is pending"));
    }
    Ok((response.body, value["omitted_records"].as_u64().is_some_and(|n| n > 0)))
}
fn monotonic_ms() -> io::Result<u64> {
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000)
}
pub(crate) fn cache_business(state: &State, response: &crate::http::Response) -> io::Result<()> {
    if response.status != 200 {
        return Err(io::Error::other(format!("CarLife status returned HTTP {}", response.status)));
    }
    if response.body.len() > SOURCE_BUDGET - 1024 {
        return Err(io::Error::other("CarLife status exceeds snapshot budget"));
    }
    let mut status: Value = serde_json::from_slice(&response.body).map_err(io::Error::other)?;
    if !status.is_object() {
        return Err(io::Error::other("CarLife status must be a JSON object"));
    }
    redact_json(&mut status);
    let boot = match read_bounded(Path::new("/proc/sys/kernel/random/boot_id"), 128) {
        Ok((bytes, _)) => Some(String::from_utf8_lossy(&bytes).trim().to_string()),
        Err(error) => {
            unavailable("read boot ID for business cache", error);
            None
        }
    };
    let value = json!({"schema_version":1,"source":"system Unix API cache","boot_id":boot,"process_id":null,"updated_monotonic_ms":monotonic_ms()?,"status":status,"boot_handshake_tail":null});
    *state.business.lock().expect("business cache mutex") = (Some(value), None);
    Ok(())
}
struct Source {
    name: String,
    path: Option<PathBuf>,
}
fn sources(config: &Config) -> Vec<Source> {
    let mut sources = vec![Source {
        name: "carlife-diagnostics.json".into(),
        path: None,
    }];
    for name in ["app.log", "app.log.1", "carlife-status.json"] {
        sources.push(Source {
            name: name.into(),
            path: Some(config.runtime.join(name)),
        });
    }
    for tag in TAGS {
        for suffix in [".log", ".log.1"] {
            let name = format!("{tag}{suffix}");
            sources.push(Source {
                name: format!("system/{name}"),
                path: Some(config.runtime.join("logs").join(name)),
            });
        }
    }
    for name in ["app-last-exit.json", "app-previous-exit.json"] {
        sources.push(Source {
            name: format!("history/{name}"),
            path: Some(config.diagnostics.join(name)),
        });
    }
    sources.push(Source {
        name: "kernel.log".into(),
        path: None,
    });
    sources
}
fn source_status(state: &State) -> Vec<Value> {
    sources(&state.config).into_iter().map(|source| {
        if source.name=="carlife-diagnostics.json" {
            return json!({"name":source.name,"available":false,"deferred":true,"error":"live application context is checked only during user-requested bundle collection","truncated":false});
        }
        if source.name=="carlife-status.json" {
            return match business_snapshot(state){Ok(value)=>json!({"name":source.name,"available":true,"error":null,"truncated":false,"updated_monotonic_ms":value.get("updated_monotonic_ms")}),Err(error)=>json!({"name":source.name,"available":false,"error":optional_source_error("probe last CarLife snapshot",error),"truncated":false})};
        }
        let Some(path)=source.path else {return json!({"name":source.name,"available":false,"error":"kernel read availability is checked during log or bundle collection","truncated":false});};
        let result=OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK|libc::O_NOFOLLOW).open(&path).and_then(|file|file.metadata()).and_then(|metadata|if metadata.is_file(){Ok(metadata.len())}else{Err(io::Error::other("source is not a regular file"))});
        match result{Ok(len)=>json!({"name":source.name,"available":true,"error":null,"truncated":len>SOURCE_BUDGET as u64}),Err(error)=>json!({"name":source.name,"available":false,"error":optional_source_error(&format!("probe {}",source.name),error),"truncated":false})}
    }).collect()
}
fn load(config: &Config, source: &Source, budget: usize) -> io::Result<(Vec<u8>, bool)> {
    if source.name == "carlife-status.json" {
        let bytes = serde_json::to_vec(&snapshot(config)?).map_err(io::Error::other)?;
        if bytes.len() > budget {
            return Ok((bytes[..budget].to_vec(), true));
        }
        return Ok((bytes, false));
    }
    match &source.path {
        Some(path) => read_bounded(path, budget),
        None => helper::command(&config.dmesg, &[], config.helper_timeout, budget).map(|data| (data, false)),
    }
}
pub(crate) fn logs(config: &Config, path: &str) -> Vec<u8> {
    let selector = path.split_once("?source=").map(|(_, source)| source);
    let mut output = Vec::new();
    let mut remaining = SOURCE_BUDGET;
    for source in sources(config).into_iter().filter(|s| match selector {
        Some("app") => s.name.starts_with("app.log"),
        Some("system") => s.name.starts_with("system/"),
        Some("kernel") => s.name == "kernel.log",
        _ => s.name.starts_with("app.log") || s.name.starts_with("system/") || s.name == "kernel.log",
    }) {
        let name = &source.name;
        let bytes = if remaining == 0 {
            format!("\n== {name}: unavailable: total log budget exhausted ==\n").into_bytes()
        } else {
            match load(config, &source, remaining.min(32 * 1024)) {
                Ok((data, truncated)) => {
                    let mut safe = redact_text(&data);
                    let mut truncated = truncated;
                    if safe.len() > remaining {
                        let mut end = remaining;
                        while !safe.is_char_boundary(end) {
                            end -= 1;
                        }
                        safe.truncate(end);
                        truncated = true;
                    }
                    remaining -= safe.len();
                    format!("\n== {name}; truncated={truncated} ==\n{safe}").into_bytes()
                }
                Err(error) => format!(
                    "\n== {name}: unavailable: {} ==\n",
                    optional_source_error(&format!("read log {name}"), error)
                )
                .into_bytes(),
            }
        };
        output.extend_from_slice(&bytes);
    }
    output
}
struct DeadlineWriter<'a> {
    socket: &'a mut TcpStream,
    end: Instant,
    written: usize,
}
impl Write for DeadlineWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.written + bytes.len() > ARCHIVE_OUTPUT_BUDGET {
            return Err(io::Error::other("compressed archive exceeds 2 MiB output budget"));
        }
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "archive download exceeded 20 seconds"));
        }
        self.socket
            .set_write_timeout(Some(left.min(Duration::from_secs(2))))?;
        let n = self.socket.write(bytes)?;
        self.written += n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
fn append<W: Write>(archive: &mut tar::Builder<W>, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(0);
    header.set_cksum();
    archive.append_data(&mut header, name, bytes)
}
pub(crate) fn send_bundle(socket: &mut TcpStream, state: &State) -> io::Result<()> {
    let _guard = state.archive.lock().expect("single archive worker");
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/gzip\r\nContent-Disposition: attachment; filename=lynxair-diagnostics.tar.gz\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n")?;
    let writer = DeadlineWriter {
        socket,
        end: Instant::now() + Duration::from_secs(20),
        written: 0,
    };
    write_archive(writer, state)?;
    socket.flush()?;
    socket.shutdown(Shutdown::Write)
}
fn write_archive(writer: impl Write, state: &State) -> io::Result<()> {
    let (session_bytes, capture_id, stopped) = {
        let mut session = state.session.lock().expect("session mutex");
        expire(&mut session);
        (
            serde_json::to_vec(&json!({"session":session_json(&session),"capture_id":session.capture_id,"events":session.events}))
                .map_err(io::Error::other)?,
            session.capture_id,
            !session.active,
        )
    };
    let gzip = GzEncoder::new(writer, Compression::fast());
    let mut archive = tar::Builder::new(gzip);
    let mut inventory = Vec::new();
    let mut remaining = BUNDLE_INPUT_BUDGET;
    let mut safe_remaining = BUNDLE_INPUT_BUDGET;
    // Only a user-requested bundle reads the live RAM context. Keep it first so
    // older rotated logs cannot consume its share of the aggregate input budget.
    let mut pending = std::collections::VecDeque::from(sources(&state.config));
    while let Some(source) = pending.pop_front() {
        if remaining == 0 {
            inventory.push(
                json!({"name":source.name,"available":false,"error":"total archive input budget exhausted","truncated":true,"bytes":0}),
            );
            continue;
        }
        let loaded = if source.name == "carlife-diagnostics.json" {
            let budget = remaining.min(SOURCE_BUDGET);
            app_diagnostics(&state.config, budget).and_then(|snapshot| {
                // Stop may still be pending on the lease worker. Refresh before exporting raw logs.
                if stopped
                    && capture_id.is_some()
                    && serde_json::from_slice::<Value>(&snapshot.0).map_err(io::Error::other)?["status"]["debug_mode"] == true
                {
                    let (enabled, response) = apply_app_debug(state);
                    if response?.status != 200 || enabled {
                        return Err(io::Error::other("diagnostic capture changed during export"));
                    }
                    return app_diagnostics(&state.config, budget);
                }
                Ok(snapshot)
            })
        } else if source.name == "carlife-timeline.json" {
            app_timeline(&state.config, remaining.min(SOURCE_BUDGET), capture_id, stopped)
        } else if source.name == "carlife-status.json" {
            business_snapshot(state)
                .and_then(|value| serde_json::to_vec(&value).map_err(io::Error::other))
                .and_then(|bytes| {
                    if bytes.len() <= remaining.min(SOURCE_BUDGET) {
                        Ok((bytes, false))
                    } else {
                        Err(io::Error::other("snapshot exceeds remaining archive budget"))
                    }
                })
        } else {
            load(&state.config, &source, remaining.min(SOURCE_BUDGET))
        };
        match loaded {
            Ok((bytes, truncated)) => {
                remaining = remaining.saturating_sub(bytes.len());
                let safe = if source.name.ends_with(".json") {
                    match serde_json::from_slice::<Value>(&bytes) {
                        Ok(mut value) => {
                            if source.name == "carlife-diagnostics.json" {
                                if capture_id.is_some() && value["timeline_available"] == true {
                                    pending.push_front(Source {
                                        name: "carlife-timeline.json".into(),
                                        path: None,
                                    });
                                }
                                // Control frames are already bounded by the app's protocol ring.
                                redact_json(&mut value["status"]);
                                if let Some(Value::String(text)) = value.pointer_mut("/log/text") {
                                    *text = filter_lines(text, true);
                                }
                            } else {
                                redact_json(&mut value);
                            }
                            serde_json::to_vec(&value).map_err(io::Error::other)?
                        }
                        Err(error) => {
                            let error = unavailable(&format!("parse diagnostic JSON {}", source.name), error);
                            inventory.push(json!({"name":source.name,"available":false,"error":error,"truncated":truncated,"bytes":0}));
                            continue;
                        }
                    }
                } else {
                    redact_text(&bytes).into_bytes()
                };
                if safe.len() > SOURCE_BUDGET || safe.len() > safe_remaining {
                    inventory.push(json!({"name":source.name,"available":false,"error":"redacted output exceeds archive source or total budget","truncated":true,"bytes":0}));
                    continue;
                }
                safe_remaining -= safe.len();
                append(&mut archive, &source.name, &safe)?;
                inventory.push(json!({"name":source.name,"available":true,"error":null,"truncated":truncated,"bytes":safe.len()}));
            }
            Err(error) => {
                let truncated = error.to_string().contains("budget");
                let error = optional_source_error(&format!("collect {}", source.name), error);
                inventory.push(json!({"name":source.name,"available":false,"error":error,"truncated":truncated,"bytes":0}));
            }
        }
    }
    append(&mut archive, "session.json", &session_bytes)?;
    let manifest = json!({"schema_version":1,"created_ms":now_ms(),"input_budget_bytes":BUNDLE_INPUT_BUDGET,"source_budget_bytes":SOURCE_BUDGET,"input_bytes":BUNDLE_INPUT_BUDGET-remaining,"output_budget_bytes":ARCHIVE_OUTPUT_BUDGET,"redaction":"CarLife control packets and OpenLife logs are unredacted. System credentials and pairing files are excluded.","sources":inventory});
    append(
        &mut archive,
        "manifest.json",
        &serde_json::to_vec(&manifest).map_err(io::Error::other)?,
    )?;
    archive.into_inner()?.finish()?.flush()
}

// Serialize every mode mutation, including the retained app API, and read the
// desired mode only after acquiring ownership. An older request cannot re-enable
// logging after a newer stop has been applied.
pub(crate) fn apply_app_debug(state: &State) -> (bool, io::Result<crate::http::Response>) {
    let _update = state.debug_update.lock().expect("debug update mutex");
    apply_app_debug_owned(state)
}
fn apply_app_debug_owned(state: &State) -> (bool, io::Result<crate::http::Response>) {
    let (desired, capture_id) = {
        let mut session = state.session.lock().expect("session mutex");
        expire(&mut session);
        (session.active && session.detailed, session.capture_id)
    };
    let request = Request {
        method: "POST".into(),
        path: "/carlife/api/status".into(),
        body: serde_json::to_vec(&json!({"debug_mode":desired,"capture_id":capture_id})).expect("debug mode JSON"),
    };
    let result = proxy::exchange(&state.config, &request);
    let mut session = state.session.lock().expect("session mutex");
    match &result {
        Ok(response) if response.status == 200 => {
            session.app_available = Some(true);
            session.last_error = None;
        }
        Ok(response) => {
            session.app_available = Some(true);
            session.last_error = Some(unavailable(
                "apply diagnostic mode",
                format!("app returned HTTP {}", response.status),
            ));
        }
        Err(error) => {
            session.app_available = Some(false);
            session.last_error = Some(unavailable("apply diagnostic mode", error));
        }
    }
    (desired, result)
}

fn finish_lease(state: &State) -> bool {
    // Wait for in-flight legacy writers, then apply the final mode and remove
    // the lease without allowing another writer to slip between those steps.
    let _update = state.debug_update.lock().expect("debug update mutex");
    let (desired, _) = apply_app_debug_owned(state);
    if desired {
        return false;
    }
    let mut lease = state.lease.lock().expect("lease mutex");
    let session = state.session.lock().expect("session mutex");
    if session.active && session.detailed {
        return false;
    }
    lease.take();
    true
}

fn start_lease(state: Weak<State>, rx: Receiver<()>) -> io::Result<()> {
    thread::Builder::new()
        .name("diagnostic-lease".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            loop {
                let Some(state) = state.upgrade() else {
                    break;
                };
                let desired = {
                    let mut session = state.session.lock().expect("session mutex");
                    expire(&mut session);
                    session.active && session.detailed
                };
                if !desired {
                    if finish_lease(&state) {
                        break;
                    }
                    continue;
                }
                // Every wake is an explicit update or lease expiry. Reapply the
                // latest mode instead of caching it across independent legacy writes.
                let (actual, _) = apply_app_debug(&state);
                let (desired, deadline) = {
                    let mut session = state.session.lock().expect("session mutex");
                    expire(&mut session);
                    (session.active && session.detailed, session.deadline)
                };
                if actual != desired || !desired {
                    continue;
                }
                let wait = deadline
                    .expect("active detailed lease has deadline")
                    .saturating_duration_since(Instant::now());
                drop(state);
                match rx.recv_timeout(wait) {
                    Ok(()) | Err(RecvTimeoutError::Timeout) => (),
                    Err(error @ RecvTimeoutError::Disconnected) => {
                        unavailable("diagnostic lease owner dropped", error);
                        break;
                    }
                }
            }
        })?;
    Ok(())
}
#[cfg(test)]
#[path = "../tests/unit/diagnostics.rs"]
mod tests;
