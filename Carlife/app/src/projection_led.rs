//! Optional board indicator. One open file tracks the ready car across projection changes.
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

pub(crate) struct LedState {
    pub(crate) car_ready: bool,
    pub(crate) projecting: bool,
}

pub(crate) struct ProjectionLed {
    // Dropping the sender wakes the worker and releases its device fd.
    _stop: Sender<()>,
}

impl ProjectionLed {
    pub(crate) fn start(state: impl Fn() -> Option<LedState> + Send + 'static) -> Option<Self> {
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
                    let Some(current) = state() else { return };
                    if let Err(error) = update_lease(&mut lease, current, || OpenOptions::new().write(true).open(path)) {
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

fn update_lease<T: Write>(lease: &mut Option<(T, bool)>, state: LedState, open: impl FnOnce() -> io::Result<T>) -> io::Result<()> {
    if !state.car_ready {
        *lease = None;
        return Ok(());
    }
    if lease
        .as_ref()
        .is_some_and(|(_, projecting)| *projecting == state.projecting)
    {
        return Ok(());
    }
    let mut file = match lease.take() {
        Some((file, _)) => file,
        None => open()?,
    };
    file.write_all(if state.projecting { b"1\n" } else { b"car\n" })?;
    *lease = Some((file, state.projecting));
    Ok(())
}

#[cfg(test)]
#[path = "../tests/projection_led.rs"]
mod tests;
