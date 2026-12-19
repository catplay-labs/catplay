use crate::{Config, unavailable};
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(not(target_os = "linux"))]
pub(crate) static EXEC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
const OUTPUT_LIMIT: usize = 16 * 1024;

pub(crate) fn nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn drain(reader: &mut impl Read, output: &mut Vec<u8>, limit: usize) -> io::Result<()> {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                if count > limit.saturating_sub(output.len()) {
                    return Err(io::Error::other("command output exceeds budget"));
                }
                output.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}
/// Pipe reads and process lifetime are bounded together; no per-request background readers.
pub(crate) fn command(path: &Path, args: &[&str], timeout: Duration, limit: usize) -> io::Result<Vec<u8>> {
    run(path, args, timeout, limit, None)
}
fn run(path: &Path, args: &[&str], timeout: Duration, limit: usize, input: Option<&[u8]>) -> io::Result<Vec<u8>> {
    let mut child = {
        #[cfg(not(target_os = "linux"))]
        let _exec = EXEC_LOCK.lock().expect("exec descriptor mutex");
        Command::new(path)
            .args(args)
            .process_group(0)
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| io::Error::other(format!("spawn {}: {e:?}", path.display())))?
    };
    let mut out = child.stdout.take().expect("piped stdout");
    let mut err = child.stderr.take().expect("piped stderr");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let result = (|| {
        // The validated passphrase fits in one pipe write. Close stdin to signal EOF.
        if let Some(bytes) = input {
            child
                .stdin
                .take()
                .expect("piped stdin")
                .write_all(bytes)
                .map_err(|e| io::Error::other(format!("write {} stdin: {e:?}", path.display())))?;
        }
        nonblocking(out.as_raw_fd())?;
        nonblocking(err.as_raw_fd())?;
        let end = Instant::now() + timeout;
        loop {
            drain(&mut out, &mut stdout, limit)?;
            drain(&mut err, &mut stderr, OUTPUT_LIMIT)?;
            if let Some(status) = child.try_wait()? {
                drain(&mut out, &mut stdout, limit)?;
                drain(&mut err, &mut stderr, OUTPUT_LIMIT)?;
                if !stderr.is_empty() {
                    unavailable(&format!("{} stderr", path.display()), String::from_utf8_lossy(&stderr));
                }
                if !status.success() {
                    return Err(io::Error::other(format!("{} exited {status}", path.display())));
                }
                return Ok(stdout);
            }
            if Instant::now() >= end {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{} exceeded {timeout:?}", path.display()),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    if result.is_err() {
        if unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } < 0 {
            unavailable(
                &format!("kill helper process group {} after failure", path.display()),
                io::Error::last_os_error(),
            );
        }
        if let Err(error) = child.wait() {
            unavailable(&format!("reap helper {} after failure", path.display()), error);
        }
    }
    result
}
pub(crate) fn json(path: &Path, args: &[&str], config: &Config) -> io::Result<Value> {
    json_timeout(path, args, config.helper_timeout, None)
}
pub(crate) fn json_timeout(path: &Path, args: &[&str], timeout: Duration, input: Option<&[u8]>) -> io::Result<Value> {
    let bytes = run(path, args, timeout, OUTPUT_LIMIT, input)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|e| io::Error::other(format!("parse {} JSON: {e:?}", path.display())))?;
    if !value.is_object() {
        return Err(io::Error::other("helper response must be a JSON object"));
    }
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(io::Error::other(format!("{} rejected operation: {value}", path.display())));
    }
    Ok(value)
}
