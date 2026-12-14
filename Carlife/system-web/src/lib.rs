//! Independent system console. All runtime paths and commands are fixed at startup.
mod diagnostics;
mod helper;
mod http;
mod proxy;

pub use diagnostics::{BUNDLE_INPUT_BUDGET, SOURCE_BUDGET};
use serde_json::{Value, json};
use std::{
    io,
    net::TcpListener,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Duration,
};

#[derive(Clone)]
pub struct Config {
    pub assets: PathBuf,
    pub runtime: PathBuf,
    pub diagnostics: PathBuf,
    pub device_helper: PathBuf,
    pub app_helper: PathBuf,
    pub reboot: PathBuf,
    pub dmesg: PathBuf,
    pub app_socket: PathBuf,
    pub helper_timeout: Duration,
    pub proxy_timeout: Duration,
    pub detailed_timeout: Duration,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            assets: "/usr/share/p2l/web".into(),
            runtime: "/run/p2l".into(),
            diagnostics: "/persist/diagnostics".into(),
            device_helper: "/usr/sbin/p2l-device".into(),
            app_helper: "/usr/sbin/p2l-app".into(),
            reboot: "/sbin/reboot".into(),
            dmesg: "/bin/dmesg".into(),
            app_socket: "/run/p2l/carlife-web.sock".into(),
            helper_timeout: Duration::from_secs(2),
            proxy_timeout: Duration::from_secs(2),
            detailed_timeout: Duration::from_secs(300),
        }
    }
}
pub struct Server {
    state: Arc<State>,
}
struct State {
    config: Config,
    session: Mutex<diagnostics::Session>,
    debug_update: Mutex<()>,
    action: Mutex<()>,
    archive: Mutex<()>,
    business: Mutex<(Option<Value>, Option<String>)>,
    lease: Mutex<Option<std::sync::mpsc::SyncSender<()>>>,
}
impl Server {
    pub fn new(config: Config) -> io::Result<Self> {
        let state = Arc::new(State {
            config,
            session: Mutex::new(diagnostics::Session::default()),
            debug_update: Mutex::new(()),
            action: Mutex::new(()),
            archive: Mutex::new(()),
            business: Mutex::new((None, None)),
            lease: Mutex::new(None),
        });
        Ok(Self { state })
    }
    /// Nonblocking accept permits deterministic local-test shutdown. Existing requests finish.
    pub fn serve(self, listener: TcpListener, shutdown: Arc<AtomicBool>) -> io::Result<()> {
        http::serve(listener, self.state, shutdown)
    }
}
fn unavailable(operation: &str, error: impl std::fmt::Debug) -> String {
    let message = format!("{operation}: {error:?}");
    eprintln!("p2l-system-web: {message}");
    message
}
fn system_status() -> Value {
    let mut errors = serde_json::Map::new();
    let mut text = |field: &str, path: &str| -> Value {
        match diagnostics::read_bounded(std::path::Path::new(path), 4096) {
            Ok((bytes, false)) => Value::String(String::from_utf8_lossy(&bytes).trim().to_string()),
            Ok((_, true)) => {
                errors.insert(
                    field.into(),
                    json!(unavailable(&format!("read system status {path}"), "field exceeds 4 KiB")),
                );
                Value::Null
            }
            Err(error) => {
                errors.insert(field.into(), json!(unavailable(&format!("read system status {path}"), error)));
                Value::Null
            }
        }
    };
    let uptime = text("uptime_seconds", "/proc/uptime");
    let boot = text("boot_id", "/proc/sys/kernel/random/boot_id");
    let kernel = text("kernel", "/proc/version");
    let firmware = text("firmware", "/etc/os-release");
    let memory = text("memory", "/proc/meminfo");
    let uptime = match uptime.as_str() {
        Some(value) => match value
            .split_whitespace()
            .next()
            .ok_or_else(|| io::Error::other("empty /proc/uptime"))
            .and_then(|s| s.parse::<f64>().map_err(io::Error::other))
        {
            Ok(value) => json!(value),
            Err(error) => {
                errors.insert("uptime_seconds".into(), json!(unavailable("parse /proc/uptime", error)));
                Value::Null
            }
        },
        None => Value::Null,
    };
    fn storage(path: &std::ffi::CStr) -> io::Result<Value> {
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(json!({"total_bytes":stat.f_blocks as u64*stat.f_frsize as u64,"available_bytes":stat.f_bavail as u64*stat.f_frsize as u64}))
    }
    let mut volumes = serde_json::Map::new();
    for (name, path) in [("root", c"/"), ("persist", c"/persist")] {
        match storage(path) {
            Ok(value) => {
                volumes.insert(name.into(), value);
            }
            Err(error) => {
                volumes.insert(name.into(), Value::Null);
                errors.insert(format!("storage.{name}"), json!(unavailable("read filesystem accounting", error)));
            }
        }
    }
    json!({"uptime_seconds":uptime,"boot_id":boot,"kernel":kernel,"firmware":firmware,"memory":memory,"storage":volumes,"errors":errors})
}
