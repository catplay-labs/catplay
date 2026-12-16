//! Physical-device C/Rust measurements. Emits tab-separated machine-readable rows.
use catplay_audio::{
    AudioStreamBasicDescription as Asbd,
    codec::{
        AudioDecoder, AudioEncoder,
        runtime::{AudioDecoderDispatch as Dec, AudioEncoderDispatch as Enc, CodecBackend as Backend, CodecOptions, OpusMode},
    },
};
use std::{
    hint::black_box,
    io::Write,
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, String>;
#[derive(Clone, Copy, Debug)]
struct Case {
    profile: &'static str,
    rate: u32,
    ch: u32,
    mode: OpusMode,
    complexity: u8,
}
impl Case {
    fn asbd(self) -> Asbd {
        match self.profile {
            "lc" => Asbd::fill_aac_lc(self.rate, self.ch),
            "eld" => Asbd::fill_aac_eld(self.rate, self.ch),
            _ => Asbd::fill_opus(self.rate, self.ch),
        }
    }
    fn options(self) -> CodecOptions {
        CodecOptions {
            bitrate: Some(if self.profile == "opus" {
                32000
            } else {
                128000.min(self.rate * self.ch * 4)
            }),
            complexity: Some(self.complexity),
            opus_mode: self.mode,
        }
    }
    fn pcm(self) -> Asbd {
        Asbd::fill_pcm(self.rate, 16, 16, self.ch as u8, false)
    }
    fn encoder(self, b: Backend) -> Result<Enc> {
        Enc::new_with_backend(self.pcm(), self.asbd(), b, self.options()).map_err(|e| e.to_string())
    }
    fn decoder(self, b: Backend) -> Result<Dec> {
        Dec::new_with_backend(self.asbd(), b, self.options()).map_err(|e| e.to_string())
    }
    fn samples(self) -> usize {
        self.asbd().frames_per_packet as usize * self.ch as usize
    }
}
fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for profile in ["lc", "eld"] {
        for rate in [8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000] {
            for ch in [1, 2] {
                cases.push(Case {
                    profile,
                    rate,
                    ch,
                    mode: OpusMode::Auto,
                    complexity: 0,
                });
            }
        }
    }
    for mode in [OpusMode::Voice, OpusMode::Celt, OpusMode::Full] {
        for rate in [8000, 12000, 16000, 24000, 48000] {
            for complexity in if mode == OpusMode::Voice { &[0, 1][..] } else { &[0][..] } {
                cases.push(Case {
                    profile: "opus",
                    rate,
                    ch: 1,
                    mode,
                    complexity: *complexity,
                });
            }
        }
    }
    cases
}
fn pcm(c: Case, frame: usize) -> Vec<i16> {
    (0..c.samples())
        .map(|i| {
            let t = (frame * c.samples() + i) / c.ch as usize;
            let phase = 2.0 * std::f64::consts::PI * t as f64 / c.rate as f64;
            let v = phase.mul_add(317.0, 0.0).sin() * 5500.0 + (phase * 971.0).sin() * 2100.0;
            (v * (if i % c.ch as usize == 0 { 1.0 } else { 0.83 })) as i16
        })
        .collect()
}
fn packets(c: Case, b: Backend) -> Result<(Vec<Vec<u8>>, Vec<i16>, f64)> {
    let t = Instant::now();
    let mut enc = c.encoder(b)?;
    let init = t.elapsed().as_secs_f64() * 1e6;
    let mut packets = Vec::new();
    let mut source = Vec::new();
    let mut out = vec![0; 16384];
    for frame in 0..32 {
        let input = pcm(c, frame);
        if !input.iter().any(|&v| v < 0) || !input.iter().any(|&v| v > 0) {
            return Err("invalid mixed PCM: missing positive/negative samples".into());
        }
        source.extend_from_slice(&input);
        let (n, used) = enc.encode(&input, &mut out).map_err(|e| e.to_string())?;
        if used != input.len() {
            return Err(format!("consumed {used}/{}", input.len()));
        }
        if n > 0 {
            packets.push(out[..n].to_vec());
        }
    }
    if packets.is_empty() {
        return Err("no packets".into());
    }
    Ok((packets, source, init))
}
fn decode_packets(c: Case, b: Backend, packets: &[Vec<u8>]) -> Result<Vec<i16>> {
    let mut dec = c.decoder(b)?;
    let mut output = vec![0; c.samples() * 6];
    let mut all = Vec::new();
    for packet in packets {
        let (n, used) = dec.decode(packet, &mut output).map_err(|e| e.to_string())?;
        if used != packet.len() || n != c.samples() {
            return Err(format!("decode counts {n}/{used}, expected {}/{}", c.samples(), packet.len()));
        }
        all.extend_from_slice(&output[..n]);
    }
    Ok(all)
}
/// Delay-aligned signal error, evaluated with the C decoder for both encoders.
fn signal(source: &[i16], decoded: &[i16], ch: usize, frame: usize) -> (usize, f64, f64) {
    let mut best = (0, f64::INFINITY, 0.0);
    let skip = frame * 4;
    for delay in (0..=frame * 4).step_by(ch) {
        let n = source.len().min(decoded.len().saturating_sub(delay));
        if n <= skip {
            continue;
        }
        let mut err = 0u64;
        let mut energy = 0u64;
        let stride = ((n - skip) / (128 * ch)).max(1) * ch;
        for base in (skip..n.saturating_sub(ch - 1)).step_by(stride) {
            for channel in 0..ch {
                let i = base + channel;
                let x = source[i] as i64;
                let y = decoded[i + delay] as i64;
                err += ((x - y) * (x - y)) as u64;
                energy += (x * x) as u64;
            }
        }
        let ratio = err as f64 / energy.max(1) as f64;
        if ratio < best.1 {
            best = (delay, ratio, energy as f64);
        }
    }
    (
        best.0,
        10.0 * (1.0 / best.1.max(1e-30)).log10(),
        (decoded
            .iter()
            .map(|&x| (x as i64 * x as i64) as u64)
            .sum::<u64>() as f64
            / decoded.len().max(1) as f64)
            .sqrt(),
    )
}
fn finite_metric(name: &str, value: f64) -> Result<()> {
    if !value.is_finite() {
        return Err(format!("nonfinite {name} metric"));
    }
    Ok(())
}
fn pcm_fingerprint(c: Case) -> (u64, i16, i16) {
    let mut hash = 0xcbf29ce484222325u64;
    let mut low = i16::MAX;
    let mut high = i16::MIN;
    for frame in [0, 17] {
        for x in pcm(c, frame) {
            low = low.min(x);
            high = high.max(x);
            for byte in x.to_le_bytes() {
                hash ^= byte as u64;
                hash = hash.wrapping_mul(0x100000001b3);
            }
        }
    }
    (hash, low, high)
}
fn validate_decoded(reference: &[i16], actual: &[i16], channels: usize, frame: usize) -> Result<(isize, f64)> {
    if reference.len() != actual.len() {
        return Err("decoder PCM length mismatch".into());
    }
    let forward = signal(reference, actual, channels, frame);
    let backward = signal(actual, reference, channels, frame);
    let best = if forward.1 >= backward.1 {
        (forward.0 as isize, forward.1)
    } else {
        (-(backward.0 as isize), backward.1)
    };
    finite_metric("decoder SNR", best.1)?;
    if best.1 < 30.0 {
        return Err(format!("decoder validation SNR {:.3}dB below 30dB (delay {})", best.1, best.0));
    }
    Ok(best)
}
fn toc_histogram(packets: &[Vec<u8>], opus: bool) -> String {
    if !opus {
        return "na".into();
    }
    let mut counts = std::collections::BTreeMap::new();
    for p in packets {
        *counts.entry(p[0]).or_insert(0usize) += 1;
    }
    counts
        .into_iter()
        .map(|(toc, count)| format!("{toc:02x}:{count}"))
        .collect::<Vec<_>>()
        .join(",")
}
fn measure(mut f: impl FnMut() -> Result<usize>) -> Result<(Vec<f64>, usize)> {
    for _ in 0..8 {
        black_box(f()?);
    }
    let budget = std::env::var("AUDIO_BENCH_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(120);
    let mut timings = Vec::new();
    let mut total = 0;
    for _ in 0..7 {
        let start = Instant::now();
        let mut n = 0;
        loop {
            black_box(f()?);
            n += 1;
            if n >= 4 && start.elapsed() >= Duration::from_millis(budget) {
                break;
            }
        }
        timings.push(start.elapsed().as_secs_f64() * 1e6 / n as f64);
        total += n;
    }
    Ok((timings, total))
}
fn run(c: Case, b: Backend, dir: &str) -> Result<String> {
    if c.profile == "opus" && c.mode == OpusMode::Full && dir == "encode" {
        return Err("unsupported: full mode is decode-only".into());
    }
    if c.profile == "opus" && b == Backend::NativeRust && dir == "encode" && c.mode == OpusMode::Voice && c.rate < 16000 {
        return Err("unsupported: voice encoder PCM rate must be 16/24/48kHz".into());
    }
    let generator = if c.mode == OpusMode::Full {
        Case {
            mode: OpusMode::Voice,
            ..c
        }
    } else {
        c
    };
    let (reference, _, _) = packets(generator, Backend::C)?;
    let decoder_quality;
    let mut extra = String::new();
    let (mut timings, count, init) = if dir == "encode" {
        let (encoded, source, init) = packets(c, b)?;
        let decoded = decode_packets(c, Backend::C, &encoded).map_err(|e| format!("C cross-decode: {e}"))?;
        let native = decode_packets(c, Backend::NativeRust, &encoded).map_err(|e| format!("Rust cross-decode: {e}"))?;
        decoder_quality = validate_decoded(&decoded, &native, c.ch as usize, c.samples())?;
        let (delay, snr, rms) = signal(&source, &decoded, c.ch as usize, c.samples());
        finite_metric("encoder SNR", snr)?;
        finite_metric("decoded RMS", rms)?;
        let bytes = encoded.iter().map(Vec::len).sum::<usize>() as f64 / encoded.len() as f64;
        let toc = toc_histogram(&encoded, c.profile == "opus");
        extra = format!(
            "{bytes:.3}\t{:.3}\t{toc}\t{delay}\t{snr:.3}\t{rms:.3}",
            bytes * 8.0 * c.rate as f64 / c.asbd().frames_per_packet as f64
        );
        let mut enc = c.encoder(b)?;
        let inputs: Vec<_> = (0..16).map(|i| pcm(c, i)).collect();
        let mut out = vec![0; 16384];
        let mut idx = 0;
        let (times, n) = measure(|| {
            let input = &inputs[idx % inputs.len()];
            idx += 1;
            let (bytes, used) = enc
                .encode(black_box(input), black_box(&mut out))
                .map_err(|e| e.to_string())?;
            if used != input.len() {
                return Err("partial encode in timed loop".into());
            }
            Ok(bytes)
        })?;
        (times, n, init)
    } else {
        let decoded = decode_packets(c, b, &reference)?;
        let c_pcm = decode_packets(c, Backend::C, &reference)?;
        decoder_quality = validate_decoded(&c_pcm, &decoded, c.ch as usize, c.samples())?;
        if !decoded.iter().any(|&x| x != 0) {
            return Err("all-zero decoded mixed signal".into());
        }
        let start = Instant::now();
        let mut dec = c.decoder(b)?;
        let init = start.elapsed().as_secs_f64() * 1e6;
        let mut out = vec![0; c.samples() * 6];
        let mut idx = 0;
        let (times, n) = measure(|| {
            let packet = &reference[idx % reference.len()];
            idx += 1;
            let (n, used) = dec
                .decode(black_box(packet), black_box(&mut out))
                .map_err(|e| e.to_string())?;
            if n != c.samples() || used != packet.len() {
                return Err("decode count in timed loop".into());
            }
            black_box(&out[..n]);
            Ok(n)
        })?;
        (times, n, init)
    };
    let series = timings
        .iter()
        .map(|x| format!("{x:.6}"))
        .collect::<Vec<_>>()
        .join(",");
    timings.sort_by(f64::total_cmp);
    if dir == "decode" {
        extra = format!("na\tna\t{}\tna\tna\tna", toc_histogram(&reference, c.profile == "opus"));
    }
    Ok(format!(
        "ok\t{:.6}\t{:.6}\t{:.6}\t{:.3}\t{count}\t{extra}\t{series}\t{}\t{:.3}",
        timings[3], timings[0], timings[6], init, decoder_quality.0, decoder_quality.1
    ))
}
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--clock") {
        for _ in 0..3 {
            let t = Instant::now();
            std::thread::sleep(Duration::from_millis(20));
            let us = t.elapsed().as_micros();
            println!("clock_us\t{us}");
            assert!((15000..200000).contains(&us));
        }
        return;
    }
    let all = cases();
    if args.first().map(String::as_str) == Some("--pcm-check") {
        println!("index\trate\tchannels\thash\tmin\tmax");
        for (i, c) in all.iter().enumerate() {
            let (hash, low, high) = pcm_fingerprint(*c);
            println!("{i}\t{}\t{}\t{hash:016x}\t{low}\t{high}", c.rate, c.ch);
            assert!(low < 0 && high > 0, "degenerate mixed PCM");
        }
        return;
    }
    if args.first().map(String::as_str) == Some("--list") {
        for (i, c) in all.iter().enumerate() {
            println!("{i}\t{}\t{}\t{}\t{:?}\t{}", c.profile, c.rate, c.ch, c.mode, c.complexity);
        }
        return;
    }
    println!(
        "index\tprofile\trate\tchannels\tmode\tcomplexity\tdirection\tbackend\tstatus\tmedian_us\tmin_us\tmax_us\tinit_us\titerations\tpacket_bytes\tbitrate\ttoc\tdelay_samples\tsnr_db\tdecoded_rms\tseries_us\tdecoder_delay\tdecoder_snr_db"
    );
    for (i, c) in all.into_iter().enumerate() {
        if !args.is_empty() && !args.iter().any(|s| s.parse::<usize>() == Ok(i)) {
            continue;
        }
        for dir in ["encode", "decode"] {
            for b in [Backend::C, Backend::NativeRust] {
                let result = std::panic::catch_unwind(|| run(c, b, dir));
                let row = match result {
                    Ok(Ok(row)) => row,
                    Ok(Err(e)) => format!("error:{}", e.replace(['\t', '\n'], " ")),
                    Err(_) => "panic".into(),
                };
                println!(
                    "{i}\t{}\t{}\t{}\t{:?}\t{}\t{dir}\t{b:?}\t{row}",
                    c.profile, c.rate, c.ch, c.mode, c.complexity
                );
                std::io::stdout().flush().unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signal_scoring_detects_right_channel_corruption() {
        let input: Vec<i16> = (0..2000)
            .map(|i| if i % 2 == 0 { 1000 } else { 2000 })
            .collect();
        let mut broken = input.clone();
        for i in (1..broken.len()).step_by(2) {
            broken[i] = 0;
        }
        assert!(signal(&input, &broken, 2, 16).1 < 10.0);
    }
    #[test]
    fn decoder_validation_rejects_nonzero_wrong_pcm() {
        let reference: Vec<i16> = (0..2000)
            .map(|i| if i % 2 == 0 { 1000 } else { -1000 })
            .collect();
        let wrong = vec![700; 2000];
        assert!(validate_decoded(&reference, &wrong, 1, 16).is_err());
        assert!(validate_decoded(&reference, &reference, 1, 16).unwrap().1 > 100.0);
    }
}

#[cfg(test)]
mod metric_regression {
    use super::*;
    #[test]
    fn nonfinite_quality_cannot_validate_a_timing_row() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(finite_metric("quality", value).is_err());
        }
        assert!(finite_metric("quality", -12.0).is_ok());
    }
}
