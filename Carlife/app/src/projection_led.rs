//! Optional board indicator. File ownership is the kernel's projection lease.
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

pub(crate) struct ProjectionLed {
    // Dropping the sender wakes the worker and releases its device fd.
    _stop: Sender<()>,
}

impl ProjectionLed {
    pub(crate) fn start(active: impl Fn() -> Option<bool> + Send + 'static) -> Option<Self> {
        let path = Path::new("/dev/p2l-led");
        match path.try_exists() {
            Ok(false) => return None, // This board does not provide an indicator.
            Ok(true) => {}
            Err(error) => {
                log::warn!("inspect board projection LED {}: {error:?}", path.display());
                return None;
            }
        }
        let (stop, receiver) = mpsc::channel();
        match thread::Builder::new()
            .name("projection-led".into())
            .spawn(move || {
                let mut lease = None;
                loop {
                    let Some(projecting) = active() else { return };
                    if let Err(error) = update_lease(&mut lease, projecting, || {
                        let mut file = OpenOptions::new().write(true).open(path)?;
                        file.write_all(b"1\n")?;
                        Ok(file)
                    }) {
                        log::warn!("update board projection LED {}: {error:?}", path.display());
                        return;
                    }
                    match receiver.recv_timeout(Duration::from_millis(50)) {
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) | Ok(()) => return,
                    }
                }
            }) {
            Ok(_) => Some(Self { _stop: stop }),
            Err(error) => {
                log::warn!("start board projection LED worker: {error:?}");
                None
            }
        }
    }
}

fn update_lease<T>(lease: &mut Option<T>, projecting: bool, open: impl FnOnce() -> io::Result<T>) -> io::Result<()> {
    if projecting && lease.is_none() {
        *lease = Some(open()?);
    } else if !projecting {
        *lease = None;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/projection_led.rs"]
mod tests;
