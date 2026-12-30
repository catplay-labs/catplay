use catplay_fb::{Anchor, AssetType, RenderOp, TextAlign, UiRect, Unit};
use std::fmt::{Display, Formatter};

const ASSET_LOGO: &[u8] = include_bytes!("../../assets/logo.jpg");
const ASSET_FONT: &[u8] = include_bytes!("../../assets/Exo2-Light.otf");
const CACHE_VERSION: &str = "ui-v2";

const ASSET_OPS: [RenderOp; 2] = [
    RenderOp::LoadAssetConst {
        id: "logo",
        buf: ASSET_LOGO,
        asset_type: AssetType::Image,
    },
    RenderOp::LoadAssetConst {
        id: "font",
        buf: ASSET_FONT,
        asset_type: AssetType::Font,
    },
];

#[cfg(not(debug_assertions))]
const BG_COLOR: u32 = 0x000055FF;
#[cfg(debug_assertions)]
const BG_COLOR: u32 = 0xFF0000FF;

const PICKER_BG_ROW: u32 = 0x1C1C8CFF;
const PICKER_BG_BUTTON: u32 = 0x34349EFF;
const PICKER_BG_CURSOR: u32 = 0x3F6FFFFF;
const PICKER_NOTE_COLOR: u32 = 0xB8C4FFFF;
const PICKER_MUTED_COLOR: u32 = 0x6C74C8FF;

// Picker geometry, as fractions of the screen. Drawing and tap lookup both go by these.
const PICKER_LEFT: f32 = 0.06;
const PICKER_WIDTH: f32 = 0.88;
const PICKER_TOP: f32 = 0.27;
const PICKER_HEIGHT: f32 = 0.61;
const PICKER_ROW_PITCH_MAX: f32 = 0.175;
/// Part of a row's pitch that is drawn, the rest is the gap to the next row.
const PICKER_ROW_FILL: f32 = 0.86;
const PICKER_TEXT_INSET: f32 = 0.025;
const PICKER_TITLE_TOP: f32 = 0.07;
const PICKER_TITLE_HEIGHT: f32 = 0.13;
// The back button sits beside the title, apart from the list
const PICKER_BACK_TOP: f32 = 0.075;
const PICKER_BACK_WIDTH: f32 = 0.25;
const PICKER_BACK_HEIGHT: f32 = 0.12;

const PICKER_BUTTON_WIDTH: f32 = 0.15;
const PICKER_BUTTON_GAP: f32 = 0.012;
/// Room for the note at the end of a row's text, enough for "Connected" and "Connecting".
const PICKER_NOTE_WIDTH: f32 = PICKER_BUTTON_WIDTH;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UiState {
    Hidden,
    WaitingForConnection,
    Connecting {
        device: String,
        ticks: usize,
    },
    Pairing {
        device: String,
        pin: String,
        /// Whether a finger holds the cancel button down.
        cancel_held: bool,
    },
    /// The pairing code was accepted here, and the rest of the setup happens on the phone.
    PairingAccepted {
        device: String,
    },
    /// A list to choose from.
    ///
    /// `cursor` is the row or button drawn highlighted: what a finger holds down, or else what the knob rests on.
    Picker {
        rows: Vec<PickerRow>,
        /// Label of the button that leaves the picker for the car's UI, if there is one.
        back: Option<String>,
        cursor: Option<PickerTarget>,
        /// One line shown under the list.
        hint: String,
    },
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PickerRow {
    pub label: String,
    /// Short remark shown after the label, such as "Connected". Empty for none.
    pub note: String,
    /// Labels of the buttons at the end of the row, left to right.
    pub buttons: Vec<String>,
}

/// Something in the picker that can be chosen: a row, or one of the buttons in it.
///
/// The back button counts as the row after the last one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PickerTarget {
    pub row: usize,
    pub button: Option<usize>,
}

fn picker_row_pitch(rows: usize) -> f32 {
    (PICKER_HEIGHT / rows.max(1) as f32).min(PICKER_ROW_PITCH_MAX)
}

/// Left edge of a button in a row with `buttons` buttons. They sit at the end of the row.
fn picker_button_left(buttons: usize, index: usize) -> f32 {
    let after = (buttons - index) as f32;
    PICKER_LEFT + PICKER_WIDTH - after * (PICKER_BUTTON_WIDTH + PICKER_BUTTON_GAP)
}

/// Whether a tap lands on the button beside the title: the picker's back button, or Cancel on the pairing prompt.
pub fn on_title_button(x: f32, y: f32) -> bool {
    (PICKER_LEFT..=PICKER_LEFT + PICKER_BACK_WIDTH).contains(&x) && (PICKER_BACK_TOP..=PICKER_BACK_TOP + PICKER_BACK_HEIGHT).contains(&y)
}

/// Returns what lies at a position given as fractions of the screen. `back` tells whether there is a back button.
pub fn picker_target_at(rows: &[PickerRow], back: bool, x: f32, y: f32) -> Option<PickerTarget> {
    if back && on_title_button(x, y) {
        return Some(PickerTarget {
            row: rows.len(),
            button: None,
        });
    }

    if !(PICKER_LEFT..=PICKER_LEFT + PICKER_WIDTH).contains(&x) || y < PICKER_TOP {
        return None;
    }

    let row = ((y - PICKER_TOP) / picker_row_pitch(rows.len())) as usize;
    let buttons = rows.get(row)?.buttons.len();
    let button = (0..buttons).find(|index| {
        let left = picker_button_left(buttons, *index);
        (left..=left + PICKER_BUTTON_WIDTH).contains(&x)
    });
    Some(PickerTarget { row, button })
}

/// Point size of text as tall as the screen. Text sizes are fractions of it, a fixed size does not fit a small screen.
///
/// The boxes text is drawn in follow the width. They fit it on screens of 5:3 and wider, so on a narrower one the
/// width limits the size.
fn full_height_pt(width: i32, height: i32, dpi: f32) -> f32 {
    (height as f32).min(width as f32 * 3.0 / 5.0) * 72.0 / dpi
}

/// A rect given in fractions of the screen.
fn screen_rect(x: f32, y: f32, w: f32, h: f32) -> UiRect {
    UiRect {
        x: Unit::Percent(x),
        y: Unit::Percent(y),
        w: Unit::Percent(w),
        h: Unit::Percent(h),
        anchor: Anchor::TopLeft,
    }
}

fn screen_text(text: String, rect: UiRect, align: TextAlign, font_size_pt: f32, color: u32) -> RenderOp {
    RenderOp::DrawText {
        text,
        rect,
        align,
        font_id: "font".into(),
        font_size_pt,
        color,
    }
}

/// The button beside the title.
fn title_button(label: &str, highlighted: bool, screen_pt: f32) -> [RenderOp; 2] {
    let rect = screen_rect(PICKER_LEFT, PICKER_BACK_TOP, PICKER_BACK_WIDTH, PICKER_BACK_HEIGHT);
    [
        RenderOp::FillRect {
            rect,
            rgba: if highlighted { PICKER_BG_CURSOR } else { PICKER_BG_ROW },
        },
        screen_text(label.into(), rect, TextAlign::Center, 0.045 * screen_pt, 0xFFFFFFFF),
    ]
}

/// The logo and name at the top of the picker and the pairing screens.
fn title_badge(screen_pt: f32) -> RenderOp {
    RenderOp::DrawBadge {
        asset_id: "logo".into(),
        text: "CatPlay".into(),
        rect: screen_rect(PICKER_LEFT, PICKER_TITLE_TOP, PICKER_WIDTH, PICKER_TITLE_HEIGHT),
        font_id: "font".into(),
        font_size_pt: 0.085 * screen_pt,
        color: 0xFFFFFFFF,
    }
}

/// The pairing prompt: whose request it is, the code to compare with the phone, and how to accept.
fn pairing_ops(device: &str, pin: &str, cancel_held: bool, screen_pt: f32) -> Vec<RenderOp> {
    let line = |text: String, top: f32, size: f32, color: u32| {
        let rect = screen_rect(PICKER_LEFT, top, PICKER_WIDTH, size * 1.4);
        screen_text(text, rect, TextAlign::Center, size * screen_pt, color)
    };
    let [cancel_fill, cancel_label] = title_button("Cancel", cancel_held, screen_pt);

    vec![
        RenderOp::SetBackground { rgba: BG_COLOR },
        title_badge(screen_pt),
        line(format!("Pair with {device}?"), 0.30, 0.075, 0xFFFFFFFF),
        line(pin.into(), 0.44, 0.2, 0xFFFFFFFF),
        line("Press any key to pair".into(), 0.78, 0.05, PICKER_NOTE_COLOR),
        cancel_fill,
        cancel_label,
        RenderOp::ReleaseAsset { id: "logo".into() },
        RenderOp::ReleaseFont { id: "font".into() },
    ]
}

fn pairing_accepted_ops(device: &str, screen_pt: f32) -> Vec<RenderOp> {
    let line = |text: String, top: f32, size: f32, color: u32| {
        let rect = screen_rect(PICKER_LEFT, top, PICKER_WIDTH, size * 1.4);
        screen_text(text, rect, TextAlign::Center, size * screen_pt, color)
    };

    vec![
        RenderOp::SetBackground { rgba: BG_COLOR },
        title_badge(screen_pt),
        line("Pairing code accepted".into(), 0.40, 0.075, 0xFFFFFFFF),
        line(format!("Continue setup on {device}"), 0.56, 0.05, PICKER_NOTE_COLOR),
        line("Press any key to close".into(), 0.78, 0.05, PICKER_NOTE_COLOR),
        RenderOp::ReleaseAsset { id: "logo".into() },
        RenderOp::ReleaseFont { id: "font".into() },
    ]
}

fn picker_ops(rows: &[PickerRow], back: Option<&str>, cursor: Option<PickerTarget>, hint: &str, screen_pt: f32) -> Vec<RenderOp> {
    let pitch = picker_row_pitch(rows.len());
    let row_height = pitch * PICKER_ROW_FILL;
    let pt = |fraction: f32| fraction * screen_pt;
    let text = |text: String, rect: UiRect, align: TextAlign, size: f32, color: u32| screen_text(text, rect, align, pt(size), color);
    let rect = screen_rect;

    let mut ops = vec![RenderOp::SetBackground { rgba: BG_COLOR }, title_badge(screen_pt)];

    if let Some(back) = back {
        let on_back = cursor
            == Some(PickerTarget {
                row: rows.len(),
                button: None,
            });
        ops.extend(title_button(back, on_back, screen_pt));
    }

    if rows.is_empty() {
        let size = 0.05;
        let top = PICKER_TOP + (PICKER_HEIGHT - size * 1.4) / 2.0;
        ops.push(text(
            "No paired devices".into(),
            rect(PICKER_LEFT, top, PICKER_WIDTH, size * 1.4),
            TextAlign::Center,
            size,
            PICKER_MUTED_COLOR,
        ));
    }

    for (index, row) in rows.iter().enumerate() {
        let top = PICKER_TOP + index as f32 * pitch;
        let on_row = |button: Option<usize>| cursor == Some(PickerTarget { row: index, button });
        let buttons = row.buttons.len();
        let text_left = PICKER_LEFT + PICKER_TEXT_INSET;
        let text_right = match buttons {
            0 => PICKER_LEFT + PICKER_WIDTH,
            _ => picker_button_left(buttons, 0),
        } - PICKER_TEXT_INSET;
        let text_rect = rect(text_left, top, text_right - text_left, row_height);
        let label_right = match row.note.is_empty() {
            true => text_right,
            false => text_right - PICKER_NOTE_WIDTH,
        };
        let label_rect = rect(text_left, top, label_right - text_left, row_height);

        ops.push(RenderOp::FillRect {
            rect: rect(PICKER_LEFT, top, PICKER_WIDTH, row_height),
            rgba: if on_row(None) { PICKER_BG_CURSOR } else { PICKER_BG_ROW },
        });
        ops.push(text(row.label.clone(), label_rect, TextAlign::Left, pitch * 0.4, 0xFFFFFFFF));
        ops.push(text(row.note.clone(), text_rect, TextAlign::Right, pitch * 0.28, PICKER_NOTE_COLOR));

        for (button, name) in row.buttons.iter().enumerate() {
            // Inset from the row's edges so it reads as a button on the row
            let inset = row_height * 0.16;
            let button_rect = rect(
                picker_button_left(buttons, button),
                top + inset,
                PICKER_BUTTON_WIDTH,
                row_height - 2.0 * inset,
            );
            ops.push(RenderOp::FillRect {
                rect: button_rect,
                rgba: if on_row(Some(button)) { PICKER_BG_CURSOR } else { PICKER_BG_BUTTON },
            });
            ops.push(text(name.clone(), button_rect, TextAlign::Center, pitch * 0.28, 0xFFFFFFFF));
        }
    }

    let list_bottom = PICKER_TOP + PICKER_HEIGHT;
    ops.push(text(
        hint.into(),
        rect(0.0, list_bottom, 1.0, 1.0 - list_bottom),
        TextAlign::Center,
        0.042,
        PICKER_NOTE_COLOR,
    ));

    ops.push(RenderOp::ReleaseAsset { id: "logo".into() });
    ops.push(RenderOp::ReleaseFont { id: "font".into() });
    ops
}

impl UiState {
    /// Name of the file the encoded frame of this screen is cached in. `None` for a screen that is not cached.
    pub fn cache_file_name(&self) -> Option<String> {
        match self {
            UiState::WaitingForConnection => Some("catplay_welcome.h264".to_string()),
            // What the picker looks like at every start, until the driver touches it or a phone is on its way
            UiState::Picker { rows, cursor: None, .. } if rows.iter().all(|row| row.note.is_empty()) => {
                Some("catplay_picker.h264".to_string())
            }
            _ => None,
        }
    }

    pub fn cache_hash(&self) -> String {
        format!("{CACHE_VERSION}:{self}")
    }

    /// Returns the drawing steps for a screen of this many pixels.
    pub fn as_ops(&self, width: i32, height: i32, dpi: f32) -> Vec<RenderOp> {
        let screen_pt = full_height_pt(width, height, dpi);
        let mut ops = ASSET_OPS.to_vec();
        ops.extend_from_slice(&match self {
            UiState::Hidden => vec![],
            UiState::WaitingForConnection => vec![
                RenderOp::SetBackground { rgba: BG_COLOR },
                RenderOp::BlitAsset {
                    id: "logo".into(),
                    rect: UiRect {
                        x: Unit::Percent(0.5),
                        y: Unit::Percent(0.5),
                        w: Unit::Dp(300.0),
                        h: Unit::Dp(300.0),
                        anchor: Anchor::Center,
                    },
                },
                RenderOp::DrawText {
                    text: format!("Waiting for connection..."),
                    rect: UiRect {
                        x: Unit::Percent(0.5),
                        y: Unit::Percent(0.8),
                        w: Unit::Dp(700.0),
                        h: Unit::Dp(0.0),
                        anchor: Anchor::BaselineCenter,
                    },
                    align: TextAlign::Center,
                    font_id: "font".into(),
                    font_size_pt: 30.0,
                    color: 0xFFFFFFFF,
                },
                RenderOp::ReleaseAsset { id: "logo".into() },
                RenderOp::ReleaseFont { id: "font".into() },
            ],

            UiState::Connecting { device, ticks } => vec![
                RenderOp::SetBackground { rgba: BG_COLOR },
                RenderOp::BlitAsset {
                    id: "logo".into(),
                    rect: UiRect {
                        x: Unit::Percent(0.5),
                        y: Unit::Percent(0.5),
                        w: Unit::Dp(300.0),
                        h: Unit::Dp(300.0),
                        anchor: Anchor::Center,
                    },
                },
                RenderOp::DrawText {
                    text: format!("Connecting to device: {device}{}", ".".repeat(ticks % 3 + 1)),
                    rect: UiRect {
                        x: Unit::Percent(0.5),
                        y: Unit::Percent(0.8),
                        w: Unit::Dp(700.0),
                        h: Unit::Dp(0.0),
                        anchor: Anchor::BaselineCenter,
                    },
                    align: TextAlign::Center,
                    font_id: "font".into(),
                    font_size_pt: 30.0,
                    color: 0xFFFFFFFF,
                },
                RenderOp::ReleaseAsset { id: "logo".into() },
                RenderOp::ReleaseFont { id: "font".into() },
            ],

            UiState::Pairing { device, pin, cancel_held } => pairing_ops(device, pin, *cancel_held, screen_pt),
            UiState::PairingAccepted { device } => pairing_accepted_ops(device, screen_pt),

            UiState::Picker { rows, back, cursor, hint } => picker_ops(rows, back.as_deref(), *cursor, hint, screen_pt),
        });
        ops
    }
}

impl Display for UiState {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_does_not_outgrow_its_boxes_on_a_narrow_screen() {
        let state = UiState::Pairing {
            device: "Phone".into(),
            pin: "123456".into(),
            cancel_held: false,
        };
        let sizes = |width, height| -> Vec<f32> {
            let ops = state.as_ops(width, height, 160.0);
            let texts = ops.iter().filter_map(|op| match op {
                RenderOp::DrawText { font_size_pt, .. } => Some(*font_size_pt),
                _ => None,
            });
            texts.collect()
        };

        assert_eq!(sizes(800, 1200), sizes(800, 480));
        assert_eq!(sizes(1200, 480), sizes(800, 480));
    }

    #[test]
    fn tap_finds_the_row_or_button_it_lands_on() {
        let row = |buttons: &[&str]| PickerRow {
            label: "Phone".into(),
            note: String::new(),
            buttons: buttons.iter().map(|name| name.to_string()).collect(),
        };
        let rows = [row(&["Disconnect", "Forget"]), row(&["Forget"]), row(&[])];
        let pitch = picker_row_pitch(rows.len());
        let middle_of = |row: usize| PICKER_TOP + (row as f32 + 0.5) * pitch;
        let on_button = |buttons, index| picker_button_left(buttons, index) + PICKER_BUTTON_WIDTH / 2.0;
        let target = |row, button| Some(PickerTarget { row, button });

        assert_eq!(picker_target_at(&rows, false, 0.2, middle_of(0)), target(0, None));
        assert_eq!(picker_target_at(&rows, false, on_button(2, 0), middle_of(0)), target(0, Some(0)));
        assert_eq!(picker_target_at(&rows, false, on_button(2, 1), middle_of(0)), target(0, Some(1)));
        assert_eq!(picker_target_at(&rows, false, on_button(1, 0), middle_of(1)), target(1, Some(0)));
        // Where a button would be in the rows above
        assert_eq!(picker_target_at(&rows, false, on_button(1, 0), middle_of(2)), target(2, None));
        // Above the list, below its last row, and beside it
        assert_eq!(picker_target_at(&rows, false, 0.5, 0.1), None);
        assert_eq!(picker_target_at(&rows, false, 0.5, middle_of(3)), None);
        assert_eq!(picker_target_at(&rows, false, 0.01, middle_of(0)), None);

        // The back button is apart from the list and only there when asked for
        let on_back = (PICKER_LEFT + 0.01, PICKER_BACK_TOP + 0.01);
        assert_eq!(picker_target_at(&rows, true, on_back.0, on_back.1), target(3, None));
        assert_eq!(picker_target_at(&rows, false, on_back.0, on_back.1), None);
    }
}
