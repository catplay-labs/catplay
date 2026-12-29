use catplay_carplay::{
    modes::{AppStateEnum, ChangeModes, ResourceID, ResourceTransferPriority, SpeechMode},
    msg::InfoMessageResponse,
};
use catplay_plist::{PlistSerializable, Value, from_bytes, to_writer_binary};

// VW MIB2 Std (AirTunes/210.81), with shortened Data and anonymized MAC addresses.
const INFO: &[u8] = include_bytes!("fixtures/vw-mib2-info.bplist");

#[test]
fn decodes_vw_mib2_info() {
    let info = InfoMessageResponse::pdecode(INFO).unwrap();
    assert_eq!(info.manufacturer, "VWAG_VOLKSWAGEN");
    assert_eq!(info.model, "VW");
    assert_eq!(info.firmware_revision, "1769");
    assert_eq!(info.hardware_revision, "0x0xb");
    assert_eq!(info.audio_formats.len(), 2);
    assert_eq!(info.audio_latencies.len(), 6);
    assert_eq!(info.hid_devices.len(), 3);
    assert_eq!((info.displays[0].width_pixels, info.displays[0].height_pixels), (800, 480));

    let modes: ChangeModes = info.modes;
    assert_eq!(modes.app_states.len(), 3);
    assert_eq!(modes.app_states[1].app_state_id, AppStateEnum::Speech);
    assert_eq!(modes.app_states[1].speech_mode, Some(SpeechMode::None));
    assert_eq!(modes.resources.len(), 2);
    assert_eq!(modes.resources[0].resource_id, ResourceID::MainScreen);
    assert_eq!(modes.resources[1].resource_id, ResourceID::MainAudio);
    assert_eq!(modes.resources[1].transfer_priority, Some(ResourceTransferPriority::UserInitiated));
}

#[test]
fn accepts_both_revision_types_but_writes_strings() {
    let Value::Dictionary(mut info) = from_bytes::<Value>(INFO).unwrap() else {
        panic!("expected a dictionary");
    };
    info.insert("firmwareRevision".into(), "legacy-firmware".into());
    info.insert("hardwareRevision".into(), (-1i64).into());
    let mut wire = Vec::new();
    to_writer_binary(&mut wire, &info).unwrap();
    let decoded = InfoMessageResponse::pdecode(&wire).unwrap();
    assert_eq!(decoded.firmware_revision, "legacy-firmware");
    assert_eq!(decoded.hardware_revision, "-1");

    let Value::Dictionary(encoded) = from_bytes::<Value>(&decoded.pencode().unwrap()).unwrap() else {
        panic!("expected a dictionary");
    };
    assert_eq!(encoded.get("firmwareRevision").and_then(Value::as_string), Some("legacy-firmware"));
    assert_eq!(encoded.get("hardwareRevision").and_then(Value::as_string), Some("-1"));
}
