use catplay_audio::{
    AudioStreamBasicDescription,
    codec::{
        AudioDecoder, AudioDecoderFactory, AudioEncoder, AudioEncoderFactory,
        pcm::{PcmDecoder, PcmEncoder},
    },
};

#[repr(align(16))]
struct Aligned<T>(T);

#[test]
fn pcm16_be_respects_sample_boundaries_and_slice_offsets() {
    let format = AudioStreamBasicDescription::fill_pcm(48000, 16, 16, 2, false);
    let mut encoder = PcmEncoder::new(format, format).unwrap();
    let mut decoder = PcmDecoder::new(format).unwrap();
    let input = Aligned(std::array::from_fn::<_, 712, _>(|i| (i as u16).wrapping_mul(40503) as i16));
    let mut encoded = Aligned([0u8; 1424]);
    let mut decoded = Aligned([0i16; 712]);

    // Exercise whole RTP packets, tails of each vector size, and buffers
    // aligned for i16 but not for u32. Leave a dangling byte on the wire.
    for n in (0..=65).chain([351, 352, 353, 703, 704, 705]) {
        for a in 0..2 {
            let samples = &input.0[a..a + n];
            let expected: Vec<_> = samples.iter().flat_map(|s| s.to_be_bytes()).collect();
            for b in 0..4 {
                encoded.0.fill(0x55);
                let bytes = &mut encoded.0[b..b + 2 * n + 1];
                assert_eq!(encoder.encode(&input.0[a..], bytes).unwrap(), (n * 2, n));
                assert_eq!(&bytes[..2 * n], expected);
                assert_eq!(bytes[2 * n], 0x55);
                decoded.0.fill(-1);
                assert_eq!(decoder.decode(bytes, &mut decoded.0[a..]).unwrap(), (n, n * 2));
                assert_eq!(&decoded.0[a..a + n], samples);
                assert_eq!(decoded.0[a + n], -1);
                assert!(encoded.0[..b].iter().all(|&x| x == 0x55));
                assert!(decoded.0[..a].iter().all(|&x| x == -1));
            }
        }
    }
}
