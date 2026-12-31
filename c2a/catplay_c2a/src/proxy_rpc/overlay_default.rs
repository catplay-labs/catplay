use crate::{
    proxy_rpc::{
        InputEvent, InputResult, OverlayPeerState, OverlayPolicy, PairingTarget, PhoneRequest, Picker, PickerAction, Press, PressTarget,
    },
    ui::{UiState, on_title_button},
};
use catplay_bt::{BluezManager, PairedDevice, PairingRequest};
use catplay_util::{EventReconciler, EventSleeper, EventToken, LazyAsync, event_select};

const HCI: &str = "hci0";
use log::{debug, warn};
use macaddr::MacAddr6;
use std::time::Duration;
use tokio::sync::watch;

/// A CatPlay screen.
#[derive(Clone, PartialEq, Eq)]
enum Screen {
    /// Each request has a separate screen, told apart by phone and code.
    Pairing {
        remote_mac: String,
        passkey: u32,
    },
    Accepted,
    Picker,
}

/// What the driver did on one of the pairing screens.
#[derive(Debug, PartialEq, Eq)]
enum PairingChoice {
    Go,
    Cancel,
}

/// Phone whose pairing code was accepted here, while the rest of the setup is up to its owner.
struct AcceptedPhone {
    name: String,
    /// Ends when the phone drops its Bluetooth link.
    left: LazyAsync<()>,
}

pub struct OverlayPolicyDefault {
    bluez: LazyAsync<BluezManager>,
    peer: OverlayPeerState,
    overlay: Option<UiState>,
    picker: Picker,
    phones: watch::Receiver<Vec<PairedDevice>>,
    /// The phone a Bluetooth connection is being made to at this moment.
    calling: watch::Receiver<Option<MacAddr6>>,
    /// Tells how to add a phone. Pairing is open while the picker is up, so there is nothing to press for it.
    picker_hint: String,
    /// The finger on the car's screen, from touch to lift. It is followed under the phone's screen too, so
    /// that a touch begun there is known when a CatPlay screen comes up.
    press: Press<PressTarget>,
    /// The CatPlay screen that `press` was last followed on, if one was up.
    press_screen: Option<Screen>,
    accepted_phone: Option<AcceptedPhone>,
    /// Whether the adapter was last told to be open to new phones. None until it was told, and again after telling it failed.
    pairing_open: Option<bool>,
    /// Yields what the adapter was told, or nothing if telling it failed.
    pairing_switch: Option<LazyAsync<Option<bool>>>,
}

impl OverlayPolicyDefault {
    /// `back_to_car` tells whether the picker offers to leave for the car's UI.
    pub fn new(
        phones: watch::Receiver<Vec<PairedDevice>>,
        calling: watch::Receiver<Option<MacAddr6>>,
        bt_name: &str,
        back_to_car: bool,
    ) -> Self {
        Self {
            bluez: LazyAsync::new(Self::start_pin_agent),
            peer: OverlayPeerState::Unconnected,
            overlay: None,
            picker: Picker::new(back_to_car),
            phones,
            calling,
            press: Press::default(),
            press_screen: None,
            accepted_phone: None,
            pairing_open: None,
            pairing_switch: None,
            picker_hint: format!("To add a phone, pick \"{bt_name}\" in Bluetooth settings"),
        }
    }

    /// Opens the phone picker over the running session. Returns false when there is none.
    pub fn open_picker(&mut self) -> bool {
        self.picker.open()
    }

    pub fn picker_shown(&self) -> bool {
        self.picker.shown()
    }

    pub fn set_connected_phone(&mut self, addr: MacAddr6) {
        self.picker.set_connected(addr);
    }

    /// The phone behind a request, if it is a paired one that answers the dongle's call by asking to pair again.
    ///
    /// Such a phone refused the key saved for it, which it does after its owner removed the dongle from it.
    /// A paired phone that asks while it is not being called has its owner asking, and gets the pairing screen.
    fn lost_phone(&self, request: &PairingRequest) -> Option<MacAddr6> {
        let addr = request.remote_mac.parse().ok()?;
        (request.paired && *self.calling.borrow() == Some(addr)).then_some(addr)
    }

    /// Turns down the pairing request of a phone that lost its pairing with the dongle, and returns the phone.
    ///
    /// It is to be forgotten here too, or every reconnect attempt would ask its owner to pair again.
    pub fn take_lost_phone(&mut self) -> Option<MacAddr6> {
        let request = self.bluez.as_ref().as_ref()?.get_pairing_request()?;
        let addr = self.lost_phone(&request)?;
        request.reject();
        Some(addr)
    }

    /// The pairing request to show, if one came in while a CatPlay screen is up.
    ///
    /// One for [`Self::take_lost_phone`] is left out, or a press could accept it first.
    fn pairing_request(&self) -> Option<PairingRequest> {
        if self.peer != OverlayPeerState::Unconnected && !self.picker_shown() {
            return None;
        }
        self.bluez
            .as_ref()
            .as_ref()
            .and_then(|bluez| bluez.get_pairing_request())
            .filter(|request| self.lost_phone(request).is_none())
    }

    /// Which CatPlay screen is up, given the pairing request to show.
    fn screen(&self, request: Option<&PairingRequest>) -> Option<Screen> {
        if let Some(request) = request {
            return Some(Screen::Pairing {
                remote_mac: request.remote_mac.clone(),
                passkey: request.passkey,
            });
        }
        if self.accepted_phone.is_some() {
            return Some(Screen::Accepted);
        }
        self.picker_shown().then_some(Screen::Picker)
    }

    /// Ties the finger and a question to the screen they began on: what comes up later is not what the driver pressed.
    fn follow_screen(&mut self, screen: Option<Screen>) {
        if self.press_screen != screen {
            self.press.call_off();
            self.picker.drop_question();
            self.press_screen = screen;
        }
    }

    /// Follows the driver's input on one of the pairing screens. Returns what it came to, if anything yet.
    fn pairing_choice(&mut self, events: &[InputEvent]) -> Option<PairingChoice> {
        events
            .iter()
            .filter_map(|event| match *event {
                InputEvent::Touch { x, y } => {
                    let under = match on_title_button(x, y) {
                        true => PairingTarget::Cancel,
                        false => PairingTarget::Screen,
                    };
                    self.press.touch(Some(PressTarget::Pairing(under)));
                    None
                }
                InputEvent::Lift => match self.press.lift()? {
                    PressTarget::Pairing(PairingTarget::Cancel) => Some(PairingChoice::Cancel),
                    PressTarget::Pairing(PairingTarget::Screen) => Some(PairingChoice::Go),
                    PressTarget::Picker(_) => None,
                },
                InputEvent::Select => Some(PairingChoice::Go),
                InputEvent::Back => Some(PairingChoice::Cancel),
                InputEvent::Turn(_) => None,
            })
            .last()
    }

    /// Puts up the screen that sends the driver on to the phone.
    ///
    /// It stays until a session starts, the phone drops its Bluetooth link or the driver closes it.
    fn await_phone(&mut self, request: &PairingRequest) {
        let Ok(addr) = request.remote_mac.parse::<MacAddr6>() else {
            warn!("Unreadable address of pairing iPhone {}", request.remote_mac);
            return;
        };
        let hci = request.hci.clone();

        self.accepted_phone = Some(AcceptedPhone {
            name: request.remote_name.clone().unwrap_or("unknown".into()),
            left: LazyAsync::new(move || async move {
                match BluezManager::new().disconnected(&hci, addr).await {
                    Ok(()) => debug!("iPhone {addr} left before its session started"),
                    Err(err) => warn!("Lost track of the setup of iPhone {addr}: {err}"),
                }
            }),
        });
    }

    /// What to ask of the phone side once a pairing is accepted here. `paired` is as in [`PairingRequest`].
    fn on_accepted(&self, remote_mac: &str, paired: bool) -> Option<PhoneRequest> {
        // The paired list does not change when a paired phone pairs again, so nothing else brings it in
        if !paired || self.peer != OverlayPeerState::Unconnected {
            return None;
        }
        // `await_phone` warns about an address that does not parse
        remote_mac.parse().ok().map(PhoneRequest::Select)
    }

    /// Returns the agent that reports pairing requests, once BlueZ is up.
    async fn start_pin_agent() -> BluezManager {
        loop {
            let mut mgr = BluezManager::new();
            match mgr.register_pin_agent().await {
                Ok(()) => return mgr,
                Err(err) => {
                    debug!("BlueZ agent not available: {err}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    /// Makes the adapter visible and open to new phones, or neither. Returns `open` once both are set.
    async fn switch_pairing(open: bool) -> Option<bool> {
        let bluez = BluezManager::new();
        let switched = match bluez.set_discoverable(HCI, open).await {
            Ok(()) => bluez.set_pairable(HCI, open).await,
            Err(err) => Err(err),
        };

        match switched {
            Ok(()) => Some(open),
            Err(err) => {
                warn!("Failed to open or close BlueZ adapter to new phones: {err}");
                // Leaves time for BlueZ to recover before the next try
                tokio::time::sleep(Duration::from_secs(1)).await;
                None
            }
        }
    }

    /// Keeps the adapter open to new phones while the picker is up or a phone is in the middle of pairing, and closed otherwise.
    fn reconcile_pairing(&mut self) {
        if let Some(switch) = self.pairing_switch.as_mut() {
            let Some(told) = switch.take() else {
                return;
            };
            self.pairing_open = told;
            self.pairing_switch = None;
        }

        let Some(bluez) = self.bluez.as_ref() else {
            return;
        };
        // A pending request and an accepted phone both count as in the middle of pairing
        let open = self.picker.shown() || bluez.get_pairing_request().is_some() || self.accepted_phone.is_some();
        if self.pairing_open != Some(open) {
            self.pairing_switch = Some(LazyAsync::new(move || Self::switch_pairing(open)));
        }
    }
}

impl OverlayPolicy for OverlayPolicyDefault {
    fn overlay(&mut self) -> Option<UiState> {
        let request = self.pairing_request();
        self.follow_screen(self.screen(request.as_ref()));

        if let Some(req) = request {
            return Some(UiState::Pairing {
                device: req.remote_name.unwrap_or("unknown".into()),
                pin: format!("{}", req.passkey),
                cancel_held: self.press.held() == Some(PressTarget::Pairing(PairingTarget::Cancel)),
            });
        }

        if let Some(phone) = &self.accepted_phone {
            return Some(UiState::PairingAccepted {
                device: phone.name.clone(),
            });
        }

        // return Some(UiState::Connecting {
        //     device: "iPhone".into(),
        //     ticks: 10,
        // });

        if self.picker_shown() {
            let held = match self.press.held() {
                Some(PressTarget::Picker(item)) => Some(item),
                Some(PressTarget::Pairing(_)) | None => None,
            };
            return Some(
                self.picker
                    .state(&self.phones.borrow(), &self.picker_hint, held),
            );
        }

        None
    }

    fn on_input(&mut self, events: Option<&[InputEvent]>) -> InputResult {
        let request = self.pairing_request();
        self.follow_screen(self.screen(request.as_ref()));

        if let Some(req) = request {
            let choice = match events {
                // Any report accepts on cars with nothing to press that is understood, they have no other way to
                None => Some(PairingChoice::Go),
                Some(events) => self.pairing_choice(events),
            };
            let request = match choice {
                Some(PairingChoice::Go) => {
                    self.await_phone(&req);
                    let request = self.on_accepted(&req.remote_mac, req.paired);
                    req.accept();
                    request
                }
                Some(PairingChoice::Cancel) => {
                    req.reject();
                    None
                }
                None => None,
            };
            return InputResult {
                forward: false,
                action: request.map(PickerAction::Phone),
            };
        }
        if self.accepted_phone.is_some() {
            // A phone whose owner turns CarPlay down stays connected and says nothing, so the driver closes the screen
            if events.is_some_and(|events| self.pairing_choice(events).is_some()) {
                self.accepted_phone = None;
            }
            return InputResult {
                forward: false,
                action: None,
            };
        }

        if !self.picker_shown() {
            for event in events.unwrap_or_default() {
                match event {
                    InputEvent::Touch { .. } => self.press.touch(None),
                    InputEvent::Lift => {
                        self.press.lift();
                    }
                    InputEvent::Turn(_) | InputEvent::Select | InputEvent::Back => {}
                }
            }
            return InputResult {
                forward: true,
                action: None,
            };
        }

        let phones = self.phones.borrow();
        let action = events
            .unwrap_or_default()
            .iter()
            .filter_map(|event| self.picker.on_input(&phones, *event, &mut self.press))
            .last();
        InputResult { forward: false, action }
    }

    fn set_peer_state(&mut self, state: OverlayPeerState) {
        self.peer = state;
        if state != OverlayPeerState::Unconnected {
            self.accepted_phone = None;
        }
        self.picker
            .set_in_session(state != OverlayPeerState::Unconnected);
    }
}

impl EventReconciler for OverlayPolicyDefault {
    type Error = ();

    async fn reconcile(&mut self) -> Result<(), Self::Error> {
        if let Some(phone) = self.accepted_phone.as_mut()
            && phone.left.take().is_some()
        {
            self.accepted_phone = None;
        }
        self.reconcile_pairing();
        self.overlay = self.overlay();
        Ok(())
    }
}

impl EventSleeper for OverlayPolicyDefault {
    async fn sleep(&mut self) -> Option<EventToken> {
        event_select!(
            self.bluez,
            self.pairing_switch,
            self.accepted_phone.as_mut().map(|phone| &mut phone.left)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALEX: MacAddr6 = MacAddr6::new(2, 0, 0, 0, 0, 2);
    /// A place in the only row of a list of one phone, and beside the cancel button of a pairing screen.
    const ON_ALEX: InputEvent = InputEvent::Touch { x: 0.2, y: 0.4 };

    /// A policy that knows one phone, and the senders of its lists.
    fn policy() -> (OverlayPolicyDefault, impl Sized) {
        let phones = vec![PairedDevice {
            addr: ALEX,
            name: "Alex".into(),
        }];
        let (phones_tx, phones) = watch::channel(phones);
        let (calling_tx, calling) = watch::channel(None);
        let mut policy = OverlayPolicyDefault::new(phones, calling, "CatPlay", true);
        policy.overlay();
        (policy, (phones_tx, calling_tx))
    }

    fn pairing_screen(passkey: u32) -> Option<Screen> {
        Some(Screen::Pairing {
            remote_mac: ALEX.to_string(),
            passkey,
        })
    }

    fn action(policy: &mut OverlayPolicyDefault, event: InputEvent) -> Option<PickerAction> {
        policy.on_input(Some(&[event])).action
    }

    #[test]
    fn a_tap_on_a_phone_selects_it() {
        let (mut policy, _senders) = policy();
        assert_eq!(action(&mut policy, ON_ALEX), None);
        assert_eq!(
            action(&mut policy, InputEvent::Lift),
            Some(PickerAction::Phone(PhoneRequest::Select(ALEX)))
        );
    }

    #[test]
    fn a_touch_begun_on_the_phones_screen_does_nothing_in_the_picker() {
        let (mut policy, _senders) = policy();
        policy.set_peer_state(OverlayPeerState::Connected);
        assert!(policy.on_input(Some(&[ON_ALEX])).forward);

        policy.set_peer_state(OverlayPeerState::Unconnected);
        assert_eq!(action(&mut policy, ON_ALEX), None);
        assert_eq!(action(&mut policy, InputEvent::Lift), None);
        action(&mut policy, ON_ALEX);
        assert!(action(&mut policy, InputEvent::Lift).is_some());
    }

    #[test]
    fn a_touch_held_while_the_picker_goes_away_leaves_nothing_held() {
        let (mut policy, _senders) = policy();
        action(&mut policy, ON_ALEX);
        policy.set_peer_state(OverlayPeerState::Connected);
        policy.overlay();
        assert!(policy.on_input(Some(&[InputEvent::Lift])).forward);

        assert!(policy.open_picker());
        assert!(matches!(policy.overlay(), Some(UiState::Picker { cursor: None, .. })));
        action(&mut policy, ON_ALEX);
        assert!(action(&mut policy, InputEvent::Lift).is_some());
    }

    #[test]
    fn pairing_is_accepted_beside_cancel_and_turned_down_on_it() {
        const ON_CANCEL: InputEvent = InputEvent::Touch { x: 0.1, y: 0.1 };
        let (mut policy, _senders) = policy();
        let cases: [(&[InputEvent], Option<PairingChoice>); 8] = [
            (&[ON_ALEX, InputEvent::Lift], Some(PairingChoice::Go)),
            (&[ON_CANCEL, InputEvent::Lift], Some(PairingChoice::Cancel)),
            (&[ON_CANCEL, ON_ALEX, InputEvent::Lift], None),
            (&[ON_ALEX, ON_CANCEL, InputEvent::Lift], None),
            (&[InputEvent::Select], Some(PairingChoice::Go)),
            (&[InputEvent::Back], Some(PairingChoice::Cancel)),
            (&[InputEvent::Turn(1)], None),
            (&[], None),
        ];

        policy.follow_screen(pairing_screen(1));
        for (events, choice) in cases {
            assert_eq!(policy.pairing_choice(events), choice, "{events:?}");
        }
    }

    #[test]
    fn only_a_phone_that_pairs_again_without_a_session_is_brought_in() {
        let (mut policy, _senders) = policy();
        let alex = ALEX.to_string();
        assert_eq!(policy.on_accepted(&alex, true), Some(PhoneRequest::Select(ALEX)));
        assert_eq!(policy.on_accepted(&alex, false), None);

        policy.set_peer_state(OverlayPeerState::Connected);
        assert_eq!(policy.on_accepted(&alex, true), None);
    }

    #[test]
    fn a_first_press_on_forget_does_not_outlive_its_screen() {
        let (mut policy, _senders) = policy();
        action(&mut policy, InputEvent::Turn(1));
        action(&mut policy, InputEvent::Turn(1));
        assert_eq!(action(&mut policy, InputEvent::Select), None);

        // The request comes from BlueZ, so its screen is put up by hand
        policy.follow_screen(pairing_screen(1));
        policy.follow_screen(Some(Screen::Accepted));
        policy.follow_screen(Some(Screen::Picker));
        assert_eq!(action(&mut policy, InputEvent::Select), None);
        assert!(action(&mut policy, InputEvent::Select).is_some());
    }

    #[test]
    fn a_touch_begun_on_another_screen_does_not_answer_a_pairing() {
        let (mut policy, _senders) = policy();
        action(&mut policy, ON_ALEX);

        // The request comes from BlueZ, so its screen is put up by hand
        policy.follow_screen(pairing_screen(1));
        assert!(
            policy
                .pairing_choice(&[ON_ALEX, InputEvent::Lift])
                .is_none()
        );

        assert!(policy.pairing_choice(&[ON_ALEX]).is_none());
        policy.follow_screen(pairing_screen(2));
        assert!(
            policy
                .pairing_choice(&[ON_ALEX, InputEvent::Lift])
                .is_none()
        );

        assert!(policy.pairing_choice(&[ON_ALEX]).is_none());
        policy.follow_screen(Some(Screen::Picker));
        assert_eq!(action(&mut policy, InputEvent::Lift), None);
    }
}
