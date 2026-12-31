use std::{
    slice,
    time::{Duration, Instant},
};

use catplay_carplay::carplay_rx::sink::InviteTarget;
use catplay_iap2_bt::BluetoothManager;
use catplay_util::sleep;
use futures::future::{BoxFuture, Shared};
use log::{debug, info, warn};
use macaddr::MacAddr6;
use tokio::sync::watch;

/// Reads the last-connect cache file: one address per line, most recent first.
pub(crate) fn parse_recent(content: &str) -> Vec<MacAddr6> {
    content
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

pub(crate) fn format_recent(recent: &[MacAddr6]) -> String {
    recent.iter().map(|mac| format!("{mac}\n")).collect()
}

/// Order in which to page the phones: those that connected before, most recent first, then the other paired ones.
///
/// Without the paired list (`None`) the recent phones are all there is to go by.
fn page_order(recent: &[MacAddr6], paired: Option<&[MacAddr6]>) -> Vec<MacAddr6> {
    let Some(paired) = paired else {
        return recent.to_vec();
    };

    let known = recent.iter().filter(|mac| paired.contains(mac));
    let new = paired.iter().filter(|mac| !recent.contains(mac));
    known.chain(new).copied().collect()
}

/// Which phone to invite: the picked one alone, or else any paired phone except the one being unpaired.
pub(crate) fn invite_target(
    pick: Option<MacAddr6>,
    recent: &[MacAddr6],
    paired: &[MacAddr6],
    forgetting: Option<MacAddr6>,
) -> InviteTarget {
    if let Some(mac) = pick {
        return InviteTarget::Only(mac);
    }

    let staying: Vec<_> = paired
        .iter()
        .copied()
        .filter(|mac| Some(*mac) != forgetting)
        .collect();
    InviteTarget::Any(page_order(recent, Some(&staying)))
}

/// The phones a disconnect is about.
pub(crate) struct Pause {
    /// Phones that were paired at the disconnect.
    pub(crate) left_alone: Vec<MacAddr6>,
    /// Phones forgotten since, and the one still being unpaired at the disconnect.
    /// Each one counts as new again once it was gone from the paired list.
    pub(crate) forgotten: Vec<MacAddr6>,
}

impl Pause {
    /// The phone that paired after the disconnect, if any.
    pub(crate) fn newly_paired(&mut self, paired: &[MacAddr6]) -> Option<MacAddr6> {
        // A phone missing without being forgotten stays: the list is empty for a moment when BlueZ restarts
        self.left_alone
            .retain(|mac| paired.contains(mac) || !self.forgotten.contains(mac));
        paired
            .iter()
            .copied()
            .find(|mac| !self.left_alone.contains(mac))
    }
}

/// Pages the paired phones in turn until one of them connects to iAP2.
///
/// A phone only starts CarPlay once it sees a Bluetooth connection from the dongle, so this is what brings a phone in.
pub(crate) async fn page_phones(
    hci: String,
    pick: Option<(MacAddr6, Instant)>,
    recent: Vec<MacAddr6>,
    unpairing: Option<Shared<BoxFuture<'static, ()>>>,
    calling: watch::Sender<Option<MacAddr6>>,
) {
    /// Marks the call as over, also when the paging is dropped in the middle of it.
    struct CallEnd<'a>(&'a watch::Sender<Option<MacAddr6>>);
    impl Drop for CallEnd<'_> {
        fn drop(&mut self) {
            self.0.send_replace(None);
        }
    }

    const INVITE_DEADLINE: Duration = Duration::from_millis(60000);
    const INVITE_RETRY: Duration = Duration::from_millis(100);
    // After the first minute, keep paging at a lower duty cycle so a phone that
    // arrives late (or turns Bluetooth on late) still gets reconnected. The task is
    // dropped, and the paging stops, once a session is received.
    const INVITE_RETRY_SLOW: Duration = Duration::from_millis(10000);

    if let Some(unpairing) = unpairing {
        unpairing.await;
    }
    let paired = BluetoothManager::paired_phones(&hci)
        .await
        .inspect_err(|err| warn!("Failed to list paired iPhones, paging only those that connected before: {err:?}"))
        .ok();
    let order = page_order(&recent, paired.as_deref());

    let invite_deadline = Instant::now() + INVITE_DEADLINE;
    let mut slow = false;

    loop {
        let round = match &pick {
            Some((mac, until)) if Instant::now() < *until => slice::from_ref(mac),
            _ => &order[..],
        };
        if round.is_empty() {
            debug!("No paired iPhone to page");
            return;
        }

        let mut last_err = None;
        for peer_mac in round {
            calling.send_replace(Some(*peer_mac));
            let _call_end = CallEnd(&calling);
            match BluetoothManager::invite_iphone(&hci, peer_mac).await {
                Ok(_) => {
                    info!("Successful reconnect to iPhone peer {peer_mac}");
                    return;
                }
                Err(err) => {
                    last_err.replace(err);
                }
            }
        }

        let remaining = invite_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            if !slow {
                slow = true;
                if let Some(err) = last_err.as_ref() {
                    warn!("Failed to reconnect to any iPhone peer before invite deadline: {err:?}; retrying every {INVITE_RETRY_SLOW:?}");
                }
            }
            sleep(INVITE_RETRY_SLOW).await;
            continue;
        }

        sleep(remaining.min(INVITE_RETRY)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MacAddr6 = MacAddr6::new(0xaa, 0, 0, 0, 0, 1);
    const B: MacAddr6 = MacAddr6::new(0xbb, 0, 0, 0, 0, 2);
    const C: MacAddr6 = MacAddr6::new(0xcc, 0, 0, 0, 0, 3);

    #[test]
    fn pages_recent_phones_first_then_other_paired_ones() {
        assert_eq!(page_order(&[B, A], Some(&[A, B, C])), vec![B, A, C]);
    }

    #[test]
    fn does_not_page_a_phone_that_is_no_longer_paired() {
        assert_eq!(page_order(&[B, A], Some(&[A])), vec![A]);
    }

    #[test]
    fn pages_recent_phones_when_the_paired_list_is_unavailable() {
        assert_eq!(page_order(&[B, A], None), vec![B, A]);
    }

    #[test]
    fn does_not_invite_a_phone_that_is_being_forgotten() {
        assert_eq!(invite_target(None, &[B, A], &[A, B], Some(B)), InviteTarget::Any(vec![A]));
    }

    #[test]
    fn does_not_invite_a_recent_phone_that_is_not_paired() {
        assert_eq!(invite_target(None, &[C, A], &[A, B], None), InviteTarget::Any(vec![A, B]));
    }

    #[test]
    fn invites_only_the_picked_phone() {
        assert_eq!(invite_target(Some(B), &[A, B], &[A, B], None), InviteTarget::Only(B));
    }

    #[test]
    fn a_phone_paired_after_the_disconnect_ends_the_pause() {
        let mut pause = Pause {
            left_alone: vec![A, B],
            forgotten: vec![],
        };
        assert_eq!(pause.newly_paired(&[A, B]), None);
        assert_eq!(pause.newly_paired(&[A, B, C]), Some(C));
    }

    #[test]
    fn a_bluez_restart_does_not_end_the_pause() {
        let mut pause = Pause {
            left_alone: vec![A, B],
            forgotten: vec![],
        };
        assert_eq!(pause.newly_paired(&[]), None);
        assert_eq!(pause.newly_paired(&[A, B]), None);
    }

    #[test]
    fn a_forgotten_phone_ends_the_pause_only_when_paired_again() {
        let mut pause = Pause {
            left_alone: vec![A, B],
            forgotten: vec![B],
        };
        assert_eq!(pause.newly_paired(&[A, B]), None, "still being unpaired");
        assert_eq!(pause.newly_paired(&[A]), None);
        assert_eq!(pause.newly_paired(&[A, B]), Some(B));
    }

    #[test]
    fn reads_the_single_address_file_of_older_versions() {
        assert_eq!(parse_recent("aa:00:00:00:00:01\n"), vec![A]);
        assert_eq!(parse_recent(&format_recent(&[B, A])), vec![B, A]);
    }
}
