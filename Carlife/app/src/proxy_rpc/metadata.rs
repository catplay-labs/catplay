//! Keep source replacement and submission under the same lock. A retired iAP2
//! callback cannot publish after its replacement clears the previous phone.
use crate::proxy_rpc::car_manager::CarManager;
use crate::{AppResult, proxy_rpc::metadata_mapping::MetadataAdapter};
use openlife_md::{HostCommand, HostNavigation, NowPlaying, SessionHandle};
use std::{sync::MutexGuard, time::Instant};
use tokio::sync::mpsc::error::TrySendError;

// Only the current route and its latest card can follow a withdrawal.
// Bind retries to the original FIFO even if a new HU becomes ready before restore.
struct Navigation {
    session: SessionHandle,
    pending: [Option<HostCommand>; 3],
}

pub(crate) struct Metadata {
    phone: Option<u64>,
    epoch: u64,
    active: bool,
    navigation: Option<Navigation>,
    pub(crate) adapter: MetadataAdapter,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            phone: None,
            epoch: 0,
            active: false,
            navigation: None,
            adapter: MetadataAdapter::new(crate::proxy_rpc::nav::DISPLAY_ID),
        }
    }
}

impl Metadata {
    pub(crate) fn route_active(&self) -> bool {
        self.adapter.navigation_active(Instant::now())
    }

    pub(crate) fn navigation(&mut self, link: &CarManager, event: HostNavigation) {
        use HostNavigation::*;
        // Before handshake the adapter snapshot is the only source for restore.
        let Some(nav) = &mut self.navigation else {
            return;
        };
        let [withdraw, start, turn] = &mut nav.pending;
        match event {
            SourceChanged | RouteEnded(_) => {
                // Ending a route that never entered the FIFO must not replace
                // the withdrawal of the preceding route or phone.
                if event == SourceChanged || start.is_none() {
                    *withdraw = Some(HostCommand::Navigation(event));
                }
                *start = None;
                *turn = None;
            }
            RouteStarted(_) => {
                *start = Some(HostCommand::Navigation(event));
                *turn = None;
            }
            TurnChanged(..) | TurnPending(_) | TurnHidden(_) => *turn = Some(HostCommand::Navigation(event)),
        }
        self.flush_navigation(link);
    }

    fn flush_navigation(&mut self, link: &CarManager) {
        if !link.ready() {
            self.navigation = None;
            return;
        }
        let Some(nav) = &mut self.navigation else {
            return;
        };
        for slot in &mut nav.pending {
            let Some(command) = slot.take() else { continue };
            if let Err(error) = nav.session.try_send(command) {
                log::warn!(
                    "submit iAP2 navigation for phone {:?} epoch {} to OpenLife: {error:#?}",
                    self.phone,
                    self.epoch
                );
                match error {
                    TrySendError::Full(command) => *slot = Some(command),
                    TrySendError::Closed(_) => self.navigation = None,
                }
                return;
            }
        }
    }

    pub(crate) fn playing(&self, link: &CarManager, item: NowPlaying) {
        link.0.sink.playing(item);
    }

    fn clear(&mut self, link: &CarManager) {
        // RECORD alone has no iAP2 source to withdraw.
        if !self.active {
            return;
        }
        self.navigation(link, HostNavigation::SourceChanged);
        for item in self.adapter.reset() {
            self.playing(link, item);
        }
        self.active = false;
        self.epoch += 1;
    }
}

impl CarManager {
    pub(crate) fn metadata_state(&self) -> MutexGuard<'_, Metadata> {
        self.0
            .metadata
            .lock()
            .expect("CarLife metadata mutex poisoned")
    }

    // Wireless SETUP opens iAP2 before RECORD. Reopening iAP2 on the same
    // receiver also starts a fresh source with no inherited CSM deltas.
    pub(crate) fn open_metadata(&self, phone: u64) -> u64 {
        let mut state = self.metadata_state();
        state.clear(self);
        state.phone = Some(phone);
        state.active = true;
        state.epoch
    }

    pub(crate) fn metadata_for(&self, epoch: u64) -> Option<MutexGuard<'_, Metadata>> {
        let state = self.metadata_state();
        (state.epoch == epoch).then_some(state)
    }

    pub(crate) fn close_metadata(&self, epoch: u64) {
        if let Some(mut state) = self.metadata_for(epoch) {
            state.clear(self);
        }
    }

    pub(crate) fn record_metadata(&self, phone: u64) {
        let mut state = self.metadata_state();
        if state.phone.is_some_and(|old| old != phone) {
            state.clear(self);
        }
        state.phone = Some(phone);
    }

    pub(crate) fn release_metadata(&self, phone: u64) {
        let mut state = self.metadata_state();
        if state.phone == Some(phone) {
            state.clear(self);
            state.phone = None;
        }
    }

    pub(crate) fn restore_metadata(&self) {
        let mut state = self.metadata_state();
        state.navigation = self.session().map(|session| Navigation {
            session,
            pending: Default::default(),
        });
        for event in state
            .adapter
            .navigation_snapshot(Instant::now())
            .into_iter()
            .flatten()
        {
            state.navigation(self, event);
        }
        for item in state.adapter.playing_snapshot().into_iter().flatten() {
            state.playing(self, item);
        }
    }

    pub(crate) fn drive_metadata(&self) -> AppResult<()> {
        let mut state = self.metadata_state();
        if let Some(event) = state.adapter.expire(Instant::now()) {
            state.navigation(self, event);
        } else {
            state.flush_navigation(self);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/phone_metadata.rs"]
mod tests;
