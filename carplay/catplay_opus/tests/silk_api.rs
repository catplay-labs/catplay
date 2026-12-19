use catplay_opus::silk;

#[test]
fn speech_encoder_rejects_bad_buffers_without_advancing_state() {
    let mut enc = silk::Encoder::new(Default::default()).unwrap();
    let mut control = enc.clone();
    let input = [700_i16; 480];
    let mut got = [0_u8; 60];
    let mut expected = [0_u8; 60];
    assert_eq!(enc.encode(&input[..479], &mut got), Err(silk::EncoderError::InvalidFrameLength));
    assert_eq!(enc.encode(&input, &mut got[..59]), Err(silk::EncoderError::OutputTooSmall));
    let n = enc.encode(&input, &mut got).unwrap();
    let m = control.encode(&input, &mut expected).unwrap();
    assert_eq!(n, m);
    assert_eq!(&got[..n], &expected[..m]);
}
