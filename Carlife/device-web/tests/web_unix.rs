use super::*;
use crate::diagnostics::Diagnostics;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{RwLock, atomic::Ordering},
};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir()
            .join(format!("carlife-unix-{}", std::process::id()))
            .join(format!("{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn socket(&self) -> PathBuf {
        self.0.join("web.sock")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn state(directory: &Directory) -> Arc<WebState> {
    let (actions, _) = mpsc::channel(1);
    Arc::new(WebState {
        next_call: watch::Sender::new(TelephonyMode::default()),
        next_hangup_recovery: watch::Sender::new(HangupRecoveryConfig::default()),
        applied_config: Config::default(),
        config: Arc::new(RwLock::new(Config::default())),
        config_path: directory.0.join("config.toml"),
        ram_only: false,
        diagnostics: Diagnostics::new(),
        hu_sample: Arc::new(|| None),
        erase_pairings: Arc::new(|| Box::pin(async { Ok(0) })),
        actions,
    })
}
async fn wait_socket(path: &Path) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !path.try_exists().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn request(path: &Path, url: &str) -> Vec<u8> {
    let mut stream = UnixStream::connect(path).await.unwrap();
    stream
        .write_all(format!("GET {url} HTTP/1.1\r\nHost: box\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    response
}
#[tokio::test]
async fn unix_backend_serves_only_the_carlife_namespace_and_cleans_its_socket() {
    let directory = Directory::new();
    let path = directory.socket();
    let state = state(&directory);
    let (stop, rx) = watch::channel(false);
    let served_path = path.clone();
    let worker = tokio::spawn(async move { serve_unix(&served_path, state, rx).await });
    wait_socket(&path).await;
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    for url in ["/carlife/api/status", "/carlife/api/config"] {
        assert!(request(&path, url).await.starts_with(b"HTTP/1.1 200"));
    }
    for url in ["/", "/props", "/api/status", "/carlife/", "/carlife/api/diag/bundle.tar.gz"] {
        assert!(request(&path, url).await.starts_with(b"HTTP/1.1 404"));
    }
    stop.send_replace(true);
    worker.await.unwrap().unwrap();
    assert!(!path.exists());
}
#[tokio::test]
async fn stale_socket_is_replaced_but_active_socket_is_preserved() {
    let directory = Directory::new();
    let path = directory.socket();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    let state = state(&directory);
    let (stop, rx) = watch::channel(false);
    let served_path = path.clone();
    let state2 = state.clone();
    let worker = tokio::spawn(async move { serve_unix(&served_path, state, rx).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if UnixStream::connect(&path).await.is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let error = serve_unix(&path, state2, stop.subscribe())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("already served"));
    assert!(
        request(&path, "/carlife/api/status")
            .await
            .starts_with(b"HTTP/1.1 200")
    );
    stop.send_replace(true);
    worker.await.unwrap().unwrap();
}
#[tokio::test]
async fn a_non_socket_path_is_reported_without_overwriting_it() {
    let directory = Directory::new();
    let path = directory.socket();
    fs::write(&path, b"keep").unwrap();
    let (_stop, rx) = watch::channel(false);
    let error = serve_unix(&path, state(&directory), rx)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not a socket"));
    assert_eq!(fs::read(&path).unwrap(), b"keep");
}
