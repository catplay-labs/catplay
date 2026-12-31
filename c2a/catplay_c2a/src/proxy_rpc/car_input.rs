use std::collections::HashMap;

use catplay_carplay::msg::HidDevice;
use hidreport::{
    Field, FieldAttributes, ParserError, Report, ReportDescriptor, VariableField,
    hid::{GlobalItem, Item, ItemType, LocalItem, MainDataItem, MainItem, ReportDescriptorItems},
};
use log::warn;

/// Something the driver did on the car's touchscreen, knob or buttons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    /// A finger is on the screen at this position. Both axes run from 0.0 (left, top) to 1.0 (right, bottom).
    Touch { x: f32, y: f32 },
    /// The finger left the screen.
    Lift,
    /// The knob was turned by this many steps. The sign is the one the car reports.
    Turn(i32),
    /// The knob or select button was pressed.
    Select,
    /// The back button was pressed.
    Back,
}

const PAGE_GENERIC_DESKTOP: u16 = 0x01;
const PAGE_BUTTON: u16 = 0x09;
const PAGE_CONSUMER: u16 = 0x0c;
const PAGE_DIGITIZER: u16 = 0x0d;

const USAGE_X: u16 = 0x30;
const USAGE_Y: u16 = 0x31;
const USAGE_DIAL: u16 = 0x37;
const USAGE_WHEEL: u16 = 0x38;
const USAGE_BUTTON_PRIMARY: u16 = 0x01;
const USAGE_AC_BACK: u16 = 0x224;
const USAGE_TOUCH_SCREEN: u16 = 0x04;
const USAGE_TOUCH: u16 = 0x33;
const USAGE_TIP_SWITCH: u16 = 0x42;

/// Bound on what the parser stores for one descriptor, counted in fields, collections and usages.
const MAX_DESCRIPTOR_ENTRIES: usize = 1 << 15;
/// Bound on the size of all reports of one descriptor together.
const MAX_REPORT_BITS: usize = 8 * 64 * 1024;

/// Reads the HID reports of the car's input devices without a phone to interpret them.
///
/// The car describes each device with a HID report descriptor in its info message. Only the controls
/// needed to drive the CatPlay screens are understood: a touch position, a knob and its buttons.
pub struct CarInput {
    devices: HashMap<String, Device>,
    can_press: bool,
}

struct Device {
    descriptor: ReportDescriptor,
    /// Where the finger was last seen, while it is down.
    touch: Option<(f32, f32)>,
    select: bool,
    back: bool,
}

/// Values of the understood controls in one report.
#[derive(Default)]
struct Controls {
    contact: Option<bool>,
    x: Option<f32>,
    y: Option<f32>,
    turn: i32,
    select: Option<bool>,
    back: Option<bool>,
}

impl CarInput {
    pub fn new(devices: &[HidDevice]) -> Self {
        let devices: HashMap<String, Device> = devices
            .iter()
            .filter_map(|device| match parse_descriptor(device.hid_descriptor.as_ref()) {
                Ok(descriptor) => Some((
                    device.uuid.clone(),
                    Device {
                        descriptor,
                        touch: None,
                        select: false,
                        back: false,
                    },
                )),
                Err(err) => {
                    warn!(
                        "Ignoring car input device {:?}, its HID descriptor cannot be used: {err}",
                        device.name
                    );
                    None
                }
            })
            .collect();

        let can_press = devices.values().any(Device::can_press);
        Self { devices, can_press }
    }

    /// Whether the car has a control that presses what is on screen: a touchscreen, or a knob or button that selects.
    pub fn can_press(&self) -> bool {
        self.can_press
    }

    /// Returns what the driver did, given a report from the device with this uuid.
    ///
    /// Returns `None` for a report that is not understood:
    /// - one from an unknown device
    /// - one that is empty, shorter than its descriptor says, or has a report ID the descriptor lacks
    /// - one without a control for touchscreen contact, turning, select or back
    pub fn decode(&mut self, uuid: &str, report: &[u8]) -> Option<Vec<InputEvent>> {
        self.devices.get_mut(uuid)?.decode(report)
    }
}

impl Device {
    fn can_press(&self) -> bool {
        self.descriptor.input_reports().iter().any(|report| {
            // Reading a report with nothing held shows which controls the device has
            let mut bytes = vec![0; report.size_in_bytes()];
            if let (Some(id), Some(first)) = (report.report_id(), bytes.first_mut()) {
                *first = u8::from(id);
            }
            self.read_controls(&bytes)
                .is_some_and(|controls| controls.contact.is_some() || controls.select.is_some())
        })
    }

    fn decode(&mut self, bytes: &[u8]) -> Option<Vec<InputEvent>> {
        let controls = self.read_controls(bytes)?;
        let mut events = Vec::new();

        // Axes without a touchscreen contact control are the tilt of a knob or a position on a touchpad
        if let Some(contact) = controls.contact {
            let position = controls.x.zip(controls.y);
            if contact {
                self.touch = position.or(self.touch);
                if let Some((x, y)) = self.touch {
                    events.push(InputEvent::Touch { x, y });
                }
            } else if self.touch.take().is_some() {
                // Some cars report the origin once the finger is up, so a lift carries no position
                events.push(InputEvent::Lift);
            }
        }

        if controls.turn != 0 {
            events.push(InputEvent::Turn(controls.turn));
        }

        if let Some(select) = controls.select {
            if select && !self.select {
                events.push(InputEvent::Select);
            }
            self.select = select;
        }

        if let Some(back) = controls.back {
            if back && !self.back {
                events.push(InputEvent::Back);
            }
            self.back = back;
        }

        Some(events)
    }

    fn read_controls(&self, bytes: &[u8]) -> Option<Controls> {
        if bytes.is_empty() {
            return None;
        }
        let report = self.descriptor.find_input_report(bytes)?;
        if bytes.len() < report.size_in_bytes() {
            return None;
        }

        let mut controls = Controls::default();
        // A position alone does nothing here, so it does not make a report understood
        let mut understood = false;
        let variables = report.fields().iter().filter_map(|field| match field {
            Field::Variable(variable) => Some(variable),
            Field::Array(_) | Field::Constant(_) => None,
        });

        for field in variables {
            // The parser panics on reading a field wider than its value type
            if field.bits.len() > u32::BITS as usize {
                continue;
            }
            let Ok(value) = field.extract(bytes) else {
                continue;
            };
            let value = i32::from(value);
            let usage = (u16::from(field.usage.usage_page), u16::from(field.usage.usage_id));

            // A multi-touch screen repeats the finger controls, the first finger is enough
            match usage {
                // A touchpad has the same controls, but its positions are not positions on the screen
                (PAGE_DIGITIZER, USAGE_TIP_SWITCH | USAGE_TOUCH) if is_on_touch_screen(field) => {
                    controls.contact.get_or_insert(value != 0);
                    understood = true;
                }
                (PAGE_GENERIC_DESKTOP, USAGE_X) if field.is_absolute() => {
                    controls.x.get_or_insert(normalize(field, value));
                }
                (PAGE_GENERIC_DESKTOP, USAGE_Y) if field.is_absolute() => {
                    controls.y.get_or_insert(normalize(field, value));
                }
                (PAGE_GENERIC_DESKTOP, USAGE_DIAL | USAGE_WHEEL) if field.is_relative() => {
                    controls.turn = controls.turn.saturating_add(value);
                    understood = true;
                }
                (PAGE_BUTTON, USAGE_BUTTON_PRIMARY) => {
                    controls.select = Some(value != 0);
                    understood = true;
                }
                (PAGE_CONSUMER, USAGE_AC_BACK) => {
                    controls.back = Some(value != 0);
                    understood = true;
                }
                _ => {}
            }
        }

        understood.then_some(controls)
    }
}

#[derive(thiserror::Error, Debug)]
enum DescriptorError {
    #[error(transparent)]
    Parse(#[from] ParserError),
    #[error("a usage has no usage page")]
    MissingUsagePage,
    #[error("more than {MAX_DESCRIPTOR_ENTRIES} fields and usages, or more than {MAX_REPORT_BITS} bits of reports")]
    TooLarge,
}

/// The parser state that decides what a main item makes it store. Push and Pop save and restore all of it.
#[derive(Clone, Copy, Default)]
struct ParserState {
    has_usage_page: bool,
    report_size: usize,
    report_count: usize,
    usages: PendingUsages,
}

/// The usages given for the next main item.
#[derive(Clone, Copy, Default)]
struct PendingUsages {
    listed: usize,
    /// Whether a listed usage leaves its page to the Usage Page item.
    needs_usage_page: bool,
    minimum: Option<u32>,
    maximum: Option<u32>,
}

impl ParserState {
    fn count_usages(&self) -> Result<usize, DescriptorError> {
        if let Some(minimum) = self.usages.minimum {
            // The parser reports a range without a maximum by itself
            let maximum = self.usages.maximum.unwrap_or(minimum);
            return Ok((maximum.saturating_sub(minimum) as usize).saturating_add(1));
        }
        if self.usages.needs_usage_page && !self.has_usage_page {
            return Err(DescriptorError::MissingUsagePage);
        }
        Ok(self.usages.listed)
    }
}

fn parse_descriptor(bytes: &[u8]) -> Result<ReportDescriptor, DescriptorError> {
    check_descriptor(bytes)?;
    Ok(ReportDescriptor::try_from(bytes)?)
}

/// Rejects a descriptor that would make `ReportDescriptor` panic or run out of memory.
///
/// It panics on a usage without a usage page. It stores every field of a report separately, each with a copy of
/// the collections around it, and every usage of a range.
fn check_descriptor(bytes: &[u8]) -> Result<(), DescriptorError> {
    let mut state = ParserState::default();
    let mut saved_states = Vec::new();
    // Entries of each open collection: itself and its usages
    let mut collections: Vec<usize> = Vec::new();
    let mut entries: usize = 0;
    let mut bits: usize = 0;

    for item in ReportDescriptorItems::try_from(bytes)?.iter() {
        let data_item = match item.item().item_type() {
            ItemType::Main(MainItem::Input(item)) => Some((item.is_constant(), item.is_variable())),
            ItemType::Main(MainItem::Output(item)) => Some((item.is_constant(), item.is_variable())),
            ItemType::Main(MainItem::Feature(item)) => Some((item.is_constant(), item.is_variable())),
            ItemType::Main(MainItem::Collection(_)) => {
                let collection = state.count_usages()?.saturating_add(1);
                entries = entries.saturating_add(collection);
                collections.push(collection);
                state.usages = PendingUsages::default();
                None
            }
            ItemType::Main(MainItem::EndCollection) => {
                collections.pop();
                state.usages = PendingUsages::default();
                None
            }
            ItemType::Global(item) => {
                match item {
                    GlobalItem::UsagePage(_) => state.has_usage_page = true,
                    GlobalItem::ReportSize(size) => state.report_size = size.into(),
                    GlobalItem::ReportCount(count) => state.report_count = count.into(),
                    GlobalItem::Push => {
                        entries = entries.saturating_add(state.usages.listed);
                        saved_states.push(state);
                    }
                    // The parser reports a Pop without a Push by itself
                    GlobalItem::Pop => state = saved_states.pop().unwrap_or(state),
                    _ => {}
                }
                None
            }
            ItemType::Local(item) => {
                match item {
                    LocalItem::Usage(..) => state.usages.listed += 1,
                    LocalItem::UsageId(_) => {
                        state.usages.listed += 1;
                        state.usages.needs_usage_page = true;
                    }
                    LocalItem::UsageMinimum(minimum) => state.usages.minimum = Some(minimum.into()),
                    LocalItem::UsageMaximum(maximum) => state.usages.maximum = Some(maximum.into()),
                    _ => {}
                }
                None
            }
            ItemType::Long | ItemType::Reserved => None,
        };

        if let Some((is_constant, is_variable)) = data_item {
            let item_bits = state.report_size.saturating_mul(state.report_count);
            bits = bits.saturating_add(item_bits);

            // The parser does not look at the usages of padding and of empty items
            if !is_constant && item_bits != 0 {
                let fields = if is_variable { state.report_count } else { 1 };
                let field_entries = collections.iter().sum::<usize>().saturating_add(1);
                entries = entries
                    .saturating_add(state.count_usages()?)
                    .saturating_add(fields.saturating_mul(field_entries));
            }
            state.usages = PendingUsages::default();
        }

        if entries > MAX_DESCRIPTOR_ENTRIES || bits > MAX_REPORT_BITS {
            return Err(DescriptorError::TooLarge);
        }
    }

    Ok(())
}

fn is_on_touch_screen(field: &VariableField) -> bool {
    field
        .collections
        .iter()
        .flat_map(|collection| collection.usages())
        .any(|usage| (u16::from(usage.usage_page), u16::from(usage.usage_id)) == (PAGE_DIGITIZER, USAGE_TOUCH_SCREEN))
}

/// Maps a value from the field's logical range to 0.0..=1.0.
fn normalize(field: &VariableField, value: i32) -> f32 {
    let min = i32::from(field.logical_minimum) as f32;
    let max = i32::from(field.logical_maximum) as f32;
    if max <= min {
        return 0.0;
    }

    ((value as f32 - min) / (max - min)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use catplay_carplay::msg::InfoMessageResponse;
    use catplay_hid::{KnobReport, TouchScreenSingleReport, TouchpadButtonsReport};
    use catplay_plist::PlistSerializable;

    use super::*;

    fn device(uuid: &str, descriptor: &[u8]) -> HidDevice {
        HidDevice {
            uuid: uuid.into(),
            hid_descriptor: descriptor.to_vec().into(),
            ..Default::default()
        }
    }

    #[test]
    fn touch_is_followed_until_the_finger_lifts() {
        let mut input = CarInput::new(&[device("touch", &TouchScreenSingleReport::descriptor(800, 480))]);
        let report = |touch, x, y| TouchScreenSingleReport::new(touch, x, y).to_bytes();

        assert_eq!(
            input.decode("touch", &report(true, 200, 360)),
            Some(vec![InputEvent::Touch { x: 0.25, y: 0.75 }])
        );
        assert_eq!(
            input.decode("touch", &report(true, 600, 120)),
            Some(vec![InputEvent::Touch { x: 0.75, y: 0.25 }])
        );
        assert_eq!(input.decode("touch", &report(false, 0, 0)), Some(vec![InputEvent::Lift]));
        assert_eq!(input.decode("touch", &report(false, 0, 0)), Some(vec![]));
    }

    #[test]
    fn knob_turns_and_presses_once_per_press() {
        let mut input = CarInput::new(&[device("knob", &KnobReport::descriptor())]);
        let report = |button, back, wheel| KnobReport::new(button, false, back, 0, 0, wheel).to_bytes();

        assert_eq!(input.decode("knob", &report(false, false, -2)), Some(vec![InputEvent::Turn(-2)]));
        assert_eq!(input.decode("knob", &report(true, false, 0)), Some(vec![InputEvent::Select]));
        assert_eq!(input.decode("knob", &report(true, false, 0)), Some(vec![]));
        assert_eq!(
            input.decode("knob", &report(false, true, 1)),
            Some(vec![InputEvent::Turn(1), InputEvent::Back])
        );
        assert_eq!(input.decode("knob", &report(true, false, 0)), Some(vec![InputEvent::Select]));
        assert_eq!(input.decode("knob", &report(false, true, 0)), Some(vec![InputEvent::Back]));
    }

    #[test]
    fn knob_tilt_is_not_a_touch() {
        let mut input = CarInput::new(&[device("knob", &KnobReport::descriptor())]);

        assert_eq!(
            input.decode("knob", &KnobReport::new(false, false, false, 100, 100, 0).to_bytes()),
            Some(vec![])
        );
        assert_eq!(
            input.decode("knob", &KnobReport::new(false, false, false, 0, 0, 0).to_bytes()),
            Some(vec![])
        );
    }

    #[test]
    fn buttons_without_a_knob_select() {
        let mut input = CarInput::new(&[device("buttons", &TouchpadButtonsReport::descriptor())]);

        assert_eq!(
            input.decode("buttons", &TouchpadButtonsReport::new(true, false, false).to_bytes()),
            Some(vec![InputEvent::Select])
        );
    }

    #[test]
    fn a_touchscreen_a_knob_or_a_button_can_press() {
        let can_press = |descriptor: &[u8]| CarInput::new(&[device("only", descriptor)]).can_press();

        assert!(can_press(&TouchScreenSingleReport::descriptor(800, 480)));
        assert!(can_press(&KnobReport::descriptor()));
        assert!(can_press(&TouchpadButtonsReport::descriptor()));
        // One media key, a usage that is not read here
        assert!(!can_press(&[
            0x05, 0x0c, 0x09, 0xcd, 0x15, 0x00, 0x25, 0x01, 0x75, 0x01, 0x95, 0x01, 0x81, 0x02
        ]));
        assert!(!CarInput::new(&[]).can_press());
    }

    #[test]
    fn ignores_unknown_devices_and_short_reports() {
        let mut input = CarInput::new(&[device("touch", &TouchScreenSingleReport::descriptor(800, 480))]);

        assert_eq!(input.decode("other", &[1, 2, 3, 4, 5]), None);
        assert_eq!(input.decode("touch", &[1]), None);
        assert_eq!(input.decode("touch", &[]), None);
    }

    #[test]
    fn ignores_devices_whose_descriptor_the_parser_cannot_take() {
        let huge_count = [0x05, 0x01, 0x09, 0x38, 0x75, 0x08, 0x97, 0xff, 0xff, 0xff, 0x0f, 0x81, 0x06];
        let huge_range = [
            0x05, 0x01, 0x1b, 0, 0, 0, 0, 0x2b, 0xff, 0xff, 0xff, 0xff, 0x75, 0x08, 0x95, 0x01, 0x81, 0x00,
        ];
        // A page set between Push and Pop is gone after them
        let page_popped = [0xa4, 0x05, 0x01, 0xb4, 0x09, 0x30, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02];
        let many_items = [
            &[0x05, 0x01, 0x09, 0x38, 0x75, 0x01, 0x96, 0xff, 0x0f][..],
            &[0x09, 0x38, 0x81, 0x06].repeat(64),
        ]
        .concat();
        // Each of the fields holds a copy of the collection and its 4096 usages
        let wide_collection = [
            0x05, 0x01, 0x19, 0x00, 0x2a, 0xff, 0x0f, 0xa1, 0x01, 0x09, 0x38, 0x75, 0x01, 0x96, 0xff, 0x0f, 0x81, 0x06, 0xc0,
        ];
        let descriptors: [&[u8]; 7] = [
            &[0x09, 0x01, 0xa1, 0x01, 0xc0],
            &[0x09, 0x30, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02],
            &page_popped,
            &huge_count,
            &huge_range,
            &many_items,
            &wide_collection,
        ];

        for descriptor in descriptors {
            let input = CarInput::new(&[device("odd", descriptor)]);
            assert!(input.devices.is_empty(), "{descriptor:x?}");
        }
    }

    #[test]
    fn a_field_too_wide_to_read_does_not_hide_the_wheel() {
        let wide_field = [0x06, 0x00, 0xff, 0x09, 0x01, 0x75, 0x40, 0x95, 0x01, 0x81, 0x02];
        let wheel = [0x05, 0x01, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06];
        let mut input = CarInput::new(&[device("knob", &[&wide_field[..], &wheel].concat())]);

        assert_eq!(input.decode("knob", &[0, 0, 0, 0, 0, 0, 0, 0, 3]), Some(vec![InputEvent::Turn(3)]));
    }

    #[test]
    fn turns_of_two_wheels_do_not_overflow() {
        let descriptor = [
            0x05, 0x01, 0x09, 0x38, 0x17, 0, 0, 0, 0x80, 0x27, 0xff, 0xff, 0xff, 0x7f, 0x75, 0x20, 0x95, 0x02, 0x81, 0x06,
        ];
        let mut input = CarInput::new(&[device("wheels", &descriptor)]);

        assert_eq!(
            input.decode("wheels", &[0xff, 0xff, 0xff, 0x7f, 0xff, 0xff, 0xff, 0x7f]),
            Some(vec![InputEvent::Turn(i32::MAX)])
        );
    }

    #[test]
    fn a_usage_page_given_after_the_usage_counts() {
        let descriptor = [0x09, 0x38, 0x05, 0x01, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08, 0x95, 0x01, 0x81, 0x06];
        let mut input = CarInput::new(&[device("wheel", &descriptor)]);

        assert_eq!(input.decode("wheel", &[2]), Some(vec![InputEvent::Turn(2)]));
    }

    #[test]
    fn reads_the_knob_of_a_real_car_and_leaves_its_touchpad_alone() {
        let info = InfoMessageResponse::pdecode(include_bytes!(
            "../../../../carplay/catplay_carplay/tests/fixtures/audi-mib2-info.bplist"
        ))
        .unwrap();
        let uuid = |name: &str| {
            let device = info.hid_devices.iter().find(|device| device.name == name);
            device.unwrap().uuid.clone()
        };
        let (knob, trackpad) = (uuid("Eso_Knob"), uuid("Eso_TrackPad"));
        let mut input = CarInput::new(&info.hid_devices);
        assert!(input.can_press());

        assert_eq!(input.decode(&knob, &[0x00, 0, 0, 0xff]), Some(vec![InputEvent::Turn(-1)]));
        assert_eq!(input.decode(&knob, &[0x01, 0, 0, 0]), Some(vec![InputEvent::Select]));
        assert_eq!(input.decode(&knob, &[0x04, 0, 0, 0]), Some(vec![InputEvent::Back]));

        let touch = |down: u8| [down, 0x00, 0x02, 0x00, 0x02, 0, 0, 0, 0, 0, 0];
        assert_eq!(input.decode(&trackpad, &touch(1)), None);
        assert_eq!(input.decode(&trackpad, &touch(0)), None);
    }
}
