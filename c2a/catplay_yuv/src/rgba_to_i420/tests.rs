use super::*;

type Converter = fn(&[u8], usize, I420Mut<'_>) -> Result<(), ConversionError>;
fn variants() -> Vec<(&'static str, Converter)> {
    let variants: Vec<(&str, Converter)> = vec![
        ("dispatch", convert),
        ("scalar", |src, stride, dst| convert_pairs(src, stride, dst, scalar::rows)),
        #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
        ("packed", packed::convert),
    ];
    variants
}

#[test]
fn one_pixel_uses_limited_range_and_replicates_chroma_edges() {
    for (name, convert) in variants() {
        let mut y = [0];
        let mut u = [0];
        let mut v = [0];
        convert(
            &[255, 0, 0, 37],
            4,
            I420Mut {
                width: 1,
                height: 1,
                y: &mut y,
                y_stride: 1,
                u: &mut u,
                u_stride: 1,
                v: &mut v,
                v_stride: 1,
            },
        )
        .unwrap();
        assert_eq!((y[0], u[0], v[0]), (82, 90, 239), "{name}");
    }
}

fn required(width: usize, height: usize, stride: usize) -> usize {
    (height - 1) * stride + width
}

fn oracle(src: &[u8], width: usize, height: usize, stride: usize) -> [Vec<u8>; 3] {
    let mut y = Vec::new();
    let mut u = Vec::new();
    let mut v = Vec::new();
    let pixel = |x: usize, y: usize, c: usize| i32::from(src[y * stride + x * 4 + c]);
    for row in 0..height {
        for col in 0..width {
            y.push(((66 * pixel(col, row, 0) + 129 * pixel(col, row, 1) + 25 * pixel(col, row, 2) + 4224) / 256) as u8);
        }
    }
    for row in (0..height).step_by(2) {
        for col in (0..width).step_by(2) {
            let x1 = (col + 1).min(width - 1);
            let y1 = (row + 1).min(height - 1);
            let avg = |c| (pixel(col, row, c) + pixel(x1, row, c) + pixel(col, y1, c) + pixel(x1, y1, c) + 2) / 4;
            let (r, g, b) = (avg(0), avg(1), avg(2));
            u.push(((32768 - 38 * r - 74 * g + 112 * b) / 256) as u8);
            v.push(((32768 + 112 * r - 94 * g - 18 * b) / 256) as u8);
        }
    }
    [y, u, v]
}

fn input(width: usize, height: usize, stride: usize, kind: usize) -> Vec<u8> {
    let mut src = vec![0xA7; required(width * 4, height, stride)];
    let mut state = 0x1234_5678u32;
    for row in 0..height {
        for col in 0..width {
            for c in 0..4 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                src[row * stride + col * 4 + c] = match kind {
                    0 => 0,
                    1 => 255,
                    2 => {
                        if (row + col + c) & 1 == 0 {
                            0
                        } else {
                            255
                        }
                    }
                    _ => state as u8,
                };
            }
        }
    }
    src
}

fn checked_case(name: &str, convert: Converter, width: usize, height: usize, pad: usize, offset: usize, kind: usize) {
    let src_stride = width * 4 + pad;
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let strides = [width + pad, cw + pad, cw + pad + 1];
    let source = input(width, height, src_stride, kind);
    let mut src = vec![0xDD; offset];
    src.extend_from_slice(&source);
    let expected = oracle(&source, width, height, src_stride);
    let lengths = [
        required(width, height, strides[0]),
        required(cw, ch, strides[1]),
        required(cw, ch, strides[2]),
    ];
    let mut y = vec![0xD5; offset + lengths[0] + 11];
    let mut u = vec![0xD5; offset + lengths[1] + 11];
    let mut v = vec![0xD5; offset + lengths[2] + 11];
    convert(
        &src[offset..],
        src_stride,
        I420Mut {
            width,
            height,
            y: &mut y[offset..],
            y_stride: strides[0],
            u: &mut u[offset..],
            u_stride: strides[1],
            v: &mut v[offset..],
            v_stride: strides[2],
        },
    )
    .unwrap();
    for (plane, (actual, expected)) in [y, u, v].iter().zip(expected).enumerate() {
        let w = if plane == 0 { width } else { cw };
        let h = if plane == 0 { height } else { ch };
        for (i, &byte) in actual.iter().enumerate() {
            let visible = i
                .checked_sub(offset)
                .filter(|&j| j / strides[plane] < h && j % strides[plane] < w);
            let wanted = visible.map_or(0xD5, |j| expected[j / strides[plane] * w + j % strides[plane]]);
            assert_eq!(
                byte, wanted,
                "{name} {width}x{height} pad={pad} offset={offset} pattern={kind} plane={plane} byte={i}"
            );
        }
    }
}

#[test]
fn all_candidates_match_oracle_across_tails_strides_and_unaligned_storage() {
    for (name, convert) in variants() {
        for width in [1, 2, 3, 7, 8, 15, 16, 17, 31, 32, 33, 63, 64, 65, 799, 800] {
            for height in [1, 2, 3, 5] {
                for pad in [0, 7] {
                    for offset in [0, 1, 7] {
                        for kind in 0..4 {
                            checked_case(name, convert, width, height, pad, offset, kind);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn minimal_planes_and_bottom_roi_do_not_touch_other_rows() {
    for (name, convert) in variants() {
        let rgba = [255; 8 * 8 * 4];
        let mut y = [16; 64];
        let mut u = [128; 16];
        let mut v = [128; 16];
        // Bottom ROI (2,6,2,2), slices ending at the minimal visible footprint.
        convert(
            &rgba[(6 * 8 + 2) * 4..(7 * 8 + 4) * 4],
            32,
            I420Mut {
                width: 2,
                height: 2,
                y: &mut y[50..60],
                y_stride: 8,
                u: &mut u[13..14],
                u_stride: 4,
                v: &mut v[13..14],
                v_stride: 4,
            },
        )
        .unwrap();
        for (i, &value) in y.iter().enumerate() {
            assert_eq!(value, if [50, 51, 58, 59].contains(&i) { 235 } else { 16 }, "{name}, byte {i}");
        }
        assert_eq!(u, [128; 16]);
        assert_eq!(v, [128; 16]);
        // A top ROI must not process the rest of the source's row iterator.
        convert(
            &rgba,
            32,
            I420Mut {
                width: 2,
                height: 2,
                y: &mut y,
                y_stride: 8,
                u: &mut u,
                u_stride: 4,
                v: &mut v,
                v_stride: 4,
            },
        )
        .unwrap();
        assert_eq!(y[16], 16, "{name}");
    }
}

#[test]
fn invalid_layout_is_rejected_before_any_plane_is_written() {
    for (name, convert) in variants() {
        for bad in 0..9 {
            let mut y = [99; 16];
            let mut u = [98; 4];
            let mut v = [97; 4];
            let src = [0; 64];
            let mut dst = I420Mut {
                width: 4,
                height: 4,
                y: &mut y,
                y_stride: 4,
                u: &mut u,
                u_stride: 2,
                v: &mut v,
                v_stride: 2,
            };
            let mut stride = 16;
            let src = match bad {
                0 => &src[..63],
                _ => &src[..],
            };
            match bad {
                1 => dst.y = &mut dst.y[..15],
                2 => dst.u = &mut dst.u[..3],
                3 => dst.v = &mut dst.v[..3],
                4 => stride = 15,
                5 => dst.y_stride = 3,
                6 => dst.u_stride = 1,
                7 => dst.v_stride = 1,
                8 => dst.width = usize::MAX,
                _ => {}
            }
            assert!(convert(src, stride, dst).is_err(), "{name}, bad {bad}");
            assert_eq!(y, [99; 16]);
            assert_eq!(u, [98; 4]);
            assert_eq!(v, [97; 4]);
        }
        let mut y = [99; 1];
        let mut u = [98; 1];
        let mut v = [97; 1];
        assert_eq!(
            convert(
                &[0; 16],
                usize::MAX,
                I420Mut {
                    width: 1,
                    height: 2,
                    y: &mut y,
                    y_stride: 1,
                    u: &mut u,
                    u_stride: 1,
                    v: &mut v,
                    v_stride: 1
                }
            ),
            Err(ConversionError::SizeOverflow)
        );
        assert_eq!(y, [99]);
    }
}

#[test]
fn empty_images_are_noops() {
    for (_, convert) in variants() {
        for (width, height) in [(0, 0), (0, 4), (4, 0)] {
            convert(
                &[],
                0,
                I420Mut {
                    width,
                    height,
                    y: &mut [],
                    y_stride: 0,
                    u: &mut [],
                    u_stride: 0,
                    v: &mut [],
                    v_stride: 0,
                },
            )
            .unwrap();
        }
    }
}
