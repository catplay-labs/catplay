use super::*;
use openh264::{decoder::Decoder, formats::YUVSource};

#[test]
fn native_idr_decodes_with_apple_parameter_sets() {
    let (width, height) = (800usize, 480usize);
    let mut encoder = IntraEncoder::new(width as i32, height as i32, 30).unwrap();
    let rgba = [32, 96, 160, 255].repeat(width * height);
    let mut stream = BytesMut::new();
    encoder.get_headers(&mut stream).unwrap();
    encoder.update_rgba(&rgba, &mut stream).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let decoded = decoder
        .decode(&stream)
        .unwrap()
        .expect("native IDR must produce an image");
    assert_eq!(decoded.dimensions(), (width, height));
    let mut yuv = catplay_yuv::YuvShadowBuffer::i420(width, height);
    yuv.update(&rgba).unwrap();
    let expected = yuv.yuv_slices()[0][0];
    assert!(decoded.y()[0].abs_diff(expected) <= 3, "flat luma must survive quantization");
}

fn decoded_i420(headers: &[u8], frame: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut stream = headers.to_vec();
    stream.extend_from_slice(frame);
    let mut decoder = Decoder::new().unwrap();
    let decoded = decoder
        .decode(&stream)
        .unwrap()
        .expect("IDR must decode immediately");
    assert_eq!(decoded.dimensions(), (width, height));
    let strides = decoded.strides();
    let mut packed = Vec::with_capacity(width * height * 3 / 2);
    for (plane, stride, w, h) in [
        (decoded.y(), strides.0, width, height),
        (decoded.u(), strides.1, width / 2, height / 2),
        (decoded.v(), strides.2, width / 2, height / 2),
    ] {
        for row in plane.chunks(stride).take(h) {
            packed.extend_from_slice(&row[..w]);
        }
    }
    packed
}

fn pattern(width: usize, height: usize, kind: u8) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(width * height * 4);
    let mut noise = 0x1234_5678u32;
    for y in 0..height {
        for x in 0..width {
            let rgb = match kind {
                0 => [32, 96, 160],
                1 => [
                    (x * 255 / width) as u8,
                    (y * 255 / height) as u8,
                    ((x + y) * 255 / (width + height)) as u8,
                ],
                2 => {
                    if x % 43 < 2 || y % 29 < 2 {
                        [235, 235, 235]
                    } else {
                        [[24, 28, 32], [220, 40, 90], [40, 180, 90], [30, 100, 220]][(x / 43 + y / 29) % 4]
                    }
                }
                _ => {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    [noise as u8, (noise >> 8) as u8, (noise >> 16) as u8]
                }
            };
            rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    rgba
}

fn mse(expected: &[u8], actual: &[u8]) -> f64 {
    assert_eq!(expected.len(), actual.len());
    expected
        .iter()
        .zip(actual)
        .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
        .sum::<f64>()
        / expected.len() as f64
}

#[test]
fn native_frames_decode_all_configurations_and_crop() {
    for (width, height, fps) in [
        (800, 480, 25),
        (800, 480, 30),
        (800, 480, 60),
        (960, 540, 30),
        (960, 540, 60),
        (1024, 600, 60),
        (1200, 720, 30),
        (1280, 720, 30),
        (1280, 720, 60),
        (1366, 768, 30),
        (1920, 720, 30),
        (1920, 720, 60),
    ] {
        let rgba = pattern(width, height, 2);
        let mut encoder = IntraEncoder::new(width as i32, height as i32, fps).unwrap();
        let mut headers = BytesMut::new();
        encoder.get_headers(&mut headers).unwrap();
        let mut frame = BytesMut::new();
        encoder.update_rgba(&rgba, &mut frame).unwrap();
        let actual = decoded_i420(&headers, &frame, width, height);
        let mut input = catplay_yuv::YuvShadowBuffer::i420(width, height);
        input.update(&rgba).unwrap();
        let expected = input.yuv_slices().concat();
        assert!(mse(&expected, &actual) < 40.0, "bad reconstruction at {width}x{height}@{fps}");
    }
}

#[test]
fn oversize_frame_does_not_append_or_advance_idr_state() {
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    let rgba = pattern(800, 480, 0);
    assert_eq!(encoder.last_frame_qp(), None);
    let mut out = BytesMut::from(&b"keep"[..]);
    encoder.update_rgba(&rgba, &mut out).unwrap();
    let first = out.clone();
    assert_eq!(encoder.last_frame_qp(), Some(23));

    encoder.set_max_frame_bytes(Some(1));
    let err = encoder.update_rgba(&rgba, &mut out).unwrap_err();
    assert!(matches!(err, IntraError::EncodedFrameTooLarge { actual, limit: 1 } if actual > 1));
    assert_eq!(out, first);
    assert_eq!(encoder.last_frame_qp(), Some(23));

    let mut reference = IntraEncoder::new(800, 480, 30).unwrap();
    let mut expected = BytesMut::from(&b"keep"[..]);
    reference.update_rgba(&rgba, &mut expected).unwrap();
    reference.update_rgba(&rgba, &mut expected).unwrap();
    encoder.set_max_frame_bytes(Some(expected.len() - first.len()));
    encoder.update_rgba(&rgba, &mut out).unwrap();
    assert_eq!(out, expected);
    assert_eq!(encoder.last_frame_qp(), Some(23));
}

#[test]
fn invalid_input_returns_error_without_writing() {
    for (w, h, fps) in [
        (0, 480, 30),
        (-1, 480, 30),
        (800, 481, 30),
        (800, 480, 0),
        (65536, 65536, 30),
        (i32::MAX - 1, i32::MAX - 1, 30),
    ] {
        assert!(IntraEncoder::new(w, h, fps).is_err());
    }
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    let mut out = BytesMut::from(&b"keep"[..]);
    assert!(encoder.update_rgba(&[], &mut out).is_err());
    assert!(encoder.encode_i420(&[], &[], &[], &mut out).is_err());
    assert_eq!(&out[..], b"keep");
}

#[test]
fn repeated_idrs_decode_in_one_decoder_without_rewriter() {
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut headers = BytesMut::new();
    encoder.get_headers(&mut headers).unwrap();
    for kind in [0, 1, 2, 0] {
        let mut frame = BytesMut::new();
        encoder
            .update_rgba(&pattern(800, 480, kind), &mut frame)
            .unwrap();
        let data = if kind == 0 {
            [&headers[..], &frame[..]].concat()
        } else {
            frame.to_vec()
        };
        assert_eq!(decoder.decode(&data).unwrap().unwrap().dimensions(), (800, 480));
    }
}

const FIXTURE_WIDTH: usize = 800;
const FIXTURE_HEIGHT: usize = 480;

fn i420_fixture(sample: impl Fn(u32, usize, usize, usize) -> u8) -> Vec<u8> {
    let mut random = 0x1234_5678u32;
    let mut packed = Vec::new();
    for mb_side in [16, 8, 8] {
        let w = FIXTURE_WIDTH * mb_side / 16;
        let h = FIXTURE_HEIGHT * mb_side / 16;
        for y in 0..h {
            for x in 0..w {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                packed.push(sample(random, x, y, mb_side));
            }
        }
    }
    packed
}

fn encode_i420_fixture(packed: &[u8], limit: Option<usize>) -> (IntraEncoder, BytesMut) {
    let (luma, chroma) = packed.split_at(FIXTURE_WIDTH * FIXTURE_HEIGHT);
    let (u, v) = chroma.split_at(chroma.len() / 2);
    let mut encoder = IntraEncoder::new(FIXTURE_WIDTH as i32, FIXTURE_HEIGHT as i32, 30).unwrap();
    encoder.set_max_frame_bytes(limit);
    let mut bytes = BytesMut::new();
    encoder.encode_i420(luma, u, v, &mut bytes).unwrap();
    (encoder, bytes)
}

#[test]
fn picture_limit_retries_independent_i420_noise() {
    let noise = i420_fixture(|random, _, _, _| random as u8);
    let (encoder, frame) = encode_i420_fixture(&noise, None);
    assert_eq!(encoder.last_frame_qp(), Some(32));
    let (y, uv) = noise.split_at(FIXTURE_WIDTH * FIXTURE_HEIGHT);
    let (u, v) = uv.split_at(uv.len() / 2);
    let err = encoder.encode_at_qp(y, u, v, 23).unwrap_err();
    assert!(matches!(err, IntraError::VuiPictureTooLarge { actual, limit: 288_000 } if actual > 385_509));
    assert!(frame.len() - 4 <= 288_000, "VCL NAL has {} bytes", frame.len() - 4);
}

#[test]
fn receiver_limit_retries_independent_i420_noise() {
    let noise = i420_fixture(|random, _, _, _| random as u8);
    for (limit, expected_qp) in [(160_000, 44), (71_695, 51)] {
        let (encoder, frame) = encode_i420_fixture(&noise, Some(limit));
        assert_eq!(encoder.last_frame_qp(), Some(expected_qp));
        assert!(frame.len() <= limit);
    }
}

#[test]
fn cabac_zero_words_satisfy_bin_density_and_preserve_decoding() {
    let checker = i420_fixture(|_, x, y, _| if (x ^ y) & 1 == 0 { 126 } else { 130 });
    let (encoder, frame) = encode_i420_fixture(&checker, Some(47_154));
    assert_eq!(encoder.last_frame_qp(), Some(23));
    // Independent instrumentation of this QP23 slice counted 646908 bins.
    assert_eq!(frame.len() - 4, 47_150);
    let (bare, padding) = frame.split_at(4 + 8738);
    assert!(padding.chunks_exact(3).all(|word| word == [0, 0, 3]));
    assert_eq!(padding.len(), 12_804 * 3);
    let decoded = decoded_i420(&encoder.parameter_sets, &frame, FIXTURE_WIDTH, FIXTURE_HEIGHT);
    assert_eq!(decoded, decoded_i420(&encoder.parameter_sets, bare, FIXTURE_WIDTH, FIXTURE_HEIGHT));
    // Accept the exact padded size, then retry when the receiver allows one byte less.
    let (encoder, smaller) = encode_i420_fixture(&checker, Some(frame.len() - 1));
    assert!(encoder.last_frame_qp().unwrap() > 23);
    assert!(smaller.len() < frame.len());
}

#[test]
fn macroblock_limit_retries_localized_noise() {
    let pixels = i420_fixture(|random, x, y, side| {
        if (x / side) % 37 == 24 && (y / side) % 5 == 1 {
            if random & 1 == 0 { 0 } else { 255 }
        } else if (x ^ y) & 1 == 0 {
            126
        } else {
            130
        }
    });
    let (encoder, frame) = encode_i420_fixture(&pixels, None);
    let (y, uv) = pixels.split_at(FIXTURE_WIDTH * FIXTURE_HEIGHT);
    let (u, v) = uv.split_at(uv.len() / 2);
    let err = encoder.encode_at_qp(y, u, v, 23).unwrap_err();
    assert!(matches!(
        err,
        IntraError::VuiMacroblockTooLarge {
            index: 74,
            bits: 3396,
            limit: 3200
        }
    ));
    let qp = encoder.last_frame_qp().unwrap();
    assert!(qp > 23);
    assert!(frame.starts_with(&headers::annexb_nal(0x25, &headers::idr_header(qp, 0))));
    eprintln!("localized noise retries at QP {qp}, {} Annex-B bytes", frame.len());
}

#[test]
fn configured_fixed_qp_is_signalled_and_decodes() {
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    let rgba = pattern(800, 480, 2);
    let mut source = catplay_yuv::YuvShadowBuffer::i420(800, 480);
    source.update(&rgba).unwrap();
    let source = source.yuv_slices().concat();
    for (id, qp) in [(0, 0), (1, 26)] {
        encoder.set_qp_range(qp, qp).unwrap();
        let mut frame = BytesMut::new();
        encoder.update_rgba(&rgba, &mut frame).unwrap();
        assert_eq!(encoder.last_frame_qp(), Some(qp));
        assert!(frame.starts_with(&headers::annexb_nal(0x25, &headers::idr_header(qp, id))));
        assert!(mse(&source, &decoded_i420(&encoder.parameter_sets, &frame, 800, 480)) < 10.0);
    }
}

#[test]
fn configured_qp_bounds_and_failed_frame_preserve_state() {
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    let mut out = BytesMut::new();
    let flat = pattern(800, 480, 0);
    encoder.set_qp_range(26, 26).unwrap();
    encoder.update_rgba(&flat, &mut out).unwrap();
    encoder.set_qp_range(23, 23).unwrap();
    for (initial, maximum) in [(26, 25), (24, 52), (52, 52), (255, 255)] {
        assert!(encoder.set_qp_range(initial, maximum).is_err());
    }
    let before = out.clone();
    let noise = i420_fixture(|random, _, _, _| random as u8);
    let (y, uv) = noise.split_at(FIXTURE_WIDTH * FIXTURE_HEIGHT);
    let (u, v) = uv.split_at(uv.len() / 2);
    let err = encoder.encode_i420(y, u, v, &mut out).unwrap_err();
    assert!(matches!(err, IntraError::VuiPictureTooLarge { limit: 288_000, .. }));
    assert_eq!(out, before);
    assert_eq!(encoder.last_frame_qp(), Some(26));
    encoder.update_rgba(&flat, &mut out).unwrap();
    assert_eq!(encoder.last_frame_qp(), Some(23));
    assert!(out[before.len()..].starts_with(&headers::annexb_nal(0x25, &headers::idr_header(23, 1))));
}

#[test]
fn configured_qp_retry_includes_maximum_between_steps() {
    let noise = i420_fixture(|random, _, _, _| random as u8);
    let (y, uv) = noise.split_at(FIXTURE_WIDTH * FIXTURE_HEIGHT);
    let (u, v) = uv.split_at(uv.len() / 2);
    let mut encoder = IntraEncoder::new(800, 480, 30).unwrap();
    encoder.set_qp_range(29, 31).unwrap();
    let mut frame = BytesMut::new();
    encoder.encode_i420(y, u, v, &mut frame).unwrap();
    assert_eq!(encoder.last_frame_qp(), Some(31));
    assert!(frame.len() - 4 <= 288_000);
}

// Cover the Apple level variants, a cropped height, and an automatically
// selected configuration without bringing back semantic SPS/PPS parsers.
const TILED_CONFIGURATIONS: &[(i32, i32, i32)] = &[
    (800, 480, 30),
    (960, 540, 60),
    (1200, 720, 30),
    (1280, 720, 60),
    (1920, 720, 30),
    (1920, 720, 60),
    (1024, 600, 60),
];

#[test]
fn tiled_pattern_raw_headers_snapshot() {
    use std::fmt::Write as _;

    let mut headers = String::new();
    for &(width, height, fps) in TILED_CONFIGURATIONS {
        let mut encoder = IntraEncoder::new(width, height, fps).unwrap();
        let mut bytes = BytesMut::new();
        encoder.get_headers(&mut bytes).unwrap();
        writeln!(headers, "{width}x{height}@{fps}").unwrap();
        for (offset, byte) in bytes.iter().enumerate() {
            writeln!(headers, "{offset:04x}: {byte:02x}").unwrap();
        }
        writeln!(headers).unwrap();
    }
    // Full raw Annex-B SPS/PPS, one byte per line for focused snapshot diffs.
    insta::assert_snapshot!("tiled_pattern_raw_headers", headers);
}

#[test]
fn tiled_pattern_decodes_to_png_snapshots() {
    // Keep the exact limited-range BT.601 rounding used to produce the golden images.
    let mut probe = catplay_yuv::YuvShadowBuffer::i420(2, 2);
    probe.update(&[0, 255, 0, 255].repeat(4)).unwrap();
    assert_eq!(probe.yuv_slices()[0][0], 144);
    for &(width, height, fps) in TILED_CONFIGURATIONS {
        let mut encoder = IntraEncoder::new(width, height, fps).unwrap();
        let mut stream = BytesMut::new();
        encoder.get_headers(&mut stream).unwrap();
        encoder
            .update_rgba(&pattern(width as usize, height as usize, 2), &mut stream)
            .unwrap();
        let mut decoder = Decoder::new().unwrap();
        let decoded = decoder
            .decode(&stream)
            .unwrap()
            .expect("tiled IDR must decode immediately");
        assert_eq!(decoded.dimensions(), (width as usize, height as usize));
        let mut rgba = vec![0; decoded.rgba8_len()];
        decoded.write_rgba8(&mut rgba);
        let image = image::RgbaImage::from_raw(width as u32, height as u32, rgba).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        insta::assert_binary_snapshot!(&format!("tiled_{width}x{height}_{fps}fps_bt601.png"), png.into_inner());
    }
}
