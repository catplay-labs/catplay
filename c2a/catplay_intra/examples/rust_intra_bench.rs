//! Host-side encoder timing using one decoded RGBA image for every frame.

use std::{error::Error, hint::black_box, time::Instant};

use bytes::BytesMut;
use catplay_intra::{IntraEncoder, IntraError};

struct Measurement {
    constructor_ns: u128,
    first_frame_ns: u128,
    first_frame_total_ns: u128,
    header_bytes: usize,
    first_frame_bytes: usize,
    first_frame_fnv1a64: u64,
    last_frame_bytes: usize,
    rust_last_qp: Option<u8>,
    min_ns: u128,
    median_ns: f64,
    p90_ns: u128,
    mean_ns: f64,
}

fn benchmark(width: i32, height: i32, fps: i32, rgba: &[u8], iterations: usize, warmup: usize) -> Result<Measurement, IntraError> {
    let start = Instant::now();
    let mut encoder = IntraEncoder::new(width, height, fps)?;
    let constructor_ns = start.elapsed().as_nanos();

    let mut headers = BytesMut::new();
    encoder.get_headers(&mut headers)?;
    let mut frame = BytesMut::new();
    let first_start = Instant::now();
    encoder.update_rgba(rgba, &mut frame)?;
    let first_frame_ns = first_start.elapsed().as_nanos();
    let first_frame_total_ns = start.elapsed().as_nanos();
    let first_frame_bytes = frame.len();
    let first_frame_fnv1a64 = frame.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });

    for _ in 0..warmup {
        frame.clear();
        encoder.update_rgba(black_box(rgba), &mut frame)?;
        black_box(frame.as_ref());
    }

    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        frame.clear();
        let start = Instant::now();
        encoder.update_rgba(black_box(rgba), &mut frame)?;
        black_box(frame.as_ref());
        let elapsed_ns = start.elapsed().as_nanos();
        samples.push(elapsed_ns);
    }

    samples.sort_unstable();
    let median_lower = samples[(iterations - 1) / 2];
    let median_upper = samples[iterations / 2];
    // Nearest rank: ceil(0.9 * iterations) - 1.
    let p90_index = iterations - iterations / 10 - 1;
    Ok(Measurement {
        constructor_ns,
        first_frame_ns,
        first_frame_total_ns,
        header_bytes: headers.len(),
        first_frame_bytes,
        first_frame_fnv1a64,
        last_frame_bytes: frame.len(),
        rust_last_qp: encoder.last_frame_qp(),
        min_ns: samples[0],
        median_ns: (median_lower as f64 + median_upper as f64) / 2.0,
        p90_ns: samples[p90_index],
        mean_ns: samples.iter().sum::<u128>() as f64 / iterations as f64,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !(2..=4).contains(&args.len()) {
        return Err("usage: rust_intra_bench INPUT.png ITERATIONS [WARMUP=10] [FPS=30]".into());
    }
    let iterations: usize = args[1].to_str().ok_or("invalid iteration count")?.parse()?;
    if iterations == 0 {
        return Err("iteration count must be positive".into());
    }
    let warmup = match args.get(2) {
        Some(value) => value.to_str().ok_or("invalid warmup count")?.parse()?,
        None => 10,
    };
    let fps = match args.get(3) {
        Some(value) => value.to_str().ok_or("invalid frame rate")?.parse()?,
        None => 30,
    };
    if fps <= 0 {
        return Err("frame rate must be positive".into());
    }
    let image = image::open(&args[0])?.to_rgba8();
    let width = i32::try_from(image.width())?;
    let height = i32::try_from(image.height())?;
    let measurement = benchmark(width, height, fps, &image, iterations, warmup)?;
    let rust_last_qp = measurement
        .rust_last_qp
        .map_or_else(|| "null".to_owned(), |qp| qp.to_string());
    println!(
        concat!(
            "{{\"backend\":\"{backend}\",\"width\":{width},\"height\":{height},\"fps\":{fps}",
            ",\"iterations\":{iterations},\"warmup\":{warmup},\"constructor_ns\":{constructor_ns}",
            ",\"first_frame_ns\":{first_frame_ns},\"first_frame_total_ns\":{first_frame_total_ns}",
            ",\"header_bytes\":{header_bytes},\"first_frame_bytes\":{first_frame_bytes}",
            ",\"first_frame_fnv1a64\":\"{first_frame_fnv1a64:016x}\",\"last_frame_bytes\":{last_frame_bytes}",
            ",\"rust_last_qp\":{rust_last_qp},\"min_ns\":{min_ns},\"median_ns\":{median_ns}",
            ",\"p90_ns\":{p90_ns},\"mean_ns\":{mean_ns}}}"
        ),
        backend = "intra",
        width = width,
        height = height,
        fps = fps,
        iterations = iterations,
        warmup = warmup,
        constructor_ns = measurement.constructor_ns,
        first_frame_ns = measurement.first_frame_ns,
        first_frame_total_ns = measurement.first_frame_total_ns,
        header_bytes = measurement.header_bytes,
        first_frame_bytes = measurement.first_frame_bytes,
        first_frame_fnv1a64 = measurement.first_frame_fnv1a64,
        last_frame_bytes = measurement.last_frame_bytes,
        rust_last_qp = rust_last_qp,
        min_ns = measurement.min_ns,
        median_ns = measurement.median_ns,
        p90_ns = measurement.p90_ns,
        mean_ns = measurement.mean_ns,
    );
    Ok(())
}
