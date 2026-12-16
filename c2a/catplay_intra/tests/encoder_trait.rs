use bytes::BytesMut;
use catplay_encoder::{EncodeOptions, Frame, H264Encoder, RgbFormat};
use catplay_intra::{IntraEncoder, IntraError};
use catplay_yuv::{Nv12Layout, YuvShadowBuffer};
use openh264::{decoder::Decoder, formats::YUVSource};

#[test]
fn one_stateful_trait_object_accepts_all_formats_and_preserves_legacy_bitstream() {
    let (width, height) = (32, 32);
    let mut native = IntraEncoder::new(width, height, 30).unwrap();
    native.set_qp_range(26, 26).unwrap();
    let mut encoder: Box<dyn H264Encoder<Error = IntraError>> = Box::new(native);
    let mut reference = IntraEncoder::new(width, height, 30).unwrap();
    reference.set_qp_range(26, 26).unwrap();
    assert_eq!(encoder.dimensions(), (32, 32));
    let mut decoder = Decoder::new().unwrap();
    for index in 0..8 {
        let rgba: Vec<_> = (0..32 * 32)
            .flat_map(|i| [40 + (i % 32) as u8, 70 + index * 3, 140, 255])
            .collect();
        let rgb: Vec<_> = rgba
            .chunks_exact(4)
            .flat_map(|pixel| pixel[..3].iter().copied())
            .collect();
        let mut yuv = YuvShadowBuffer::i420(32, 32);
        yuv.update(&rgba).unwrap();
        let layout = Nv12Layout::new(32, 32, 40).unwrap();
        let mut nv12 = vec![0xa5; layout.storage_len()];
        layout
            .copy_from_i420(&mut nv12, &yuv.as_mut_buffer())
            .unwrap();
        let strides = [40, 20, 24];
        let mut padded = [vec![0xa5; 40 * 32], vec![0xa5; 20 * 16], vec![0xa5; 24 * 16]];
        for (plane, (dst, src)) in padded.iter_mut().zip(yuv.yuv_slices()).enumerate() {
            let width = if plane == 0 { 32 } else { 16 };
            for (row, pixels) in src.chunks_exact(width).enumerate() {
                dst[row * strides[plane]..row * strides[plane] + width].copy_from_slice(pixels);
            }
        }
        let frame = match index % 4 {
            0 => Frame::rgb(32, 32, 96, RgbFormat::Rgb24, &rgb).unwrap(),
            1 => Frame::rgb(32, 32, 128, RgbFormat::Rgba32, &rgba).unwrap(),
            2 => Frame::nv12(layout, &nv12).unwrap(),
            _ => Frame::i420(32, 32, [&padded[0], &padded[1], &padded[2]], strides).unwrap(),
        };
        // A rejected call must neither append bytes nor advance picture state.
        let mut output = BytesMut::from(&b"prefix"[..]);
        let invalid = Frame::rgb(16, 16, 64, RgbFormat::Rgba32, &[0; 1024]).unwrap();
        assert!(
            encoder
                .encode(invalid, EncodeOptions::default(), &mut output)
                .is_err()
        );
        assert_eq!(&output[..], b"prefix");
        encoder
            .encode(
                frame,
                EncodeOptions {
                    force_keyframe: index % 2 == 0,
                },
                &mut output,
            )
            .unwrap();
        let mut expected = BytesMut::new();
        reference.get_headers(&mut expected).unwrap();
        let [y, u, v] = yuv.yuv_slices();
        reference.encode_i420(y, u, v, &mut expected).unwrap();
        assert_eq!(&output[6..], &expected[..], "format/index {index}");
        let decoded = decoder.decode(&output[6..]).unwrap().unwrap();
        assert_eq!(decoded.dimensions(), (32, 32));
    }
}
