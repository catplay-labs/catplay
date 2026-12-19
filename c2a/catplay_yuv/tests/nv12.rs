use catplay_yuv::{Nv12Layout, Yuv420Buffer, Yuv420Layout, YuvShadowBuffer};

#[test]
fn i420_nv12_roundtrip_preserves_strides_padding_and_chroma_order() {
    let (width, height) = (8, 4);
    let mut y: Vec<_> = (0..13 * height).map(|i| i as u8).collect();
    let mut u: Vec<_> = (0..7 * height / 2).map(|i| 30 + i as u8).collect();
    let mut v: Vec<_> = (0..9 * height / 2).map(|i| 170 + i as u8).collect();
    let source = Yuv420Buffer::from_planes(Yuv420Layout::i420(width, height), [&mut y, &mut u, &mut v], [13, 7, 9]).unwrap();
    let layout = Nv12Layout::new(width, height, 11).unwrap();
    let mut nv12 = vec![0xa5; layout.storage_len() + 1];
    layout.copy_from_i420(&mut nv12, &source).unwrap();
    assert_eq!(&nv12[11 * height..11 * height + 4], &[30, 170, 31, 171]);
    for (plane, rows) in layout
        .planes(&nv12)
        .unwrap()
        .into_iter()
        .zip([height, height / 2])
    {
        for row in 0..rows {
            assert!(
                plane[row * 11 + width..(row + 1) * 11]
                    .iter()
                    .all(|&b| b == 0xa5)
            );
        }
    }
    assert_eq!(nv12[layout.storage_len()], 0xa5);
    let mut shadow = YuvShadowBuffer::i420(width, height);
    shadow.copy_from_nv12(&nv12, 11).unwrap();
    for (index, (src, dst)) in source
        .yuv_slices()
        .into_iter()
        .zip(shadow.yuv_slices())
        .enumerate()
    {
        let width = if index == 0 { width } else { width / 2 };
        let stride = source.strides()[index];
        for (row, pixels) in dst.chunks_exact(width).enumerate() {
            assert_eq!(pixels, &src[row * stride..row * stride + width]);
        }
    }
    // NV12 copy must match the I420 conversion byte for byte, including odd pitch.
    let packed = Nv12Layout::new(width, height, width).unwrap();
    let mut tight = vec![0; packed.storage_len()];
    packed.copy_from_i420(&mut tight, &source).unwrap();
    let mut copied = vec![0xa5; layout.storage_len() + 1];
    layout.copy_from_nv12(&mut copied, packed, &tight).unwrap();
    assert_eq!(copied, nv12);
}

#[test]
fn invalid_nv12_operations_do_not_modify_the_destination() {
    for (width, height, stride) in [(0, 4, 8), (7, 4, 8), (8, 3, 8), (8, 4, 7), (8, 4, usize::MAX)] {
        assert!(Nv12Layout::new(width, height, stride).is_err());
    }
    let layout = Nv12Layout::new(8, 4, 12).unwrap();
    let mut destination = vec![0xa5; layout.storage_len()];
    let packed = Nv12Layout::new(8, 4, 8).unwrap();
    assert!(
        layout
            .copy_from_nv12(&mut destination, packed, &[0; 47])
            .is_err()
    );
    let mut wrong_size = YuvShadowBuffer::i420(4, 4);
    assert!(
        layout
            .copy_from_i420(&mut destination, &wrong_size.as_mut_buffer())
            .is_err()
    );
    assert!(destination.iter().all(|&b| b == 0xa5));
    let mut shadow = YuvShadowBuffer::i420(8, 4);
    assert!(
        shadow
            .copy_from_nv12(&destination[..destination.len() - 1], 12)
            .is_err()
    );
    assert!(shadow.yuv_slices().into_iter().flatten().all(|&b| b == 0));
}
