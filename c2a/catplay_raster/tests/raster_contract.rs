use catplay_raster::{Canvas, RasterCanvas};

#[test]
fn padded_canvas_leaves_padding_untouched() {
    let mut source = [11, 22, 999, 33, 44, 999];
    let src = RasterCanvas::new(&mut source, 2, 2, 3).unwrap();
    let mut output = [77; 8];
    let mut dst = RasterCanvas::new(&mut output, 3, 2, 4).unwrap();
    dst.blit_region(&src, 1, 0, 0, 0, 3, 2);
    assert_eq!(dst.rgba_u32(), &[22, 0, 0, 77, 44, 0, 0, 77]);
    dst.fill(0x80402080);
    assert_eq!(
        dst.rgba_u32(),
        &[0x80102040, 0x80102040, 0x80102040, 77, 0x80102040, 0x80102040, 0x80102040, 77]
    );
}

#[test]
fn empty_canvas_and_invalid_layouts_are_handled() {
    let mut pixels = [0; 8];
    assert!(RasterCanvas::new(&mut pixels, -1, 1, 2).is_err());
    assert!(RasterCanvas::new(&mut pixels, 3, 1, 2).is_err());
    assert!(RasterCanvas::new(&mut pixels, 3, 3, 3).is_err());
    assert!(RasterCanvas::new(&mut pixels, 1, 2, usize::MAX).is_err());
    let mut empty = RasterCanvas::new(&mut [], 0, 0, 0).unwrap();
    empty.fill(0xffffffff);
    assert!(empty.rgba().is_empty());
    assert!(empty.get_pixel(0, 0).is_none());
}

#[test]
fn fills_cover_block_boundaries_without_touching_guard_pixels() {
    for len in 0..130 {
        for offset in 0..16 {
            let mut words = [0xdeadbeef; 160];
            let mut canvas = RasterCanvas::new(&mut words[offset..offset + len], len as i32, 1, len).unwrap();
            canvas.fill(0x80402080);
            assert!(words[..offset].iter().all(|p| *p == 0xdeadbeef));
            assert!(words[offset..offset + len].iter().all(|p| *p == 0x80102040));
            assert!(words[offset + len..].iter().all(|p| *p == 0xdeadbeef));
        }
    }
}
