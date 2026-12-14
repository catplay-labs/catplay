use super::*;
use catplay_fb::{Canvas, Renderer};
use std::ops::Range;

const COPY: &str = include_str!("connection_copy.txt");
const BG: &[u8] = &[0x10, 0x19, 0x1d, 0xff];

fn waiting(name: &str) -> UiState {
    UiState::WaitingForConnection
        .with_broadcast_name(name)
        .unwrap()
}

#[test]
fn font_covers_ui_ascii_and_real_broadcast_names() {
    let font = FontArc::try_from_slice(FONT).unwrap();
    let manifest = include_str!("../assets/characters.txt").trim_end();
    for c in COPY
        .lines()
        .flat_map(str::chars)
        .chain(' '..='~')
        .chain(['…'])
    {
        assert!(manifest.contains(c), "manifest missing {c}");
    }
    for c in manifest.chars() {
        assert_ne!(font.glyph_id(c).0, 0, "missing {c}");
    }
    for name in ["P2L-ly2872", "P2L-手机", "P2L-0123456789_ABC-xyz"] {
        validate_name(name).unwrap();
    }
    assert!(validate_name("\n").is_err());
    assert!(validate_name("").is_err());
}

#[test]
fn broadcast_name_fits_by_glyph_width_and_cache_tracks_the_complete_name() {
    let short = fit_name("P2L-i");
    let wide = fit_name("P2L-W");
    assert!(short.1 < wide.1 && wide.1 < PILL_MAX_WIDTH);
    assert_eq!(wide.0, "P2L-W");
    for name in ["Very-long-real-broadcast-name-".repeat(5), "手机".repeat(20)] {
        let (shown, width) = fit_name(&name);
        assert!((width - 625.664).abs() < 0.001);
        let prefix = shown.strip_suffix('…').unwrap();
        let next = name.strip_prefix(prefix).unwrap().chars().next().unwrap();
        assert!(text_width(&shown, NAME_SIZE, NAME_TRACKING) <= NAME_MAX_WIDTH);
        assert!(text_width(&format!("{prefix}{next}…"), NAME_SIZE, NAME_TRACKING) > NAME_MAX_WIDTH);
        let state = waiting(&name);
        let changed = waiting(&format!("{name}X"));
        assert_eq!(state.as_ops(), changed.as_ops());
        assert_ne!(state.cache_hash(), changed.cache_hash());
        assert_eq!(state.cache_hash(), format!("p2l-connection-v12-1:{name}"));
    }
}

#[test]
fn invisible_name_suffix_needs_no_glyph_but_remains_in_cache_key() {
    let prefix = format!("P2L-{}", "A".repeat(80));
    let name = format!("{prefix}🐱");
    assert_eq!(fit_name(&name), fit_name(&prefix));
    assert!(waiting(&name).cache_hash().ends_with('🐱'));
    assert!(validate_name("P2L-🐱").is_err());
    assert!(validate_name(&format!("{prefix}\n")).is_err());
}

fn pixel(pixels: &[u8], x: usize, y: usize) -> &[u8] {
    &pixels[(y * 1280 + x) * 4..][..4]
}

fn ink_center(pixels: &[u8], columns: Range<usize>, rows: Range<usize>) -> (f32, f32) {
    let mut min = (1280, 720);
    let mut max = (0, 0);
    for y in rows {
        for x in columns.clone() {
            let p = pixel(pixels, x, y);
            if p[0] > 100 && p[1] > 150 {
                min.0 = min.0.min(x);
                min.1 = min.1.min(y);
                max.0 = max.0.max(x);
                max.1 = max.1.max(y);
            }
        }
    }
    assert!(max.0 > min.0, "no rendered ink");
    ((min.0 + max.0 + 1) as f32 / 2., (min.1 + max.1 + 1) as f32 / 2.)
}

fn check_waiting(pixels: &[u8], long: bool) {
    // Outer ring, inner ring and phone body.
    assert_eq!(pixel(pixels, 135, 364), &[0x17, 0x29, 0x2a, 0xff]);
    assert_eq!(pixel(pixels, 185, 364), &[0x1e, 0x34, 0x2f, 0xff]);
    assert_eq!(pixel(pixels, 285, 364), &[0x15, 0x26, 0x20, 0xff]);
    for rows in [180..285, 305..365, 390..485] {
        let (cx, _) = ink_center(pixels, 520..1220, rows);
        assert!((cx - 870.4).abs() < 5., "right column center {cx}");
    }
    let pill = |x| pixel(pixels, x, 438) != BG;
    let left = (520..870).find(|&x| pill(x)).unwrap();
    let right = (870..1220).rev().find(|&x| pill(x)).unwrap();
    assert!(((left + right + 1) as f32 / 2. - 870.4).abs() < 1.);
    let width = right - left + 1;
    if long {
        assert!((625..=627).contains(&width), "long pill width {width}");
    } else {
        assert!((350..440).contains(&width), "sample pill width {width}");
    }
    let icon = ink_center(pixels, 410..460, 610..680);
    let footer = ink_center(pixels, 460..865, 610..680);
    assert!((icon.1 - footer.1).abs() <= 1., "footer centers {icon:?}, {footer:?}");
}

#[test]
fn exports_real_framebuffer_screens_with_exact_copy_and_a_single_font() {
    let output = std::env::var_os("P2L_UI_RENDER_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &output {
        std::fs::create_dir_all(dir).unwrap();
    }
    let copy: Vec<_> = COPY.lines().collect();
    let long = "P2L-long-broadcast-name-123456789";
    let cases = [
        ("waiting", waiting("P2L-ly2872"), copy[0].to_owned()),
        (
            "connecting",
            UiState::Connecting {
                device: "private".into(),
                ticks: 0,
            },
            copy[1].to_owned(),
        ),
        (
            "pairing",
            UiState::Pairing {
                device: "private".into(),
                pin: "482916".into(),
            },
            copy[2].to_owned(),
        ),
        ("long-name", waiting(long), copy[0].replace("P2L-ly2872", "P2L-long-broadca…")),
    ];
    for (name, state, expected) in cases {
        let ops = state.as_ops();
        let mut drawn = String::new();
        let mut fonts = 0;
        for op in &ops {
            match op {
                RenderOp::LoadAssetConst {
                    asset_type: AssetType::Font,
                    buf,
                    ..
                } => {
                    assert_eq!(*buf, FONT);
                    fonts += 1;
                }
                RenderOp::DrawText { text, .. } => drawn.push_str(text),
                RenderOp::SetBackground { .. } | RenderOp::Geometry { .. } | RenderOp::ReleaseFont { .. } => {}
                _ => panic!("unexpected asset or operation on {name}"),
            }
        }
        assert_eq!(fonts, 1);
        assert_eq!(drawn, expected);
        let mut renderer = Renderer::new(1280, 720, 160.);
        renderer.execute(&ops).unwrap();
        let pixels = renderer.framebuffer().rgba();
        assert_eq!(pixels.len(), 1280 * 720 * 4);
        assert_eq!(pixel(pixels, 0, 0), BG);
        match name {
            "waiting" | "long-name" => check_waiting(pixels, name == "long-name"),
            "connecting" => {
                assert!(pixel(pixels, 728, 195)[1] > 200);
                for y in 208..245 {
                    assert!((675..780).all(|x| pixel(pixels, x, y) == BG), "screen stand at y={y}");
                }
            }
            "pairing" => {
                for x in [400, 515, 640, 765, 880] {
                    assert_eq!(pixel(pixels, x, 402), BG);
                }
                for x in [342.4_f32, 457.6, 572.8, 707.2, 822.4, 937.6] {
                    assert_eq!(pixel(pixels, x as usize, 350), &[0x23, 0x3e, 0x35, 0xff]);
                    let (cx, cy) = ink_center(pixels, (x - 50.) as usize..(x + 50.) as usize, 339..465);
                    assert!((cx - x).abs() <= 1. && (cy - 402.4).abs() <= 1., "PIN cell at {x}: {cx}, {cy}");
                }
            }
            _ => unreachable!(),
        }
        if let Some(dir) = &output {
            renderer
                .export_to_disk(dir.join(format!("{name}.png")))
                .unwrap();
        }
    }
}

#[test]
fn connecting_is_static_and_pairing_uses_the_current_six_digits() {
    let a = UiState::Connecting {
        device: "a".into(),
        ticks: 0,
    }
    .as_ops();
    let b = UiState::Connecting {
        device: "b".into(),
        ticks: 99,
    }
    .as_ops();
    assert_eq!(a, b);
    let ops = UiState::Pairing {
        device: String::new(),
        pin: "000042".into(),
    }
    .as_ops();
    let digits: Vec<_> = ops
        .iter()
        .filter_map(|op| match op {
            RenderOp::DrawText { text, .. } if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(digits, ["0", "0", "0", "0", "4", "2"]);
}

#[test]
fn every_decimal_digit_ink_is_centered_in_its_pin_cell() {
    for digit in '0'..='9' {
        let mut renderer = Renderer::new(1280, 720, 160.);
        let mut ops = vec![
            RenderOp::SetBackground { rgba: 0x233e35ff },
            RenderOp::LoadAssetConst {
                id: FONT_ID,
                buf: FONT,
                asset_type: AssetType::Font,
            },
        ];
        pin_digit(&mut ops, digit, 640., 360.);
        renderer.execute(&ops).unwrap();
        let (cx, cy) = ink_center(renderer.framebuffer().rgba(), 580..700, 300..450);
        assert!((cx - 640.).abs() <= 1., "digit {digit}: x center {cx}");
        assert!((cy - 360.).abs() <= 1., "digit {digit}: y center {cy}");
    }
}
