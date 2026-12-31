use std::{io, time::Duration};

use catplay_bonjour::{Bonjour, BonjourEntryHandle, BonjourType};
use catplay_util::{AbortOnDropHandle, sleep, spawn};
use log::debug;
use macaddr::MacAddr6;
use tokio::{select, sync::watch};

use crate::ctrl::{CarPlayCtrlBonjourEntry, CarPlayCtrlClient};

/// Which of the phones on the network gets the CarPlay invite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteTarget {
    /// The first phone that is there, whoever it is.
    First,
    /// Any of these phones, the first of them that is there. A phone that is not listed gets no invite.
    Any(Vec<MacAddr6>),
    /// This phone and no other.
    Only(MacAddr6),
}

impl Default for InviteTarget {
    fn default() -> Self {
        Self::Any(Vec::new())
    }
}

impl InviteTarget {
    /// Returns the index of the phone to invite, given the Bluetooth address each advertised phone reports.
    fn choose(&self, advertised: &[Option<MacAddr6>]) -> Option<usize> {
        let position = |wanted: &MacAddr6| advertised.iter().position(|id| id.as_ref() == Some(wanted));

        match self {
            Self::First => (!advertised.is_empty()).then_some(0),
            Self::Only(wanted) => position(wanted),
            Self::Any(allowed) => allowed.iter().find_map(position),
        }
    }
}

/// Keeps sending CarPlay invites to iPhones, until the struct is dropped.
pub struct CarPlayInviter {
    _bonjour: Bonjour,
    _entry: BonjourEntryHandle,
    _mac_addr: MacAddr6,
    _task: AbortOnDropHandle<()>,
}

impl CarPlayInviter {
    pub fn new(iface: &str, mac_addr: MacAddr6, entry: BonjourEntryHandle, target: watch::Receiver<InviteTarget>) -> io::Result<Self> {
        let bonjour = Bonjour::with_iface(iface, BonjourType::Ipv6AndIpv4)?;
        Ok(Self::with_bonjour(&bonjour, mac_addr, entry, target))
    }

    pub fn with_bonjour(bonjour: &Bonjour, mac_addr: MacAddr6, entry: BonjourEntryHandle, target: watch::Receiver<InviteTarget>) -> Self {
        let task = spawn(Self::work(bonjour.clone(), mac_addr, entry.clone(), target));

        Self {
            _bonjour: bonjour.clone(),
            _task: task,
            _mac_addr: mac_addr,
            _entry: entry,
        }
    }

    async fn work(bonjour: Bonjour, mac_addr: MacAddr6, entry: BonjourEntryHandle, mut target: watch::Receiver<InviteTarget>) {
        const TIMEOUT: Duration = Duration::from_secs(3);
        const MAX_ATTEMPTS: usize = 5;
        const RETRY_DELAY: Duration = Duration::from_millis(1000);

        debug!("Watching for clients");
        let mut recv = bonjour.watch::<CarPlayCtrlBonjourEntry>();

        'choose: loop {
            let b = recv.borrow().clone();
            let phones: Vec<_> = b.iter().collect();
            // The id is the Bluetooth address of the phone
            let advertised: Vec<_> = phones
                .iter()
                .map(|phone| phone.1.entry.data.id.parse::<MacAddr6>().ok())
                .collect();
            let phone = target
                .borrow_and_update()
                .choose(&advertised)
                .map(|index| phones[index]);

            if let Some(phone) = phone {
                // For some reason, iPhone often loses or discards our initial Bonjour advertisement
                // and then invites get accepted but never result in any connections.
                // This is easily reproducible if Wi-Fi connects before Bluetooth does,
                // and restarting Wi-Fi on iPhone's side results in immediate connection...

                // To fix it, we force advertisement before inviting.
                entry.reannounce();

                let client = CarPlayCtrlClient::new(&phone.1.entry);
                let hostname = &phone.1.entry.meta.hostname;

                for i in 0..MAX_ATTEMPTS {
                    debug!("Inviting client(attempt {}/{}): {:?}", i + 1, MAX_ATTEMPTS, hostname);
                    select! {
                        result = client.connect(&mac_addr, TIMEOUT) => {
                            match result {
                                Ok(_) => { debug!("Invite accepted by {}", hostname); break },
                                Err(err) => {
                                    debug!("Invite rejected by {}: {err:?}", hostname)
                                }
                            }
                        }

                        Ok(_) = recv.changed() => {
                            debug!("Interrupting, because a change was detected");
                        }

                        // Another phone may be wanted now, choose again
                        Ok(_) = target.changed() => continue 'choose,
                    }
                }
            }

            select! {
                _ = sleep(RETRY_DELAY) => {}
                Ok(_) = recv.changed() => {
                    debug!("Interrupting, because a change was detected");
                }
                Ok(_) = target.changed() => {}
            }
        }
    }
}

impl Drop for CarPlayInviter {
    fn drop(&mut self) {
        debug!("Dropped CarPlayInviter!");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MacAddr6 = MacAddr6::new(0xaa, 0, 0, 0, 0, 1);
    const B: MacAddr6 = MacAddr6::new(0xbb, 0, 0, 0, 0, 2);
    const C: MacAddr6 = MacAddr6::new(0xcc, 0, 0, 0, 0, 3);

    #[test]
    fn first_invites_whoever_is_there() {
        assert_eq!(InviteTarget::First.choose(&[None, Some(A)]), Some(0));
        assert_eq!(InviteTarget::First.choose(&[]), None);
    }

    #[test]
    fn only_invites_the_wanted_phone() {
        assert_eq!(InviteTarget::Only(B).choose(&[Some(A), Some(B)]), Some(1));
        assert_eq!(InviteTarget::Only(B).choose(&[Some(A)]), None);
    }

    #[test]
    fn any_follows_the_preferred_order() {
        let target = InviteTarget::Any(vec![B, A]);

        assert_eq!(target.choose(&[Some(A), Some(B)]), Some(1));
        assert_eq!(target.choose(&[Some(C), Some(A)]), Some(1));
    }

    #[test]
    fn a_phone_that_is_not_listed_gets_no_invite() {
        assert_eq!(InviteTarget::Any(vec![B]).choose(&[None, Some(C)]), None);
        assert_eq!(InviteTarget::default().choose(&[Some(C)]), None);
    }
}
