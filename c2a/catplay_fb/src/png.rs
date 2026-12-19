use std::io::{self, Cursor};

use ::png::{BitDepth, ColorType, Decoder, DecodingError, InterlaceInfo, Transformations, expand_interlaced_row};

use crate::{Canvas, Surface};

pub(super) fn decode(buf: &[u8]) -> Result<Surface, DecodingError> {
    let mut decoder = Decoder::new(Cursor::new(buf));
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    // Expand palettes, sub-byte gray and tRNS. Keep 16-bit samples for rounding.
    decoder.set_transformations(Transformations::ALPHA);

    // The decoder's own budget excludes the destination. Apply the same
    // dimension and pixel limits as catplay_jpeg before allocating a Surface.
    let (width, height) = decoder.read_header_info()?.size();
    if width > 16384 || height > 16384 || u64::from(width) * u64::from(height) > 16 * 1024 * 1024 {
        return Err(DecodingError::LimitsExceeded);
    }
    let mut reader = decoder.read_info()?;
    let mut surface = Surface::new(width as i32, height as i32);
    let rgba = surface.as_rgba();
    let format = reader.output_color_type();
    if format == (ColorType::Rgba, BitDepth::Eight) {
        reader.next_frame(rgba)?;
        return Ok(surface);
    }

    // Convert plain rows directly in the destination. Adam7 needs one
    // temporary RGBA row to scatter the pixels of the current pass.
    let stride = width as usize * 4;
    let mut offset = 0;
    let mut pass = Vec::new();
    while let Some(row) = reader.next_interlaced_row()? {
        match row.interlace() {
            InterlaceInfo::Null(_) => {
                convert_row(format, row.data(), &mut rgba[offset..offset + stride])?;
                offset += stride;
            }
            InterlaceInfo::Adam7(info) => {
                pass.resize(stride, 0);
                convert_row(format, row.data(), &mut pass)?;
                expand_interlaced_row(rgba, stride, &pass, info, 32);
            }
        }
    }
    Ok(surface)
}

fn convert_row(format: (ColorType, BitDepth), src: &[u8], dst: &mut [u8]) -> Result<(), DecodingError> {
    // Match image's RGBA8 conversion instead of just dropping the low byte.
    let sample = |hi, lo| ((u32::from(u16::from_be_bytes([hi, lo])) + 128) / 257) as u8;
    let pixels = dst.as_chunks_mut::<4>().0;
    match format {
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => {
            for (&[gray, alpha], pixel) in src.as_chunks::<2>().0.iter().zip(pixels) {
                *pixel = [gray, gray, gray, alpha];
            }
        }
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen) => {
            for (&[gh, gl, ah, al], pixel) in src.as_chunks::<4>().0.iter().zip(pixels) {
                let gray = sample(gh, gl);
                *pixel = [gray, gray, gray, sample(ah, al)];
            }
        }
        (ColorType::Rgba, BitDepth::Sixteen) => {
            for (src, dst) in src.as_chunks::<2>().0.iter().zip(dst) {
                *dst = sample(src[0], src[1]);
            }
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected expanded PNG format").into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::png::Encoder;

    fn encode(color: ColorType, depth: BitDepth, data: &[u8]) -> Vec<u8> {
        let mut png = Vec::new();
        let mut encoder = Encoder::new(&mut png, 2, 1);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if color == ColorType::Indexed {
            encoder.set_palette([1, 2, 3, 4, 5, 6].as_slice());
            encoder.set_trns([17].as_slice());
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(data)
            .unwrap();
        png
    }

    #[test]
    fn decodes_color_gray_palette_and_alpha() {
        let check = |color, depth, data: &[u8], expected: [u8; 8]| {
            let surface = decode(&encode(color, depth, data)).unwrap();
            assert_eq!((surface.width, surface.height), (2, 1));
            assert_eq!(surface.rgba(), expected);
        };
        check(
            ColorType::Rgba,
            BitDepth::Eight,
            &[1, 2, 3, 0, 5, 6, 7, 8],
            [1, 2, 3, 0, 5, 6, 7, 8],
        );
        check(ColorType::Rgb, BitDepth::Eight, &[1, 2, 3, 4, 5, 6], [1, 2, 3, 255, 4, 5, 6, 255]);
        check(
            ColorType::Grayscale,
            BitDepth::Two,
            &[0b0110_0000],
            [85, 85, 85, 255, 170, 170, 170, 255],
        );
        check(ColorType::GrayscaleAlpha, BitDepth::Eight, &[1, 2, 3, 4], [1, 1, 1, 2, 3, 3, 3, 4]);
        check(ColorType::Indexed, BitDepth::One, &[0b0100_0000], [1, 2, 3, 17, 4, 5, 6, 255]);
    }

    #[test]
    fn rounds_big_endian_sixteen_bit_samples_including_alpha() {
        let rgba = encode(
            ColorType::Rgba,
            BitDepth::Sixteen,
            &[0, 128, 0, 129, 0, 255, 255, 0, 255, 255, 128, 0, 0, 0, 0, 129],
        );
        assert_eq!(decode(&rgba).unwrap().rgba(), [0, 1, 1, 254, 255, 128, 0, 1]);
        let gray = encode(ColorType::GrayscaleAlpha, BitDepth::Sixteen, &[0, 129, 0, 128, 255, 0, 0, 255]);
        assert_eq!(decode(&gray).unwrap().rgba(), [1, 1, 1, 0, 254, 254, 254, 1]);
    }

    #[test]
    fn scatters_short_adam7_rows_after_gray_conversion() {
        // 3x2 grayscale, with the first row split across passes 1, 4 and 6.
        let png = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 3, 0, 0, 0, 2, 8, 0, 0, 0, 1, 207, 24, 9, 80, 0, 0, 0,
            21, 73, 68, 65, 84, 120, 1, 1, 10, 0, 245, 255, 0, 1, 0, 3, 0, 2, 0, 4, 5, 6, 0, 78, 0, 22, 178, 39, 94, 141, 0, 0, 0, 0, 73,
            69, 78, 68, 174, 66, 96, 130,
        ];
        let surface = decode(&png).unwrap();
        assert_eq!((surface.width, surface.height), (3, 2));
        for (i, &pixel) in surface.rgba().as_chunks::<4>().0.iter().enumerate() {
            let gray = (i + 1) as u8;
            assert_eq!(pixel, [gray, gray, gray, 255]);
        }
    }

    #[test]
    fn rejects_invalid_data_and_oversized_headers() {
        assert!(decode(b"not a PNG").is_err());
        let png = encode(ColorType::Rgba, BitDepth::Eight, &[0; 8]);
        assert!(decode(&png[..png.len() / 2]).is_err());
        for (width, height) in [(16385, 1), (4096, 4097)] {
            let mut png = Vec::new();
            Encoder::new(&mut png, width, height)
                .write_header()
                .unwrap();
            assert!(matches!(decode(&png), Err(DecodingError::LimitsExceeded)));
        }
    }
}
