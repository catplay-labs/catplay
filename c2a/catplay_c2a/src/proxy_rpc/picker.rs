use catplay_bt::PairedDevice;
use macaddr::MacAddr6;

use crate::{
    proxy_rpc::{InputEvent, Press, PressTarget},
    ui::{PickerRow, PickerTarget, UiState, picker_target_at},
};

/// Something the driver asked for about a phone. The side that talks to phones carries it out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneRequest {
    /// Bring this phone in, ending the session of any other.
    Select(MacAddr6),
    /// End the running session and bring no phone in until one is selected or newly paired, or a car connects again.
    Disconnect,
    /// Unpair this phone. `connected` tells whether the running session belongs to it.
    Forget { addr: MacAddr6, connected: bool },
}

/// What a choice in the picker leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerAction {
    Phone(PhoneRequest),
    /// Show the car's UI. The session goes on underneath.
    BackToCar,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Phone(MacAddr6),
    BackToCar,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Disconnect,
    Forget,
}

/// Something in the picker that can be chosen, named by what it is.
///
/// Its place on screen is a [`PickerTarget`], which moves when the paired phones change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PickerItem {
    row: Row,
    button: Option<Button>,
}

/// The phone picker: what it lists and what the driver's input does to it.
///
/// The paired phones are passed in on each call, since they can change at any time.
#[derive(Default)]
pub struct Picker {
    /// Whether the car has a UI to leave for. It does when it puts its icon on the phone's home screen.
    back_to_car: bool,
    in_session: bool,
    /// Phone of the running session, once it has told its address.
    connected: Option<MacAddr6>,
    /// Whether the driver opened the picker over a session.
    open: bool,
    /// Phone the driver chose that has not connected yet.
    picked: Option<MacAddr6>,
    cursor: Option<PickerItem>,
    /// Phone whose forget button was pressed once. A second press forgets it.
    confirm_forget: Option<MacAddr6>,
}

impl Picker {
    pub fn new(back_to_car: bool) -> Self {
        Self {
            back_to_car,
            ..Default::default()
        }
    }

    pub fn set_in_session(&mut self, in_session: bool) {
        if self.in_session == in_session {
            return;
        }
        self.in_session = in_session;
        self.cursor = None;
        self.confirm_forget = None;

        if in_session {
            self.picked = None;
        } else {
            self.connected = None;
            self.open = false;
        }
    }

    pub fn set_connected(&mut self, addr: MacAddr6) {
        self.connected = Some(addr);
    }

    /// Takes back a first press on a forget button, for when another screen came up.
    pub fn drop_question(&mut self) {
        self.confirm_forget = None;
    }

    /// Opens the picker over the running session. Returns false when there is none.
    pub fn open(&mut self) -> bool {
        self.open = self.in_session;
        self.open
    }

    /// Whether the picker is up: whenever no phone has a session, and over a session once opened.
    ///
    /// A pairing screen covers it.
    pub fn shown(&self) -> bool {
        !self.in_session || self.open
    }

    fn buttons_of(&self, addr: MacAddr6) -> &'static [Button] {
        match self.connected == Some(addr) {
            true => &[Button::Disconnect, Button::Forget],
            false => &[Button::Forget],
        }
    }

    /// Everything that can be chosen, in the order the knob goes through it, with its place on screen.
    fn items(&self, phones: &[PairedDevice]) -> Vec<(PickerTarget, PickerItem)> {
        phones
            .iter()
            .map(|phone| (Row::Phone(phone.addr), self.buttons_of(phone.addr)))
            .chain(self.back_to_car.then_some((Row::BackToCar, [].as_slice())))
            .enumerate()
            .flat_map(|(index, (row, buttons))| {
                let buttons = buttons
                    .iter()
                    .enumerate()
                    .map(|(place, button)| (Some(place), Some(*button)));
                std::iter::once((None, None))
                    .chain(buttons)
                    .map(move |(place, button)| (PickerTarget { row: index, button: place }, PickerItem { row, button }))
            })
            .collect()
    }

    fn item_at(&self, phones: &[PairedDevice], x: f32, y: f32) -> Option<PickerItem> {
        let under = picker_target_at(&self.rows(phones), self.back_to_car, x, y)?;
        self.items(phones)
            .into_iter()
            .find_map(|(target, item)| (target == under).then_some(item))
    }

    /// Label of the button that leaves for the car's UI.
    fn back_label(&self) -> Option<String> {
        self.back_to_car.then(|| "< Back to car".into())
    }

    /// The phones as drawn. The button back to the car is drawn apart from them, see `back_label`.
    fn rows(&self, phones: &[PairedDevice]) -> Vec<PickerRow> {
        phones
            .iter()
            .map(|phone| PickerRow {
                label: phone.name.clone(),
                note: if self.connected == Some(phone.addr) {
                    "Connected".into()
                } else if self.picked == Some(phone.addr) {
                    "Connecting".into()
                } else {
                    String::new()
                },
                buttons: self
                    .buttons_of(phone.addr)
                    .iter()
                    .map(|button| match button {
                        Button::Disconnect => "Disconnect",
                        Button::Forget if self.confirm_forget == Some(phone.addr) => "Confirm?",
                        Button::Forget => "Forget",
                    })
                    .map(String::from)
                    .collect(),
            })
            .collect()
    }

    /// The picker as drawn. `held` is what a finger holds down.
    pub fn state(&self, phones: &[PairedDevice], hint: &str, held: Option<PickerItem>) -> UiState {
        // A finger holding something down shows the same way as the knob resting on it
        let lit = held.or(self.cursor);
        UiState::Picker {
            rows: self.rows(phones),
            back: self.back_label(),
            cursor: self
                .items(phones)
                .into_iter()
                .find_map(|(target, item)| (Some(item) == lit).then_some(target)),
            hint: hint.into(),
        }
    }

    /// Follows the driver's input while the picker is on screen. `press` is the finger on the car's screen.
    pub fn on_input(&mut self, phones: &[PairedDevice], event: InputEvent, press: &mut Press<PressTarget>) -> Option<PickerAction> {
        match event {
            InputEvent::Touch { x, y } => {
                press.touch(self.item_at(phones, x, y).map(PressTarget::Picker));
                None
            }
            InputEvent::Lift => match press.lift() {
                Some(PressTarget::Picker(item)) => self.activate(phones, item),
                Some(PressTarget::Pairing(_)) | None => {
                    self.confirm_forget = None;
                    None
                }
            },
            InputEvent::Turn(steps) => {
                self.confirm_forget = None;
                self.move_cursor(phones, steps);
                None
            }
            InputEvent::Select => self.cursor.and_then(|item| self.activate(phones, item)),
            InputEvent::Back => {
                self.confirm_forget = None;
                self.open = false;
                None
            }
        }
    }

    fn move_cursor(&mut self, phones: &[PairedDevice], steps: i32) {
        let items = self.items(phones);
        let current = self
            .cursor
            .and_then(|cursor| items.iter().position(|(_, item)| *item == cursor));
        let next = match current {
            Some(index) => index.saturating_add_signed(steps as isize),
            None => 0,
        };
        self.cursor = items
            .get(next.min(items.len().saturating_sub(1)))
            .map(|(_, item)| *item);
    }

    fn activate(&mut self, phones: &[PairedDevice], item: PickerItem) -> Option<PickerAction> {
        // Its phone may have left the list since the cursor or the finger came to it
        if !self.items(phones).iter().any(|(_, listed)| *listed == item) {
            return None;
        }
        let confirming = self.confirm_forget.take();

        match (item.row, item.button) {
            (Row::BackToCar, _) => {
                self.open = false;
                Some(PickerAction::BackToCar)
            }
            (Row::Phone(addr), None) => {
                self.open = false;
                if self.connected == Some(addr) {
                    // Already the one in use, so only close the picker
                    return None;
                }
                self.picked = Some(addr);
                Some(PickerAction::Phone(PhoneRequest::Select(addr)))
            }
            (Row::Phone(_), Some(Button::Disconnect)) => {
                self.open = false;
                self.picked = None;
                Some(PickerAction::Phone(PhoneRequest::Disconnect))
            }
            (Row::Phone(addr), Some(Button::Forget)) => {
                if confirming != Some(addr) {
                    self.confirm_forget = Some(addr);
                    return None;
                }
                if self.picked == Some(addr) {
                    self.picked = None;
                }
                Some(PickerAction::Phone(PhoneRequest::Forget {
                    addr,
                    connected: self.connected == Some(addr),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAM: MacAddr6 = MacAddr6::new(2, 0, 0, 0, 0, 1);
    const ALEX: MacAddr6 = MacAddr6::new(2, 0, 0, 0, 0, 2);

    fn phones() -> Vec<PairedDevice> {
        [(SAM, "Sam"), (ALEX, "Alex")]
            .map(|(addr, name)| PairedDevice { addr, name: name.into() })
            .into()
    }

    fn in_session_with(connected: MacAddr6) -> Picker {
        let mut picker = Picker::new(true);
        picker.set_in_session(true);
        picker.set_connected(connected);
        assert!(picker.open());
        picker
    }

    fn cursor(picker: &Picker, phones: &[PairedDevice]) -> Option<PickerTarget> {
        match picker.state(phones, "", None) {
            UiState::Picker { cursor, .. } => cursor,
            _ => unreachable!(),
        }
    }

    fn knob(picker: &mut Picker, phones: &[PairedDevice], event: InputEvent) -> Option<PickerAction> {
        picker.on_input(phones, event, &mut Press::default())
    }

    /// Turns the knob until the cursor is on the target, then presses it.
    fn press(picker: &mut Picker, row: usize, button: Option<usize>) -> Option<PickerAction> {
        let target = PickerTarget { row, button };
        picker.cursor = None;
        knob(picker, &phones(), InputEvent::Turn(1));
        while cursor(picker, &phones()) != Some(target) {
            let before = cursor(picker, &phones());
            knob(picker, &phones(), InputEvent::Turn(1));
            assert_ne!(cursor(picker, &phones()), before, "no such target");
        }
        knob(picker, &phones(), InputEvent::Select)
    }

    #[test]
    fn shown_without_a_phone_and_over_a_session_once_opened() {
        let mut picker = Picker::default();
        assert!(picker.shown());
        assert!(!picker.open());

        picker.set_in_session(true);
        assert!(!picker.shown());
        assert!(picker.open());
        assert!(picker.shown());
    }

    #[test]
    fn choosing_another_phone_selects_it() {
        let mut picker = in_session_with(SAM);
        assert_eq!(press(&mut picker, 1, None), Some(PickerAction::Phone(PhoneRequest::Select(ALEX))));
        assert!(!picker.shown());
    }

    #[test]
    fn choosing_the_connected_phone_only_closes() {
        let mut picker = in_session_with(SAM);
        assert_eq!(press(&mut picker, 0, None), None);
        assert!(!picker.shown());
    }

    #[test]
    fn back_to_car_and_back_button_close() {
        let mut picker = in_session_with(SAM);
        assert_eq!(press(&mut picker, 2, None), Some(PickerAction::BackToCar));
        assert!(!picker.shown());

        assert!(picker.open());
        assert_eq!(knob(&mut picker, &phones(), InputEvent::Back), None);
        assert!(!picker.shown());
    }

    #[test]
    fn forget_takes_two_presses_on_the_same_phone() {
        let mut picker = in_session_with(SAM);
        let forget_alex = PickerAction::Phone(PhoneRequest::Forget {
            addr: ALEX,
            connected: false,
        });

        assert_eq!(press(&mut picker, 1, Some(0)), None);
        // Moving the knob away drops the question, so this is a first press again
        assert_eq!(press(&mut picker, 1, Some(0)), None);
        assert_eq!(knob(&mut picker, &phones(), InputEvent::Select), Some(forget_alex));
    }

    #[test]
    fn forgetting_the_connected_phone_says_so() {
        let mut picker = in_session_with(SAM);
        assert_eq!(press(&mut picker, 0, Some(1)), None);
        assert_eq!(
            knob(&mut picker, &phones(), InputEvent::Select),
            Some(PickerAction::Phone(PhoneRequest::Forget {
                addr: SAM,
                connected: true
            }))
        );
    }

    #[test]
    fn cursor_stays_on_its_phone_when_the_list_changes() {
        let mut picker = Picker::new(true);
        let mut phones = phones();
        // From nothing to Sam, to the button that forgets Sam, to Alex
        for _ in 0..3 {
            knob(&mut picker, &phones, InputEvent::Turn(1));
        }

        phones.remove(0);
        assert_eq!(cursor(&picker, &phones), Some(PickerTarget { row: 0, button: None }));
        assert_eq!(
            knob(&mut picker, &phones, InputEvent::Select),
            Some(PickerAction::Phone(PhoneRequest::Select(ALEX)))
        );

        phones.clear();
        assert_eq!(cursor(&picker, &phones), None);
        assert_eq!(knob(&mut picker, &phones, InputEvent::Select), None);
    }

    #[test]
    fn cursor_stays_on_forget_when_the_phone_gets_a_disconnect_button() {
        let mut picker = Picker::default();
        picker.set_in_session(true);
        picker.open();
        for _ in 0..2 {
            knob(&mut picker, &phones(), InputEvent::Turn(1));
        }
        assert_eq!(knob(&mut picker, &phones(), InputEvent::Select), None);

        picker.set_connected(SAM);
        assert_eq!(
            knob(&mut picker, &phones(), InputEvent::Select),
            Some(PickerAction::Phone(PhoneRequest::Forget {
                addr: SAM,
                connected: true
            }))
        );
    }

    #[test]
    fn tap_lands_on_the_row_drawn_there() {
        let mut picker = Picker::default();
        let UiState::Picker { rows, .. } = picker.state(&phones(), "", None) else {
            unreachable!()
        };
        // Find the second row with the lookup a tap goes through
        let y = (0..100)
            .map(|step| step as f32 / 100.0)
            .find(|y| picker_target_at(&rows, false, 0.2, *y).is_some_and(|target| target.row == 1))
            .unwrap();

        let mut press = Press::default();
        assert_eq!(picker.on_input(&phones(), InputEvent::Touch { x: 0.2, y }, &mut press), None);
        assert_eq!(
            picker.on_input(&phones(), InputEvent::Lift, &mut press),
            Some(PickerAction::Phone(PhoneRequest::Select(ALEX)))
        );
    }
}
