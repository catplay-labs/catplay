use crate::Config;
#[cfg(not(target_os = "linux"))]
use crate::helper;
use crate::http::{Request, Response};
use std::{
    io::{self, Read, Write},
    mem,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    time::{Duration, Instant},
};
const LIMIT: usize = 512 * 1024;

pub(crate) fn allowed(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        (
            "GET",
            "/carlife/api/status" | "/carlife/api/diagnostics" | "/carlife/api/config" | "/carlife/api/diag/record_ch5.wav"
        ) | (
            "POST",
            "/carlife/api/status"
                | "/carlife/api/config"
                | "/carlife/api/diag/ch4_ch5_duplex"
                | "/carlife/api/diag/test_hud"
                | "/carlife/api/diag/recover_main_audio"
                | "/carlife/api/diag/borrow_main_audio"
                | "/carlife/api/diag/hu-sample.json"
        )
    )
}
fn ready(stream: &UnixStream, event: i16, end: Instant) -> io::Result<()> {
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "CarLife proxy deadline exceeded"));
        }
        let mut fd = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: event,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1).min(i32::MAX as u128) as i32) };
        if result > 0 {
            return Ok(());
        }
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}
fn connect(config: &Config, end: Instant) -> io::Result<UnixStream> {
    let bytes = config.app_socket.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { mem::zeroed() };
    if bytes.len() >= address.sun_path.len() {
        return Err(io::Error::other("CarLife socket path too long"));
    }
    address.sun_family = libc::AF_UNIX as _;
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as _;
    }
    #[cfg(not(target_os = "linux"))]
    let exec = helper::EXEC_LOCK.lock().expect("exec descriptor mutex");
    #[cfg(target_os = "linux")]
    let flags = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::SOCK_STREAM;
    let fd = unsafe { libc::socket(libc::AF_UNIX, flags, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    #[cfg(not(target_os = "linux"))]
    {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        helper::nonblocking(fd)?;
        drop(exec);
    }
    if unsafe { libc::connect(fd, (&address as *const libc::sockaddr_un).cast(), mem::size_of_val(&address) as _) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) && error.kind() != io::ErrorKind::WouldBlock {
            return Err(error);
        }
        ready(&stream, libc::POLLOUT, end)?;
        if let Some(error) = stream.take_error()? {
            return Err(error);
        }
    }
    Ok(stream)
}
pub(crate) fn exchange(config: &Config, request: &Request) -> io::Result<Response> {
    let limit = if matches!(request.path.as_str(), "/carlife/api/diagnostics" | "/carlife/api/timeline") {
        crate::diagnostics::SOURCE_BUDGET
    } else {
        LIMIT
    };
    let timeout = if request.path.starts_with("/carlife/api/diag/") {
        Duration::from_secs(15)
    } else {
        config.proxy_timeout
    };
    let end = Instant::now() + timeout;
    let mut socket = connect(config, end)?;
    let mut wire=format!("{} {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nX-P2L-Control: 1\r\nContent-Length: {}\r\n\r\n",request.method,request.path,request.body.len()).into_bytes();
    wire.extend_from_slice(&request.body);
    let mut pending = wire.as_slice();
    while !pending.is_empty() {
        ready(&socket, libc::POLLOUT, end)?;
        match socket.write(pending) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "CarLife request write returned zero")),
            Ok(n) => pending = &pending[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let mut data = Vec::new();
    let mut buffer = [0; 8192];
    let mut parsed = None;
    loop {
        if let Some((offset, length, _, _)) = parsed {
            if data.len() >= offset + length {
                break;
            }
        }
        ready(&socket, libc::POLLIN, end)?;
        let n = match socket.read(&mut buffer) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "CarLife response ended before its bounded Content-Length",
                ));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if data.len() + n > limit + 8192 {
            return Err(io::Error::other(format!("CarLife response exceeds {limit} bytes")));
        }
        data.extend_from_slice(&buffer[..n]);
        if parsed.is_none() {
            if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                if pos > 8192 {
                    return Err(io::Error::other("CarLife headers exceed 8 KiB"));
                }
                let header = std::str::from_utf8(&data[..pos]).map_err(io::Error::other)?;
                let mut lines = header.split("\r\n");
                let status = lines
                    .next()
                    .and_then(|s| s.split_whitespace().nth(1))
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|s| (100..600).contains(s))
                    .ok_or_else(|| io::Error::other("invalid CarLife HTTP status"))?;
                let mut length = None;
                let mut kind = None;
                for line in lines {
                    let (key, value) = line
                        .split_once(':')
                        .ok_or_else(|| io::Error::other("invalid CarLife header"))?;
                    if key.eq_ignore_ascii_case("content-length") {
                        if length.is_some() {
                            return Err(io::Error::other("duplicate upstream Content-Length"));
                        }
                        length = Some(value.trim().parse::<usize>().map_err(io::Error::other)?);
                    }
                    if key.eq_ignore_ascii_case("transfer-encoding") {
                        return Err(io::Error::other("upstream Transfer-Encoding is unsupported"));
                    }
                    if key.eq_ignore_ascii_case("content-type") {
                        kind = Some(value.trim());
                    }
                }
                let kind = match kind {
                    Some(s) if s.starts_with("application/json") => "application/json; charset=utf-8",
                    Some("audio/wav") if request.path.ends_with("record_ch5.wav") => "audio/wav",
                    _ => {
                        return Err(io::Error::other(
                            "CarLife returned an unsupported content type; HTML is never proxied",
                        ));
                    }
                };
                let length = length
                    .filter(|n| *n <= limit)
                    .ok_or_else(|| io::Error::other("missing or excessive CarLife Content-Length"))?;
                parsed = Some((pos + 4, length, status, kind));
            } else if data.len() > 8192 {
                return Err(io::Error::other("CarLife headers exceed 8 KiB"));
            }
        }
    }
    let (offset, length, status, kind) = parsed.expect("complete response parsed");
    if kind.starts_with("application/json") {
        let _: serde_json::Value = serde_json::from_slice(&data[offset..offset + length])
            .map_err(|e| io::Error::other(format!("invalid app JSON response: {e:?}")))?;
    }
    Ok(Response {
        status,
        kind,
        body: data[offset..offset + length].to_vec(),
        reboot: false,
    })
}
