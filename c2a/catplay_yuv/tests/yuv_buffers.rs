use catplay_raster::DirtyRect;
use catplay_yuv::{Frame, RgbFormat, Yuv420Buffer, Yuv420Layout, YuvShadowBuffer, YuvShadowBufferError};

#[test]
fn borrowed_planes_are_aligned_for_every_storage_offset() {
    let layout = Yuv420Layout::i420(7, 5);
    for offset in 0..128 {
        let mut storage = vec![0; layout.storage_len() + offset];
        let mut buffer = Yuv420Buffer::from_slice(layout, &mut storage[offset..]).unwrap();
        let [y, u, v] = buffer.yuv_slices_mut();
        assert_eq!([y.len(), u.len(), v.len()], [35, 12, 12]);
        for plane in [y, u, v] {
            assert_eq!(plane.as_ptr() as usize % 128, 0);
        }
    }
}

#[test]
fn undersized_storage_is_rejected() {
    let layout = Yuv420Layout::i420(8, 8);
    let mut storage = vec![0; layout.storage_len() - 1];
    assert!(matches!(
        Yuv420Buffer::from_slice(layout, &mut storage),
        Err(YuvShadowBufferError::BufferToSmall)
    ));
}

#[test]
fn dirty_conversion_matches_full_frame_and_keeps_other_pixels() {
    let mut rgba = [0, 0, 0, 255].repeat(8 * 8);
    let mut dirty = YuvShadowBuffer::i420(8, 8);
    dirty.update(&rgba).unwrap();
    let before = dirty.yuv_slices().map(<[u8]>::to_vec);

    for y in 2..6 {
        for x in 2..6 {
            rgba[(y * 8 + x) * 4..(y * 8 + x + 1) * 4].copy_from_slice(&[200, 30, 80, 255]);
        }
    }
    dirty
        .update_dirty(&rgba, DirtyRect { x: 2, y: 2, w: 4, h: 4 })
        .unwrap();
    let mut full = YuvShadowBuffer::i420(8, 8);
    full.update(&rgba).unwrap();
    assert_eq!(dirty.yuv_slices(), full.yuv_slices());

    for (plane_idx, plane) in dirty.yuv_slices().into_iter().enumerate() {
        let (stride, start, end) = if plane_idx == 0 { (8, 2, 6) } else { (4, 1, 3) };
        let mut changed = false;
        for (index, &value) in plane.iter().enumerate() {
            let inside = (start..end).contains(&(index / stride)) && (start..end).contains(&(index % stride));
            if inside {
                changed |= value != before[plane_idx][index];
            } else {
                assert_eq!(value, before[plane_idx][index]);
            }
        }
        assert!(changed);
    }
}

#[test]
fn external_i420_planes_support_independent_strides_and_dirty_updates() {
    let layout = Yuv420Layout::i420(8, 8);
    let strides = [13, 7, 9];
    // Include guards before and after each plane, and omit final-row padding.
    let lengths = [7 * 13 + 8, 3 * 7 + 4, 3 * 9 + 4];
    let mut storage = lengths.map(|len| vec![0xa5; len + 2]);
    let [y, u, v] = &mut storage;
    let mut view = Yuv420Buffer::from_planes(
        layout,
        [&mut y[1..1 + lengths[0]], &mut u[1..1 + lengths[1]], &mut v[1..1 + lengths[2]]],
        strides,
    )
    .unwrap();
    assert_eq!(view.strides(), strides);
    let mut rgba = [0, 0, 0, 255].repeat(64);
    view.update(&rgba).unwrap();
    for y in 4..8 {
        for x in 4..8 {
            rgba[(y * 8 + x) * 4..(y * 8 + x + 1) * 4].copy_from_slice(&[200, 30, 80, 255]);
        }
    }
    view.update_dirty(&rgba, DirtyRect { x: 4, y: 4, w: 4, h: 4 })
        .unwrap();
    let mut reference = YuvShadowBuffer::i420(8, 8);
    reference.update(&rgba).unwrap();
    for (index, (actual, expected)) in view
        .yuv_slices()
        .into_iter()
        .zip(reference.yuv_slices())
        .enumerate()
    {
        let width = if index == 0 { 8 } else { 4 };
        for (row, expected_row) in expected.chunks_exact(width).enumerate() {
            assert_eq!(&actual[row * strides[index]..row * strides[index] + width], expected_row);
        }
        for (offset, &value) in actual.iter().enumerate() {
            if offset % strides[index] >= width {
                assert_eq!(value, 0xa5, "plane {index}, padding byte {offset}");
            }
        }
    }
    // Verify guards in the caller's original allocations.
    for plane in &storage {
        assert_eq!(plane[0], 0xa5);
        assert_eq!(plane[plane.len() - 1], 0xa5);
    }
}

#[test]
fn external_planes_reject_invalid_layout_before_conversion() {
    let layout = Yuv420Layout::i420(8, 8);
    let mut y = [0; 64];
    let mut u = [0; 16];
    let mut v = [0; 16];
    assert!(matches!(
        Yuv420Buffer::from_planes(layout, [&mut y, &mut u, &mut v], [7, 4, 4]),
        Err(YuvShadowBufferError::InvalidPlaneLayout)
    ));
    assert!(matches!(
        Yuv420Buffer::from_planes(layout, [&mut y[..63], &mut u, &mut v], [8, 4, 4]),
        Err(YuvShadowBufferError::BufferToSmall)
    ));
    let mut view = Yuv420Buffer::from_planes(layout, [&mut y, &mut u, &mut v], [8, 4, 4]).unwrap();
    assert!(view.update(&[0; 255]).is_err());
    assert!(
        view.update_dirty(
            &[0; 256],
            DirtyRect {
                x: u32::MAX - 1,
                y: 0,
                w: 4,
                h: 2
            }
        )
        .is_err()
    );
    assert!(view.yuv_slices().into_iter().flatten().all(|&b| b == 0));
}

#[test]
fn dirty_view_does_not_convert_rows_below_the_rectangle() {
    let mut y = [0xa5; 16 * 8];
    let mut u = [0xa5; 8 * 4];
    let mut v = [0xa5; 8 * 4];
    let mut view = Yuv420Buffer::from_planes(Yuv420Layout::i420(8, 8), [&mut y, &mut u, &mut v], [16, 8, 8]).unwrap();
    view.update_dirty(&[200, 30, 80, 255].repeat(64), DirtyRect { x: 0, y: 0, w: 4, h: 2 })
        .unwrap();
    for (index, plane) in view.yuv_slices().into_iter().enumerate() {
        let (stride, width, height) = if index == 0 { (16, 4, 2) } else { (8, 2, 1) };
        for (offset, &value) in plane.iter().enumerate() {
            if offset / stride >= height || offset % stride >= width {
                assert_eq!(value, 0xa5, "plane {index}, outside ROI byte {offset}");
            }
        }
    }
}

#[test]
fn bottom_roi_uses_bt601_rounding_and_leaves_padding_untouched() {
    // One AVX2 block plus a two-pixel tail. The final row has no padding.
    let layout = Yuv420Layout::i420(38, 6);
    let strides = [43, 23, 25];
    let mut planes = [5 * 43 + 38, 2 * 23 + 19, 2 * 25 + 19].map(|len| vec![0xa5; len]);
    let [y, u, v] = &mut planes;
    let mut dst = Yuv420Buffer::from_planes(layout, [y, u, v], strides).unwrap();
    let rgba = [0, 255, 0, 100].repeat(38 * 6);
    dst.update_dirty(&rgba, DirtyRect { x: 4, y: 2, w: 34, h: 4 })
        .unwrap();
    for (p, plane) in planes.iter().enumerate() {
        let scale = if p == 0 { 1 } else { 2 };
        for (i, &byte) in plane.iter().enumerate() {
            let inside = i / strides[p] >= 2 / scale && (4 / scale..38 / scale).contains(&(i % strides[p]));
            assert_eq!(byte, if inside { [144, 54, 34][p] } else { 0xa5 }, "plane {p}, byte {i}");
        }
    }
}

#[test]
fn aligned_rgba_skips_scratch_and_all_strides_preserve_pixels() {
    let (width, height) = (34, 6);
    let row = width * 4;
    let packed: Vec<_> = (0..row * height).map(|i| (i * 43 + i / 11) as u8).collect();
    let mut expected = YuvShadowBuffer::i420(width, height);
    expected.update(&packed).unwrap();
    for (offset, pad) in [(0, 0), (0, 8), (1, 0), (1, 5)] {
        let stride = row + pad;
        let n = (height - 1) * stride + row;
        let mut data = vec![0xa5; offset + n + 3];
        let start = data.as_ptr().align_offset(4) + offset;
        let src = &mut data[start..start + n];
        for (src, pixels) in src.chunks_mut(stride).zip(packed.chunks(row)) {
            src[..row].copy_from_slice(pixels);
        }
        let mut dst = YuvShadowBuffer::i420(width, height);
        let mut scratch = vec![0x5a; 9];
        let capacity = scratch.capacity();
        Frame::rgb(width, height, stride, RgbFormat::Rgba32, src)
            .unwrap()
            .copy_to_i420(&mut dst, &mut scratch)
            .unwrap();
        assert_eq!(dst.yuv_slices(), expected.yuv_slices());
        if offset == 0 && stride.is_multiple_of(4) {
            assert_eq!(scratch.capacity(), capacity);
            assert_eq!(scratch, [0x5a; 9]);
        }
    }
}
