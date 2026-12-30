use crate::proxy_rpc::PickerItem;

/// What a finger can be on while one of the pairing screens is up.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PairingTarget {
    Cancel,
    /// Anywhere beside the cancel button.
    Screen,
}

/// What a finger can be on while a CatPlay screen is up.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PressTarget {
    Pairing(PairingTarget),
    Picker(PickerItem),
}

/// Follows a finger from where it went down to where it lifts.
///
/// A lift counts as a press only on the target the finger went down on. Sliding off it calls the press off.
pub struct Press<T> {
    /// What the finger went down on, while it is down. The inner `None` is a touch beside every target.
    origin: Option<Option<T>>,
    /// Whether the finger is on the target it went down on.
    over: bool,
}

impl<T> Default for Press<T> {
    fn default() -> Self {
        Self { origin: None, over: false }
    }
}

impl<T: Copy + PartialEq> Press<T> {
    /// Takes in where the finger is: the target under it, if any.
    pub fn touch(&mut self, under: Option<T>) {
        let origin = *self.origin.get_or_insert(under);
        self.over = origin == under;
    }

    /// Keeps a finger that is down now from pressing anything until it lifts.
    pub fn call_off(&mut self) {
        self.origin = self.origin.map(|_| None);
    }

    /// The target to draw as held down.
    pub fn held(&self) -> Option<T> {
        self.origin.flatten().filter(|_| self.over)
    }

    /// Ends the touch. Returns the target that was pressed, if there is one.
    pub fn lift(&mut self) -> Option<T> {
        let pressed = self.held();
        self.origin = None;
        pressed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifting_on_the_target_presses_it() {
        let mut press = Press::default();
        press.touch(Some(1));
        assert_eq!(press.held(), Some(1));
        assert_eq!(press.lift(), Some(1));
        assert_eq!(press.held(), None);
    }

    #[test]
    fn sliding_off_calls_the_press_off_and_sliding_back_restores_it() {
        let mut press = Press::default();
        press.touch(Some(1));
        press.touch(Some(2));
        assert_eq!(press.held(), None);
        press.touch(Some(1));
        assert_eq!(press.held(), Some(1));
        press.touch(None);
        assert_eq!(press.lift(), None);
    }

    #[test]
    fn a_called_off_touch_presses_nothing_and_the_next_one_does() {
        let mut press = Press::default();
        press.touch(Some(1));
        press.call_off();
        assert_eq!(press.held(), None);
        press.touch(Some(1));
        assert_eq!(press.lift(), None);

        press.call_off();
        press.touch(Some(1));
        assert_eq!(press.lift(), Some(1));
    }

    #[test]
    fn sliding_onto_a_target_does_not_press_it() {
        let mut press = Press::default();
        press.touch(None);
        press.touch(Some(1));
        assert_eq!(press.held(), None);
        assert_eq!(press.lift(), None);
    }
}
