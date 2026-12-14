use super::*;
use crate::Canvas;
#[test]
fn geometry_uses_rgba_colors_and_clips_without_wrapping_rows() {
    let mut surface = Surface::new(8, 8);
    surface.fill(0x10171bff);
    Geometry::Line {
        from: (-4., 3.5),
        to: (9., 3.5),
        width: 1.,
    }
    .draw(&mut surface, 0xa7e2ccff);
    assert_eq!(&surface.rgba()[(3 * 8 + 2) * 4..(3 * 8 + 2) * 4 + 4], &[0xa7, 0xe2, 0xcc, 0xff]);
    assert_eq!(&surface.rgba()[(2 * 8 + 7) * 4..(2 * 8 + 7) * 4 + 4], &[0x10, 0x17, 0x1b, 0xff]);
}
#[test]
fn rounded_fill_and_arc_leave_the_interior_background_intact() {
    let mut surface = Surface::new(30, 30);
    surface.fill(0x10171bff);
    Geometry::RoundedRect {
        x: 2.,
        y: 2.,
        w: 10.,
        h: 10.,
        radius: 4.,
        stroke: None,
    }
    .draw(&mut surface, 0x203630ff);
    assert_eq!(&surface.rgba()[(7 * 30 + 7) * 4..(7 * 30 + 7) * 4 + 4], &[0x20, 0x36, 0x30, 0xff]);
    assert_eq!(&surface.rgba()[(2 * 30 + 2) * 4..(2 * 30 + 2) * 4 + 4], &[0x10, 0x17, 0x1b, 0xff]);
    Geometry::Arc {
        center: (20.5, 20.5),
        radius: 6.,
        start: 0.,
        end: std::f32::consts::FRAC_PI_2,
        width: 1.,
    }
    .draw(&mut surface, 0xa7e2ccff);
    assert_eq!(
        &surface.rgba()[(20 * 30 + 26) * 4..(20 * 30 + 26) * 4 + 4],
        &[0xa7, 0xe2, 0xcc, 0xff]
    );
    assert_eq!(
        &surface.rgba()[(20 * 30 + 14) * 4..(20 * 30 + 14) * 4 + 4],
        &[0x10, 0x17, 0x1b, 0xff]
    );
}
