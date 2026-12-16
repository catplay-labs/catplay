use catplay_jpeg::{DecodeError, decode_baseline_rgba, decode_rgba};

#[test]
fn baseline_handles_odd_sizes_sampling_grayscale_and_restarts() {
    for input in [
        include_bytes!("fixtures/odd420.jpg").as_slice(),
        include_bytes!("fixtures/odd444.jpg").as_slice(),
        include_bytes!("fixtures/gray.jpg").as_slice(),
        include_bytes!("fixtures/restart.jpg").as_slice(),
    ] {
        let image = decode_baseline_rgba(input).unwrap();
        assert_eq!((image.width, image.height), (19, 17));
        assert_eq!(image.pixels.len(), 19 * 17 * 4);
        assert!(image.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }
}

#[test]
fn every_truncation_and_invalid_input_is_an_error_not_a_panic() {
    let input = include_bytes!("fixtures/odd420.jpg");
    for end in 0..input.len() {
        assert!(decode_rgba(&input[..end]).is_err(), "accepted truncation {end}");
    }
    for data in [b"".as_slice(), b"not jpeg", b"\xff\xd8\xff\xdb\x00\x01"] {
        assert!(decode_rgba(data).is_err());
    }
}

#[test]
fn progressive_jpeg_is_unsupported() {
    let data = include_bytes!("fixtures/progressive.jpg");
    assert!(matches!(decode_rgba(data), Err(DecodeError::Unsupported(_))));
}

#[test]
fn baseline_pixels_match_independent_libjpeg_reference() {
    for (jpeg, rgb) in [
        (
            include_bytes!("fixtures/odd420.jpg").as_slice(),
            include_bytes!("fixtures/odd420.rgb").as_slice(),
        ),
        (
            include_bytes!("fixtures/odd444.jpg").as_slice(),
            include_bytes!("fixtures/odd444.rgb").as_slice(),
        ),
        (
            include_bytes!("fixtures/gray.jpg").as_slice(),
            include_bytes!("fixtures/gray.rgb").as_slice(),
        ),
        (
            include_bytes!("fixtures/restart.jpg").as_slice(),
            include_bytes!("fixtures/restart.rgb").as_slice(),
        ),
    ] {
        let image = decode_baseline_rgba(jpeg).unwrap();
        let mut sum = 0u64;
        let mut max = 0;
        for (p, want) in image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgb.as_chunks::<3>().0)
        {
            assert_eq!(p[3], 255);
            for i in 0..3 {
                let d = p[i].abs_diff(want[i]);
                sum += d as u64;
                max = max.max(d);
            }
        }
        assert!(max <= 4, "max difference {max}");
        assert!(sum as f64 / rgb.len() as f64 <= 0.5);
    }
}

#[test]
fn dimension_limits_are_checked_before_frame_type() {
    for (input, marker) in [
        (include_bytes!("fixtures/odd420.jpg").as_slice(), 0xc0),
        (include_bytes!("fixtures/progressive.jpg").as_slice(), 0xc2),
    ] {
        let mut data = input.to_vec();
        let at = data.windows(2).position(|w| w == [0xff, marker]).unwrap();
        data[at + 7..at + 9].copy_from_slice(&u16::MAX.to_be_bytes());
        assert!(matches!(decode_rgba(&data), Err(DecodeError::Limit)));
    }
}

#[test]
fn corrupted_tables_and_random_short_inputs_never_panic() {
    let mut seed = 0x5a17u32;
    for n in 0..1024 {
        let mut bytes = vec![0u8; n % 257];
        for b in &mut bytes {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (seed >> 24) as u8;
        }
        if bytes.len() > 2 {
            bytes[..2].copy_from_slice(&[255, 216]);
        }
        assert!(decode_rgba(&bytes).is_err());
    }
    let original = include_bytes!("fixtures/odd420.jpg");
    for marker in [0xc4, 0xdb, 0xda] {
        let at = original
            .windows(2)
            .position(|w| w == [255, marker])
            .unwrap();
        for n in 0..16 {
            if original[at + 2] == 0 && original[at + 3] == n {
                continue;
            }
            let mut data = original.to_vec();
            data[at + 2] = 0;
            data[at + 3] = n;
            assert!(decode_rgba(&data).is_err());
        }
    }
}

#[test]
fn rgb_component_ids_are_not_silently_decoded_as_ycbcr() {
    // RGB JPEG without Adobe APP14 is outside the baseline YCbCr fast path.
    let data = include_bytes!("fixtures/rgb-ids.jpg");
    assert!(matches!(decode_rgba(data), Err(DecodeError::Unsupported(_))));
}

#[test]
fn invalid_grayscale_sampling_is_rejected_before_normalization() {
    for value in [0xf1, 0x1f] {
        let mut data = include_bytes!("fixtures/gray.jpg").to_vec();
        let at = data.windows(2).position(|w| w == [255, 192]).unwrap();
        data[at + 11] = value;
        assert!(decode_baseline_rgba(&data).is_err());
    }
}
