//! Frozen independently verified packets: no regeneration or native compiler.
#![cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "arm",
    target_arch = "aarch64",
    target_arch = "mips",
    target_arch = "riscv32",
    target_arch = "riscv64"
))]
use catplay_aac::decoder::{DecodeError, Decoder, DecoderScratch};

#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
const FIXTURE: &str = include_str!("data/arm_q15.txt");
#[cfg(target_arch = "mips")]
const FIXTURE: &str = include_str!("data/mips_q31.txt");
#[cfg(not(any(target_arch = "arm", target_arch = "aarch64", target_arch = "mips")))]
const FIXTURE: &str = include_str!("data/generic_q15.txt");

fn hex(text: &str) -> Vec<u8> {
    assert_eq!(text.len() % 2, 0);
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}
fn hash(pcm: &[i16]) -> u32 {
    pcm.iter()
        .flat_map(|x| x.to_le_bytes())
        .fold(2166136261u32, |h, x| (h ^ u32::from(x)).wrapping_mul(16777619))
}

#[test]
fn frozen_lc_eld_packets_decode_to_independently_verified_pcm() {
    let mut decoder = None;
    let mut work = DecoderScratch::new();
    let mut pcm = [0i16; 2048];
    let mut frames = 0;
    let mut streams = 0;
    let mut nonzero = 0;
    for row in FIXTURE.lines() {
        let mut fields = row.split_whitespace();
        match fields.next().unwrap() {
            "FDK_RESET" => {
                decoder = Some(Decoder::from_asc(&hex(fields.next().unwrap())).unwrap());
                streams += 1;
            }
            "FDK_TRACE" => {
                let expected_samples = fields.next().unwrap().parse::<usize>().unwrap();
                let expected_hash = u32::from_str_radix(fields.next().unwrap(), 16).unwrap();
                let packet = hex(fields.next().unwrap());
                let count = decoder
                    .as_mut()
                    .unwrap()
                    .decode(&packet, &mut pcm, &mut work)
                    .unwrap();
                assert_eq!(count, expected_samples);
                assert_eq!(hash(&pcm[..count]), expected_hash, "stream={streams},frame={frames}");
                nonzero += pcm[..count].iter().any(|&x| x != 0) as usize;
                frames += 1;
            }
            _ => panic!("unknown fixture record"),
        }
    }
    assert_eq!((streams, frames), (4, 32));
    assert!(nonzero >= 16);
}

#[test]
fn rejected_truncation_and_small_output_leave_decoder_history_unchanged() {
    let rows: Vec<_> = FIXTURE.lines().collect();
    let asc = hex(rows[0].split_whitespace().nth(1).unwrap());
    let mut actual = Decoder::from_asc(&asc).unwrap();
    let mut clean = Decoder::from_asc(&asc).unwrap();
    let mut work = DecoderScratch::new();
    let mut out = [0i16; 2048];
    let mut expected = [0i16; 2048];
    for row in &rows[1..9] {
        let packet = hex(row.split_whitespace().nth(3).unwrap());
        for length in 0..packet.len() - 1 {
            assert!(
                actual
                    .decode(&packet[..length], &mut out, &mut work)
                    .is_err()
            );
        }
        assert_eq!(actual.decode(&packet, &mut [], &mut work), Err(DecodeError::BufferTooSmall));
        let count = actual.decode(&packet, &mut out, &mut work).unwrap();
        clean.decode(&packet, &mut expected, &mut work).unwrap();
        assert_eq!(&out[..count], &expected[..count]);
    }
}
