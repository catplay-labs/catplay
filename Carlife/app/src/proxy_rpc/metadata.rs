//! Keep source replacement and submission under the same lock. A retired iAP2
//! callback cannot publish after its replacement clears the previous phone.
use crate::proxy_rpc::car_manager::CarManager;
use crate::{AppResult, proxy_rpc::metadata_mapping::MetadataAdapter};
use openlife_md::{HostCommand, HostNavigation, NowPlaying, SessionHandle};
use serde_json::json;
use std::{sync::MutexGuard, time::Instant};
use tokio::sync::mpsc::error::TrySendError;

// Only the current route and its latest card can follow a withdrawal.
// Bind retries to the original FIFO even if a new HU becomes ready before restore.
struct Navigation {
    session: SessionHandle,
    pending: [Option<Pending>; 3],
}

// A withdrawal can still be waiting when a new phone opens the next epoch.
struct Pending {
    epoch: u64,
    event: HostNavigation,
    retries: u64,
}

fn identity(event: &HostNavigation) -> (&'static str, Option<u64>) {
    use HostNavigation::*;
    match event {
        SourceChanged => ("SourceChanged", None),
        RouteStarted(id) => ("RouteStarted", Some(id.0)),
        RouteEnded(id) => ("RouteEnded", Some(id.0)),
        TurnChanged(id, _) => ("TurnChanged", Some(id.0)),
        TurnPending(id) => ("TurnPending", Some(id.0)),
        TurnHidden(id) => ("TurnHidden", Some(id.0)),
    }
}

fn discard(link: &CarManager, pending: Option<Pending>, reason: &'static str) {
    if let Some(old) = pending {
        link.timeline("app", "navigation.discarded", || {
            let (kind, route_id) = identity(&old.event);
            json!({"epoch": old.epoch, "kind": kind, "route_id": route_id, "reason": reason, "retries": old.retries})
        });
    }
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

    pub(crate) fn navigation(&mut self, link: &CarManager, event: HostNavigation, reason: &'static str) {
        use HostNavigation::*;
        link.timeline("app", "navigation.generated", || {
            let (kind, route_id) = identity(&event);
            let mut fields = json!({
                "epoch": self.epoch, "kind": kind, "route_id": route_id, "reason": reason,
                "session": self.navigation.is_some(),
            });
            if let TurnChanged(_, turn) = &event {
                fields["action"] = json!(turn.action);
                fields["next_turn"] = json!(turn.next_turn);
                fields["remaining_m"] = json!(turn.remaining_distance);
                fields["total_m"] = json!(turn.total_distance);
            }
            fields
        });
        // Before handshake the adapter snapshot is the only source for restore.
        let Some(nav) = &mut self.navigation else {
            return;
        };
        let [withdraw, start, turn] = &mut nav.pending;
        let pending = Pending {
            epoch: self.epoch,
            event,
            retries: 0,
        };
        match pending.event {
            SourceChanged | RouteEnded(_) => {
                // Ending a route that never entered the FIFO must not replace
                // the withdrawal of the preceding route or phone.
                if pending.event == SourceChanged || start.is_none() {
                    discard(link, withdraw.replace(pending), "replaced");
                } else {
                    discard(link, Some(pending), "start_not_sent");
                }
                discard(link, start.take(), "withdrawn");
                discard(link, turn.take(), "withdrawn");
            }
            RouteStarted(_) => {
                discard(link, start.replace(pending), "replaced");
                discard(link, turn.take(), "route_started");
            }
            TurnChanged(..) | TurnPending(_) | TurnHidden(_) => discard(link, turn.replace(pending), "replaced"),
        }
        self.flush_navigation(link);
    }

    fn drop_navigation(&mut self, link: &CarManager, reason: &'static str) {
        if let Some(nav) = self.navigation.take() {
            for slot in nav.pending {
                discard(link, slot, reason);
            }
        }
    }

    fn flush_navigation(&mut self, link: &CarManager) {
        if !link.ready() {
            self.drop_navigation(link, "not_ready");
            return;
        }
        let Some(nav) = &mut self.navigation else {
            return;
        };
        for slot in &mut nav.pending {
            let Some(Pending { epoch, event, retries }) = slot.take() else {
                continue;
            };
            let (kind, route_id) = identity(&event);
            let trace = |result: &'static str| {
                link.timeline(
                    "app->MD",
                    "navigation.enqueue",
                    || json!({"epoch": epoch, "kind": kind, "route_id": route_id, "result": result, "retries": retries}),
                );
            };
            match nav.session.try_send(HostCommand::Navigation(event)) {
                Ok(()) => trace("sent"),
                Err(error) => {
                    log::warn!("submit iAP2 navigation {kind} epoch {epoch} to OpenLife: {error}");
                    match error {
                        TrySendError::Full(command) => {
                            // A 100 ms tick retries the same slot. Report the first failure
                            // and the final retry count, without flooding the timeline.
                            if retries == 0 {
                                trace("full");
                            }
                            let HostCommand::Navigation(event) = command else {
                                unreachable!("only navigation commands are submitted")
                            };
                            *slot = Some(Pending {
                                epoch,
                                event,
                                retries: retries + 1,
                            });
                        }
                        TrySendError::Closed(_) => {
                            trace("closed");
                            self.drop_navigation(link, "closed");
                        }
                    }
                    return;
                }
            }
        }
    }

    pub(crate) fn playing(&self, link: &CarManager, item: NowPlaying) {
        link.0.sink.playing(item);
    }

    fn clear(&mut self, link: &CarManager, reason: &'static str) {
        // RECORD alone has no iAP2 source to withdraw.
        if !self.active {
            return;
        }
        self.navigation(link, HostNavigation::SourceChanged, reason);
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
        state.clear(self, "iap2_open");
        state.phone = Some(phone);
        state.active = true;
        self.timeline("app", "navigation.open", || json!({"epoch":state.epoch}));
        state.epoch
    }

    pub(crate) fn metadata_for(&self, epoch: u64) -> Option<MutexGuard<'_, Metadata>> {
        let state = self.metadata_state();
        (state.epoch == epoch).then_some(state)
    }

    pub(crate) fn close_metadata(&self, epoch: u64) {
        if let Some(mut state) = self.metadata_for(epoch) {
            state.clear(self, "iap2_close");
        }
    }

    pub(crate) fn record_metadata(&self, phone: u64) {
        let mut state = self.metadata_state();
        if state.phone.is_some_and(|old| old != phone) {
            state.clear(self, "record_replaced");
        }
        state.phone = Some(phone);
    }

    pub(crate) fn release_metadata(&self, phone: u64) {
        let mut state = self.metadata_state();
        if state.phone == Some(phone) {
            state.clear(self, "phone_released");
            state.phone = None;
        }
    }

    pub(crate) fn restore_metadata(&self) {
        let mut state = self.metadata_state();
        state.drop_navigation(self, "session_replaced");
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
            state.navigation(self, event, "restore");
        }
        for item in state.adapter.playing_snapshot().into_iter().flatten() {
            state.playing(self, item);
        }
    }

    pub(crate) fn drive_metadata(&self) -> AppResult<()> {
        let mut state = self.metadata_state();
        if let Some(event) = state.adapter.expire(Instant::now()) {
            let reason = match event {
                HostNavigation::RouteEnded(_) => "stale_route",
                HostNavigation::TurnHidden(_) => "empty_list_timeout",
                _ => unreachable!("expiry can only end a route or hide a turn"),
            };
            state.navigation(self, event, reason);
        } else {
            state.flush_navigation(self);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/phone_metadata.rs"]
mod tests;
