//! Final v12 connection screens, fixed 1280 × 720 P2L viewport.
//! Layout source: connection-ui-v12-generic-copy.html, SHA-256
//! 4daca0334fbb4642311c60f2d9f0a67283506cccf9650581ba96971b0464b531.
use crate::{AppResult, connection_ui::UiState};
use ab_glyph::{Font, FontArc, Glyph, PxScale, ScaleFont, point};
use catplay_fb::{Anchor, AssetType, Geometry, RenderOp, TextAlign, UiRect, Unit};
use std::{
    borrow::Cow,
    fmt::{Display, Formatter},
    sync::LazyLock,
};

// Share the embedded bytes across font measurement and framebuffer codegen units.
static FONT: &[u8] = include_bytes!("../../assets/ConnectionUI-Regular.otf");
static FACE: LazyLock<FontArc> = LazyLock::new(|| FontArc::try_from_slice(FONT).expect("bundled subset font"));
const FONT_ID: &str = "connection-zh";
// Noto's ascent minus descent is 1.448 em; CSS font-size sizes the em square.
const FONT_HEIGHT_PER_EM: f32 = 1.448;
const CACHE_VERSION: &str = "p2l-connection-v12-1";
// 42% left, 52% wide, centered content. The 94% cap includes padding and border.
const NAME_CENTER: f32 = 1280. * (0.42 + 0.52 / 2.);
const NAME_SIZE: f32 = 56.32;
const NAME_TRACKING: f32 = NAME_SIZE * 0.01;
const NAME_INSET: f32 = 33.28 + 1.;
const PILL_MAX_WIDTH: f32 = 1280. * 0.52 * 0.94;
const NAME_MAX_WIDTH: f32 = PILL_MAX_WIDTH - 2. * NAME_INSET;

pub fn validate_name(name: &str) -> AppResult<()> {
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err("Bluetooth broadcast name must be nonempty and contain no control characters".into());
    }
    let (visible, _) = fit_name(name);
    for ch in visible.chars() {
        if FACE.glyph_id(ch).0 == 0 {
            return Err(format!(
                "Bluetooth broadcast name character {ch:?} (U+{:04X}) is outside the connection font subset; regenerate with --name",
                ch as u32
            )
            .into());
        }
    }
    Ok(())
}
fn font(size: f32) -> ab_glyph::PxScaleFont<&'static FontArc> {
    FACE.as_scaled(PxScale::from((size * FONT_HEIGHT_PER_EM).round()))
}
fn text_width(value: &str, size: f32, tracking: f32) -> f32 {
    let f = font(size);
    value
        .chars()
        .map(|ch| f.h_advance(f.glyph_id(ch)) + tracking)
        .sum()
}
fn text(ops: &mut Vec<RenderOp>, value: &str, x: f32, y: f32, size: f32, color: u32) {
    let [r, g, b, _] = color.to_be_bytes();
    ops.push(RenderOp::DrawText {
        text: value.into(),
        rect: UiRect {
            x: Unit::Px(x.round()),
            y: Unit::Px(y.round()),
            w: Unit::Px(0.),
            h: Unit::Px(0.),
            anchor: Anchor::BaselineLeft,
        },
        align: TextAlign::Left,
        font_id: FONT_ID.into(),
        font_size_pt: size * FONT_HEIGHT_PER_EM * 72. / 160.,
        color: u32::from_le_bytes([r, g, b, 0]),
    });
}
// Center Noto's typographic box (OS/2 ascender 880, descender -120, UPM 1000)
// in the CSS line. The framebuffer adds the hhea ascent to the supplied origin.
fn css_text(ops: &mut Vec<RenderOp>, value: &str, center: f32, top: f32, size: f32, line_height: f32, tracking: f32, color: u32) {
    let f = font(size);
    let y = top + size * (line_height / 2. + 0.38) - f.ascent();
    let mut x = center - text_width(value, size, tracking) / 2.;
    if tracking == 0. {
        text(ops, value, x, y, size, color);
        return;
    }
    for ch in value.chars() {
        text(ops, &ch.to_string(), x, y, size, color);
        x += f.h_advance(f.glyph_id(ch)) + tracking;
    }
}
fn pin_digit(ops: &mut Vec<RenderOp>, digit: char, center_x: f32, center_y: f32) {
    const SIZE: f32 = 99.84;
    let f = font(SIZE);
    let bounds = f
        .outline_glyph(Glyph {
            id: f.glyph_id(digit),
            scale: f.scale(),
            position: point(0., 0.),
        })
        .expect("subset contains every decimal digit")
        .px_bounds();
    let x = center_x - (bounds.min.x + bounds.max.x) / 2.;
    let y = center_y - (bounds.min.y + bounds.max.y) / 2. - f.ascent();
    text(ops, &digit.to_string(), x, y, SIZE, 0xb7efd5ff);
}
fn shape(ops: &mut Vec<RenderOp>, shape: Geometry, rgba: u32) {
    ops.push(RenderOp::Geometry { shape, rgba });
}
fn rect(ops: &mut Vec<RenderOp>, x: f32, y: f32, w: f32, h: f32, radius: f32, stroke: Option<f32>, rgba: u32) {
    shape(
        ops,
        Geometry::RoundedRect {
            x,
            y,
            w,
            h,
            radius,
            stroke,
        },
        rgba,
    );
}
fn line(ops: &mut Vec<RenderOp>, x: f32, y: f32, u: f32, v: f32, width: f32, rgba: u32) {
    shape(
        ops,
        Geometry::Line {
            from: (x, y),
            to: (u, v),
            width,
        },
        rgba,
    );
}
fn arc(ops: &mut Vec<RenderOp>, x: f32, y: f32, radius: f32, start: f32, end: f32, width: f32, rgba: u32) {
    shape(
        ops,
        Geometry::Arc {
            center: (x, y),
            radius,
            start,
            end,
            width,
        },
        rgba,
    );
}
fn circle(ops: &mut Vec<RenderOp>, x: f32, y: f32, r: f32, rgba: u32) {
    rect(ops, x - r, y - r, r * 2., r * 2., r, None, rgba);
}
// Return the visible text and the border-box width of the inline-flex pill.
fn fit_name(name: &str) -> (Cow<'_, str>, f32) {
    let f = font(NAME_SIZE);
    let advance = |ch| f.h_advance(f.glyph_id(ch)) + NAME_TRACKING;
    let mut width = 0.;
    let mut end = 0;
    let ellipsis = advance('…');
    for (i, ch) in name.char_indices() {
        width += advance(ch);
        if width > NAME_MAX_WIDTH {
            return (Cow::Owned(format!("{}…", &name[..end])), PILL_MAX_WIDTH);
        }
        if width + ellipsis <= NAME_MAX_WIDTH {
            end = i + ch.len_utf8();
        }
    }
    (Cow::Borrowed(name), width + 2. * NAME_INSET)
}

// Geometry outlines are inset, while SVG strokes straddle the shape boundary.
fn svg_outline(ops: &mut Vec<RenderOp>, x: f32, y: f32, w: f32, h: f32, radius: f32, width: f32, rgba: u32) {
    let half = width / 2.;
    rect(ops, x - half, y - half, w + width, h + width, radius + half, Some(width), rgba);
}

// Map the waiting illustration's 340 × 340 viewBox into the 31%-wide region.
const ORBIT_SCALE: f32 = 396.8 / 340.;
fn orbit_x(x: f32) -> f32 {
    89.6 + x * ORBIT_SCALE
}
fn orbit_y(y: f32) -> f32 {
    165.6 + y * ORBIT_SCALE
}

// Small clockwise circular arcs from the approved vector coordinates.
fn orbit_arc(ops: &mut Vec<RenderOp>, from: (f32, f32), to: (f32, f32), radius: f32, rgba: u32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let chord = dx.hypot(dy);
    let h = (radius * radius - chord * chord / 4.).sqrt();
    let center = ((from.0 + to.0) / 2. - dy * h / chord, (from.1 + to.1) / 2. + dx * h / chord);
    let start = (from.1 - center.1).atan2(from.0 - center.0);
    let end = start + ((to.1 - center.1).atan2(to.0 - center.0) - start).rem_euclid(std::f32::consts::TAU);
    arc(
        ops,
        orbit_x(center.0),
        orbit_y(center.1),
        radius * ORBIT_SCALE,
        start,
        end,
        4. * ORBIT_SCALE,
        rgba,
    );
}
fn waiting_art(ops: &mut Vec<RenderOp>) {
    let (x, y, s) = (orbit_x, orbit_y, ORBIT_SCALE);
    circle(ops, x(170.), y(170.), 145. * s, 0x17292aff);
    arc(ops, x(170.), y(170.), 145. * s, 0., std::f32::consts::TAU, 2. * s, 0x294044ff);
    circle(ops, x(170.), y(170.), 117. * s, 0x1e342fff);
    arc(ops, x(170.), y(170.), 117. * s, 0., std::f32::consts::TAU, 2. * s, 0x436859ff);
    orbit_arc(ops, (75., 60.), (274., 69.), 145., 0xadddc8ff);
    circle(ops, x(274.), y(69.), 7. * s, 0xadddc8ff);
    rect(ops, x(126.), y(89.), 83. * s, 161. * s, 15. * s, None, 0x152620ff);
    svg_outline(ops, x(126.), y(89.), 83. * s, 161. * s, 15. * s, 4. * s, 0xb8ead4ff);
    for (a, b, yy) in [(155., 180., 108.), (154., 181., 231.)] {
        line(ops, x(a), y(yy), x(b), y(yy), 4. * s, 0xb8ead4ff);
    }
    orbit_arc(ops, (225., 143.), (225., 197.), 40., 0xb8ead4ff);
    orbit_arc(ops, (239., 129.), (239., 210.), 60., 0xb8ead4ff);
    line(ops, x(45.), y(263.), x(68.), y(263.), 2. * s, 0x587d70ff);
    line(ops, x(56.), y(252.), x(56.), y(275.), 2. * s, 0x587d70ff);
}
fn waiting_footer(ops: &mut Vec<RenderOp>) {
    let value = "已配对的手机将自动连接";
    let size = 35.84;
    let height = size * FONT_HEIGHT_PER_EM;
    let top = 720. - 46.8 - height;
    line(ops, 89.6, top - 27.88, 1190.4, top - 27.88, 1., 0x355052ff);
    let width = text_width(value, size, 0.);
    let left = 640. - (28.16 + 19.2 + width) / 2.;
    let bx = |v: f32| left + v * 28.16 / 26.;
    let by = |v: f32| top + height / 2. + (v - 16.) * 28.16 / 26.;
    for ((x, y), (u, v)) in [
        ((6., 6.), (21., 26.)),
        ((21., 26.), (13., 31.)),
        ((13., 31.), (13., 1.)),
        ((13., 1.), (21., 6.)),
        ((21., 6.), (6., 26.)),
    ] {
        line(ops, bx(x), by(y), bx(u), by(v), 1.8 * 28.16 / 26., 0xadddc8ff);
    }
    css_text(
        ops,
        value,
        left + 28.16 + 19.2 + width / 2.,
        top,
        size,
        FONT_HEIGHT_PER_EM,
        0.,
        0xbecfceff,
    );
}
fn connecting_art(ops: &mut Vec<RenderOp>) {
    // Each SVG's viewBox is centered with its original xMidYMid/meet scale.
    let x = |v: f32| 510.08 + v * 1.408;
    let y = |v: f32| 127.28 + v * 1.408;
    svg_outline(ops, x(12.), y(4.), 36. * 1.408, 72. * 1.408, 7. * 1.408, 2.2 * 1.408, 0xb7efd5ff);
    for yy in [12., 66.] {
        line(ops, x(25.), y(yy), x(35.), y(yy), 2.2 * 1.408, 0xb7efd5ff);
    }
    for (i, rgba) in [0xa6e0c9ff, 0xa6e0c9a6, 0xa6e0c959].into_iter().enumerate() {
        circle(ops, 620.8 + i as f32 * 19.2, 183.6, 4.48, rgba);
    }
    svg_outline(ops, 686.72, 151.6, 81.92, 53.76, 7.68, 2.816, 0xb7efd5ff);
    line(ops, 702.08, 195.12, 753.28, 195.12, 2.816, 0xb7efd5ff);
}
impl UiState {
    pub fn with_broadcast_name(self, name: &str) -> AppResult<Self> {
        validate_name(name)?;
        Ok(match self {
            Self::WaitingForConnection => Self::WaitingNamed { name: name.into() },
            other => other,
        })
    }
    pub fn cache_file_name(&self) -> Option<String> {
        match self {
            Self::WaitingNamed { .. } => Some("catplay_welcome.h264".into()),
            _ => None,
        }
    }
    pub fn cache_hash(&self) -> String {
        // Full name participates even when the visible name is shortened.
        match self {
            Self::WaitingNamed { name } => format!("{CACHE_VERSION}:{name}"),
            _ => CACHE_VERSION.into(),
        }
    }
    pub fn as_ops(&self) -> Vec<RenderOp> {
        if matches!(self, Self::Hidden) {
            return vec![];
        }
        // c2a supplies the real wireless broadcast name before rendering.
        assert!(
            !matches!(self, Self::WaitingForConnection),
            "broadcast name must be supplied before rendering"
        );
        let mut ops = vec![
            RenderOp::SetBackground { rgba: 0x10191dff },
            RenderOp::LoadAssetConst {
                id: FONT_ID,
                buf: FONT,
                asset_type: AssetType::Font,
            },
        ];
        match self {
            Self::WaitingNamed { name } => {
                circle(&mut ops, 94.72, 90.75, 5.12, 0xadddc8ff);
                let label_width = text_width("等待连接", 35.84, 0.);
                css_text(
                    &mut ops,
                    "等待连接",
                    115.2 + label_width / 2.,
                    64.8,
                    35.84,
                    FONT_HEIGHT_PER_EM,
                    0.,
                    0xbdcec9ff,
                );
                waiting_art(&mut ops);
                css_text(&mut ops, "连接手机", NAME_CENTER, 187.2, 74.24, 1.2, 2.2272, 0xf1f5f5ff);
                css_text(&mut ops, "请在手机蓝牙中选择", NAME_CENTER, 308.288, 37.12, 1.4, 0., 0xbacbcfff);
                let (visible, width) = fit_name(name);
                let height = NAME_SIZE * 1.2 + 2. * (13.44 + 1.);
                let left = NAME_CENTER - width / 2.;
                rect(&mut ops, left, 389.696, width, height, height / 2., None, 0x244037ff);
                rect(&mut ops, left, 389.696, width, height, height / 2., Some(1.), 0x4a7461ff);
                css_text(&mut ops, &visible, NAME_CENTER, 404.136, NAME_SIZE, 1.2, NAME_TRACKING, 0xb8ead4ff);
                waiting_footer(&mut ops);
            }
            Self::Connecting { .. } => {
                connecting_art(&mut ops);
                css_text(&mut ops, "正在连接", 640., 295.2, 76.8, 1.3, 3.072, 0xf1f5f5ff);
                css_text(&mut ops, "连接成功后将自动进入界面", 640., 424.8, 40., 1.3, 0., 0xbfccd0ff);
                css_text(&mut ops, "请保持蓝牙与 Wi-Fi 开启", 640., 604.8, 35.84, 1.3, 0., 0xb3c3c7ff);
            }
            Self::Pairing { pin, .. } => {
                assert!(
                    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit()),
                    "pairing PIN must contain six decimal digits"
                );
                rect(&mut ops, 601.6, 72., 76.8, 5.76, 2.88, None, 0x9edbc5ff);
                css_text(&mut ops, "确认蓝牙配对", 640., 144., 64., 1.3, 0., 0xf1f5f5ff);
                css_text(&mut ops, "请核对手机上的配对码", 640., 252., 40., 1.3, 0., 0xbfccd0ff);
                let start = (1280. - (6. * 102.4 + 5. * 12.8 + 19.2)) / 2.;
                for (i, digit) in pin.chars().enumerate() {
                    let x = start + i as f32 * 115.2 + if i >= 3 { 19.2 } else { 0. };
                    rect(&mut ops, x, 338.4, 102.4, 128., 12.8, None, 0x233e35ff);
                    rect(&mut ops, x, 338.4, 102.4, 128., 12.8, Some(1.), 0x426858ff);
                    pin_digit(&mut ops, digit, x + 51.2, 402.4);
                }
                css_text(&mut ops, "确认一致后，点击“配对”", 640., 568.8, 37.12, 1.3, 0., 0xe0e8e8ff);
            }
            _ => unreachable!(),
        }
        ops.push(RenderOp::ReleaseFont { id: FONT_ID.into() });
        ops
    }
}
impl Display for UiState {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::connection_ui::state_label(self))
    }
}

#[cfg(test)]
#[path = "../../tests/connection_design.rs"]
mod tests;
