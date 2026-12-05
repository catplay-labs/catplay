use catplay_carplay::msg::{DisplayFeature, InfoMessageResponse, PrimaryInputDevice, StreamType};
use catplay_plist::PlistSerializable;

#[test]
fn decodes_audi_mib2_info() {
    // First GET /info response in catplay-labs/catplay#72, with a one-byte placeholder for the OEM icon.
    let info = InfoMessageResponse::pdecode(include_bytes!("fixtures/audi-mib2-info.bplist")).unwrap();
    assert_eq!(info.model, "AUDI 4265");
    assert!(
        info.audio_formats
            .iter()
            .any(|format| format.stream_type == StreamType::BufferedAudio)
    );
    let [main, cluster] = info.displays.as_slice() else {
        panic!("expected the main display and instrument cluster");
    };
    assert_eq!((main.width_pixels, main.height_pixels), (1024, 480));
    assert_eq!(main.features, DisplayFeature::KNOBS);
    assert_eq!(main.primary_input_device, Some(PrimaryInputDevice::Unknown));
    assert_eq!((cluster.width_pixels, cluster.height_pixels), (1440, 542));
    assert!(cluster.features.is_empty());
    assert_eq!(cluster.stream_type, Some(StreamType::AltScreen));
    assert_eq!(cluster.initial_view_area, Some(2));
    assert_eq!(cluster.view_areas.as_ref().unwrap().len(), 3);
}
