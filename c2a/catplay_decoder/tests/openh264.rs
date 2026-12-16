#![cfg(feature = "openh264")]
use catplay_decoder::{DecodedPicture, H264Decoder, OpenH264Decoder};
use catplay_yuv::YuvShadowBuffer;
use openh264::{
    OpenH264API,
    encoder::{Encoder, EncoderConfig, RateControlMode},
    formats::YUVSlices,
};

#[test]
fn adapter_retains_state_for_bare_parameter_sets_and_idr_p_slices() {
    let mut source = Encoder::with_api_config(
        OpenH264API::from_source(),
        EncoderConfig::new()
            .skip_frames(false)
            .rate_control_mode(RateControlMode::Off)
            .scene_change_detect(false)
            .num_threads(1),
    )
    .unwrap();
    let mut decoder = OpenH264Decoder::new().unwrap();
    let mut frames = Vec::new();
    let mut stream = Vec::new();
    let mut deltas = 0;
    for tick in 0..4 {
        let mut yuv = YuvShadowBuffer::i420(32, 32);
        let [y, u, v] = yuv.yuv_slices_mut();
        for (index, value) in y.iter_mut().enumerate() {
            *value = 30 + ((index + tick * 20) % 160) as u8;
        }
        u.fill(90);
        v.fill(150);
        let bytes = source
            .encode(&YUVSlices::new((y, u, v), (32, 32), (32, 16, 16)))
            .unwrap()
            .to_vec();
        stream.extend_from_slice(&bytes);
        for nal in openh264::nal_units(&bytes) {
            let bare = nal
                .strip_prefix(&[0, 0, 0, 1])
                .or_else(|| nal.strip_prefix(&[0, 0, 1]))
                .unwrap();
            if bare[0] & 31 == 1 {
                deltas += 1;
            }
            let decoded = decoder.decode(bare).unwrap();
            if matches!(bare[0] & 31, 7 | 8) {
                assert!(decoded.is_empty());
            }
            frames.extend(decoded);
        }
    }
    assert_eq!(frames.len(), 4);
    let packets = OpenH264Decoder::new().unwrap().decode(&stream).unwrap();
    assert_eq!(packets.len(), frames.len(), "one packet may contain multiple pictures");
    for (packet, nal) in packets.iter().zip(&frames) {
        assert_eq!(packet.yuv_slices(), nal.yuv_slices());
    }
    assert!(deltas >= 3);
    for picture in &frames {
        assert_eq!(picture.frame().unwrap().dimensions(), (32, 32));
    }
    // Previously returned pictures remain owned and readable after later decode calls.
    assert_ne!(frames[0].yuv_slices()[0], frames[3].yuv_slices()[0]);
}

#[test]
fn two_slice_pictures_match_ffmpeg_reconstruction() {
    // Generated testsrc2 64x64, 4 frames, libx264 baseline, slices=2,
    // keyint=30:min-keyint=30:scenecut=0:bframes=0:threads=1.
    let stream = include_bytes!("fixtures/two_slices.h264");
    let frames = OpenH264Decoder::new().unwrap().decode(stream).unwrap();
    assert_eq!(frames.len(), 4);
    let hashes: Vec<_> = frames
        .iter()
        .map(|frame| {
            let mut crc = crc32fast::Hasher::new();
            for plane in frame.yuv_slices() {
                crc.update(plane);
            }
            crc.finalize()
        })
        .collect();
    // Independent FFmpeg yuv420p reconstruction, in display order.
    assert_eq!(hashes, [0xd878fc42, 0x1d3f1e71, 0xb8a2a951, 0xdfc99e89]);
}
