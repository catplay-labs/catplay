//! Encode a supplied PNG with the native encoder and inspect its reconstruction.

use std::{error::Error, path::PathBuf, time::Instant};

use bytes::BytesMut;
use catplay_intra::IntraEncoder;
use catplay_yuv::YuvShadowBuffer;
use openh264::{decoder::Decoder, formats::YUVSource};

struct Measurement {
    bytes: usize,
    micros: u128,
    mse: f64,
    reconstructed: Vec<u8>,
}

fn measure(
    encoder: &mut IntraEncoder,
    rgba: &[u8],
    source: &[u8],
    width: usize,
    height: usize,
    output: PathBuf,
) -> Result<Measurement, Box<dyn Error>> {
    let mut headers = BytesMut::new();
    encoder.get_headers(&mut headers)?;
    let mut frame = BytesMut::new();
    let start = Instant::now();
    encoder.update_rgba(rgba, &mut frame)?;
    let micros = start.elapsed().as_micros();
    let bytes = frame.len();
    headers.extend_from_slice(&frame);
    std::fs::write(&output, &headers)?;
    let mut decoder = Decoder::new()?;
    let decoded = decoder
        .decode(&headers)?
        .ok_or("decoder produced no image")?;
    if decoded.dimensions() != (width, height) {
        return Err("decoded dimensions mismatch".into());
    }
    let strides = decoded.strides();
    let mut reconstructed = Vec::with_capacity(source.len());
    for (plane, stride, w, h) in [
        (decoded.y(), strides.0, width, height),
        (decoded.u(), strides.1, width / 2, height / 2),
        (decoded.v(), strides.2, width / 2, height / 2),
    ] {
        for row in plane.chunks(stride).take(h) {
            reconstructed.extend_from_slice(&row[..w]);
        }
    }
    let mse = source
        .iter()
        .zip(&reconstructed)
        .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
        .sum::<f64>()
        / source.len() as f64;
    let mut decoded_rgba = vec![0; decoded.rgba8_len()];
    decoded.write_rgba8(&mut decoded_rgba);
    image::save_buffer(
        output.with_extension("png"),
        &decoded_rgba,
        width as u32,
        height as u32,
        image::ColorType::Rgba8,
    )?;
    Ok(Measurement {
        bytes,
        micros,
        mse,
        reconstructed,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !(2..=3).contains(&args.len()) {
        return Err("usage: rust_intra_probe INPUT.png OUTPUT_PREFIX [FPS=30]".into());
    }
    let image = image::open(&args[0])?.to_rgba8();
    let (width, height) = (image.width() as usize, image.height() as usize);
    let fps = if args.len() == 3 {
        args[2].to_str().ok_or("invalid FPS")?.parse()?
    } else {
        30
    };
    let output_prefix = args[1].to_str().ok_or("invalid output prefix")?;
    let mut native = IntraEncoder::new(width as i32, height as i32, fps)?;
    let mut source = YuvShadowBuffer::i420(width, height);
    source.update(&image)?;
    let source = source.yuv_slices().concat();
    let result = measure(
        &mut native,
        &image,
        &source,
        width,
        height,
        PathBuf::from(format!("{output_prefix}.rust.h264")),
    )?;
    let qp = native.last_frame_qp().ok_or("missing QP after encoding")?;
    println!(
        "{{\"width\":{width},\"height\":{height},\"fps\":{fps},\"rust_qp\":{qp},\"rust_bytes\":{},\"rust_us\":{},\"rust_mse\":{},\"decoded_bytes\":{}}}",
        result.bytes,
        result.micros,
        result.mse,
        result.reconstructed.len()
    );
    Ok(())
}
