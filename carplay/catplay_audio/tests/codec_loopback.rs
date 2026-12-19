use catplay_audio::{
    AudioCodec, AudioStreamBasicDescription,
    codec::{
        AudioDecoder, AudioDecoderFactory, AudioEncoder, AudioEncoderFactory,
        runtime::{AudioDecoderDispatch, AudioEncoderDispatch},
    },
};

const SAMPLE_RATE: u32 = 48_000;
const FRAMES: usize = 32;

#[test]
fn runtime_support_matches_features() {
    assert!(AudioEncoderDispatch::has_runtime_support(AudioCodec::LinearPcm));
    assert!(AudioDecoderDispatch::has_runtime_support(AudioCodec::LinearPcm));
    assert_eq!(
        AudioEncoderDispatch::has_runtime_support(AudioCodec::Mpeg4Aac),
        cfg!(any(feature = "aac_enc", feature = "rust_aac_enc"))
    );
    assert_eq!(
        AudioDecoderDispatch::has_runtime_support(AudioCodec::Mpeg4Aac),
        cfg!(any(feature = "aac_dec", feature = "rust_aac_dec"))
    );
    assert_eq!(
        AudioEncoderDispatch::has_runtime_support(AudioCodec::Opus),
        cfg!(any(feature = "opus_enc", feature = "rust_opus_enc"))
    );
    assert_eq!(
        AudioDecoderDispatch::has_runtime_support(AudioCodec::Opus),
        cfg!(any(feature = "opus_dec", feature = "rust_opus_dec"))
    );
    assert_eq!(
        AudioDecoderDispatch::has_runtime_support(AudioCodec::AppleLossless),
        cfg!(feature = "alac")
    );
}

fn pcm_frame(samples: usize) -> Vec<i16> {
    (0..samples)
        .map(|index| {
            let phase = (index % 480) as i32;
            ((phase - 240) * 96) as i16
        })
        .collect()
}

fn round_trip(encoded: AudioStreamBasicDescription) {
    let codec = encoded.format;
    let input = AudioStreamBasicDescription::fill_pcm(encoded.sample_rate, 16, 16, encoded.channels(), false);
    let mut encoder = AudioEncoderDispatch::new(input, encoded).expect("create encoder");
    let output = encoder.output_type();
    let pcm = pcm_frame(output.frames_per_packet as usize * usize::from(input.channels()));
    let mut packets = Vec::new();
    let mut packet_buffer = vec![0u8; 16 * 1024];

    for _ in 0..FRAMES {
        let (written, consumed) = encoder
            .encode(&pcm, &mut packet_buffer)
            .expect("encode frame");
        assert_eq!(consumed, pcm.len(), "encoder did not consume the complete PCM frame");
        if written > 0 {
            packets.push(packet_buffer[..written].to_vec());
        }
    }
    assert!(!packets.is_empty(), "{codec:?} encoder produced no packets");

    let mut decoder = AudioDecoderDispatch::new(output).expect("create decoder");
    let mut decoded = vec![0i16; pcm.len() * 4];
    let mut decoded_frames = 0;
    for packet in &packets {
        let (written, consumed) = decoder.decode(packet, &mut decoded).expect("decode packet");
        assert_eq!(consumed, packet.len(), "{codec:?} decoder did not consume a complete packet");
        assert!(written > 0, "{codec:?} decoder produced no PCM samples");
        if codec == AudioCodec::LinearPcm {
            assert_eq!(&decoded[..written], pcm.as_slice());
        }
        decoded_frames += 1;
    }
    assert!(decoded_frames > 0);
}

#[test]
fn pcm_encode_decode_loopback() {
    round_trip(AudioStreamBasicDescription::fill_pcm(SAMPLE_RATE, 16, 16, 2, false));
}

#[cfg(all(
    any(feature = "aac_enc", feature = "rust_aac_enc"),
    any(feature = "aac_dec", feature = "rust_aac_dec")
))]
#[test]
fn aac_lc_encode_decode_loopback() {
    round_trip(AudioStreamBasicDescription::fill_aac_lc(SAMPLE_RATE, 2));
}

#[cfg(all(
    any(feature = "aac_enc", feature = "rust_aac_enc"),
    any(feature = "aac_dec", feature = "rust_aac_dec")
))]
#[test]
fn aac_eld_encode_decode_loopback() {
    round_trip(AudioStreamBasicDescription::fill_aac_eld(SAMPLE_RATE, 2));
}

#[cfg(all(
    any(feature = "opus_enc", feature = "rust_opus_enc"),
    any(feature = "opus_dec", feature = "rust_opus_dec")
))]
#[test]
fn opus_mono_encode_decode_loopback() {
    round_trip(AudioStreamBasicDescription::fill_opus(SAMPLE_RATE, 1));
}

#[cfg(all(feature = "opus_enc", feature = "opus_dec"))]
#[test]
fn opus_encode_decode_loopback() {
    round_trip(AudioStreamBasicDescription::fill_opus(SAMPLE_RATE, 2));
}
