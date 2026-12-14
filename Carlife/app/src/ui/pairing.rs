//! P2L accepts the box's numeric comparison; the phone still confirms pairing.
mod events;
use catplay_bt::PairingRequest;
use events::Events;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(30);
#[derive(Clone, PartialEq, Eq)]
pub struct PairingPrompt {
    pub id: u64,
    pub device: String,
    pub pin: String,
}
struct Pending {
    id: u64,
    request: PairingRequest,
    deadline: Instant,
    events: Option<Events>,
}

impl Pending {
    fn completed(&self) -> bool {
        if Instant::now() >= self.deadline {
            log::warn!("Bluetooth confirmation prompt timed out");
            return true;
        }
        match self.events.as_ref().map(Events::completed) {
            Some(Ok(done)) => done,
            Some(Err(error)) => {
                log::warn!("Read Bluetooth pairing outcome, closing prompt: {error}");
                true
            }
            None => false,
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.request.dismiss_prompt();
    }
}
#[derive(Default)]
struct Inner {
    pending: Mutex<Option<Pending>>,
    sequence: AtomicU64,
}
#[derive(Clone, Default)]
pub struct Pairing(Arc<Inner>);
impl Pairing {
    pub fn sync(&self, request: Option<PairingRequest>) {
        self.sync_with(request, Events::open);
    }

    fn sync_with(&self, request: Option<PairingRequest>, observe: impl FnOnce(&PairingRequest) -> std::io::Result<Events>) {
        let mut pending = self.0.pending.lock().expect("pairing mutex poisoned");
        // BlueZ owns cancellation and trust. The UI only owns the prompt.
        let Some(request) = request.filter(|r| !r.is_finished()) else {
            *pending = None;
            return;
        };
        if let Some(previous) = pending.as_ref()
            && previous.request.same_request(&request)
        {
            if previous.completed() {
                *pending = None;
            }
            return;
        }
        if request.is_resolved() {
            // A dismissed confirmation must not reappear on the next UI tick.
            return;
        }
        let events = match observe(&request) {
            Ok(events) => {
                request.clone().accept_with_prompt();
                Some(events)
            }
            Err(error) => {
                log::warn!(
                    "Observe Bluetooth confirmation on {}, using BlueZ trust completion: {error}",
                    request.hci
                );
                request.clone().accept();
                None
            }
        };
        *pending = Some(Pending {
            id: self.0.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            request,
            events,
            deadline: Instant::now() + CONFIRMATION_TIMEOUT,
        });
    }
    pub fn prompt(&self) -> Option<PairingPrompt> {
        self.0
            .pending
            .lock()
            .expect("pairing mutex poisoned")
            .as_ref()
            .filter(|p| !p.request.is_finished() && Instant::now() < p.deadline)
            .map(|p| PairingPrompt {
                id: p.id,
                device: p.request.remote_mac.clone(),
                pin: format!("{:06}", p.request.passkey),
            })
    }
}
#[cfg(test)]
#[path = "../../tests/pairing_confirmation.rs"]
mod tests;
