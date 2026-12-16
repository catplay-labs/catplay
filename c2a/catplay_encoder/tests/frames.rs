use catplay_encoder::{Frame, RgbFormat};
use catplay_yuv::{Nv12Layout, YuvShadowBuffer};

#[test]
fn rgb24_rgba32_and_padded_yuv_preserve_the_same_samples() {
    let (width, height) = (8, 4);
    let mut rgb = vec![0xa5; 29 * (height - 1) + width * 3];
    let mut rgba = vec![0xa5; 37 * (height - 1) + width * 4];
    for row in 0..height {
        for col in 0..width {
            let color = [(col * 25) as u8, (row * 50) as u8, 130];
            rgb[row * 29 + col * 3..][..3].copy_from_slice(&color);
            rgba[row * 37 + col * 4..][..4].copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }
    let mut a = YuvShadowBuffer::i420(width, height);
    let mut b = YuvShadowBuffer::i420(width, height);
    let mut scratch = Vec::new();
    Frame::rgb(width, height, 29, RgbFormat::Rgb24, &rgb)
        .unwrap()
        .copy_to_i420(&mut a, &mut scratch)
        .unwrap();
    Frame::rgb(width, height, 37, RgbFormat::Rgba32, &rgba)
        .unwrap()
        .copy_to_i420(&mut b, &mut scratch)
        .unwrap();
    assert_eq!(a.yuv_slices(), b.yuv_slices());
    let nv12 = Nv12Layout::new(width, height, 11).unwrap();
    let mut storage = vec![0xa5; nv12.storage_len() + 1];
    let frame = Frame::i420(width, height, a.yuv_slices(), [width, width / 2, width / 2]).unwrap();
    frame
        .copy_to_nv12(nv12, &mut storage, &mut None, &mut scratch)
        .unwrap();
    for plane in nv12.planes(&storage).unwrap() {
        for row in plane.chunks_exact(11) {
            assert!(row[width..].iter().all(|&b| b == 0xa5));
        }
    }
    assert_eq!(storage[nv12.storage_len()], 0xa5);
    Frame::nv12(nv12, &storage)
        .unwrap()
        .copy_to_i420(&mut b, &mut scratch)
        .unwrap();
    assert_eq!(a.yuv_slices(), b.yuv_slices());
}

#[test]
fn invalid_input_views_are_rejected_before_backend_access() {
    assert!(Frame::rgb(8, 4, 23, RgbFormat::Rgb24, &[0; 96]).is_err());
    assert!(Frame::rgb(8, 4, 24, RgbFormat::Rgb24, &[0; 95]).is_err());
    assert!(Frame::rgb(8, 4, usize::MAX, RgbFormat::Rgb24, &[]).is_err());
    assert!(Frame::rgb(7, 4, 28, RgbFormat::Rgba32, &[0; 112]).is_err());
    assert!(Frame::i420(8, 4, [&[0; 31], &[0; 8], &[0; 8]], [8, 4, 4]).is_err());
    assert!(Frame::nv12(Nv12Layout::new(8, 4, 8).unwrap(), &[0; 47]).is_err());
    let mut target = YuvShadowBuffer::i420(4, 4);
    let frame = Frame::rgb(8, 4, 24, RgbFormat::Rgb24, &[0; 96]).unwrap();
    assert!(frame.copy_to_i420(&mut target, &mut Vec::new()).is_err());
    assert!(target.yuv_slices().into_iter().flatten().all(|&b| b == 0));
}
