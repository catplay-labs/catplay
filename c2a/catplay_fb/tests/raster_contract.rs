use catplay_fb::{Canvas, Surface};

#[test]
fn pixel_coordinates_do_not_wrap_into_another_row() {
    let mut surface = Surface::new(2, 2);
    assert!(surface.get_pixel(2, 0).is_none());
    assert!(surface.get_pixel(usize::MAX, 1).is_none());
    assert!(surface.get_pixel(0, usize::MAX).is_none());
}

#[test]
fn checked_blit_does_not_truncate_destination_coordinates() {
    let mut src = Surface::new(1, 1);
    src.as_rgba_u32()[0] = 123;
    let mut dst = Surface::new(1, 1);
    dst.as_rgba_u32()[0] = 456;
    dst.blit_checked(&src, 65536, 0, 1, 1).unwrap();
    assert_eq!(dst.rgba_u32(), &[456]);
}

#[test]
fn src_copy_clears_the_requested_area_outside_source() {
    let mut src = Surface::new(2, 1);
    src.as_rgba_u32().copy_from_slice(&[11, 22]);
    let mut dst = Surface::new(4, 2);
    dst.as_rgba_u32().fill(99);
    dst.blit_region(&src, 1, 0, 1, 0, 3, 2);
    assert_eq!(dst.rgba_u32(), &[99, 22, 0, 0, 99, 0, 0, 0]);
}

#[test]
fn fill_keeps_rgba_byte_order_and_premultiplication() {
    let mut surface = Surface::new(2, 1);
    surface.fill(0x80402080);
    assert_eq!(surface.rgba(), &[64, 32, 16, 128, 64, 32, 16, 128]);
    surface.fill(0xffffffff);
    assert_eq!(surface.rgba(), &[255; 8]);
    surface.fill(0xabcdef00);
    assert_eq!(surface.rgba(), &[0; 8]);
}

#[test]
fn copy_is_bit_exact_even_for_nonpremultiplied_pixels() {
    let mut src = Surface::new(2, 2);
    src.as_rgba_u32()
        .copy_from_slice(&[0x01020304, 0x7fabcdef, 0x11223344, 0xff556677]);
    let mut dst = Surface::new(2, 2);
    dst.blit(&src, 0, 0, 2, 2);
    assert_eq!(dst.rgba_u32(), src.rgba_u32());
}

#[test]
fn large_legal_surfaces_are_drawn_without_signed_16_bit_limits() {
    for width in [32767, 40000] {
        let mut src = Surface::new(width, 1);
        src.as_rgba_u32()[width as usize - 1] = 0xff123456;
        let mut dst = Surface::new(1, 1);
        dst.blit_region(&src, width as u32 - 1, 0, 0, 0, 1, 1);
        assert_eq!(dst.rgba_u32(), &[0xff123456]);
        src.as_rgba_u32()[width as usize - 1] = 0;
        src.blit_checked(&dst, width as u32 - 1, 0, 1, 1).unwrap();
        assert_eq!(src.rgba_u32()[width as usize - 1], 0xff123456);
    }
}
