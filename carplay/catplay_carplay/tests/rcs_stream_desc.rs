use catplay_carplay::msg::*;
use catplay_rcs::protocol::IAP_DATASTREAM_UUID;
use serde_json::json;

fn wire_value(value: &impl serde::Serialize) -> serde_json::Value {
    let mut bytes = Vec::new();
    catplay_plist::to_writer_binary(&mut bytes, value).unwrap();
    catplay_plist::from_bytes(&bytes).unwrap()
}

#[test]
fn synthetic_type130_without_connection_id_and_signed_seed_decodes() {
    let input = json!({
        "controlType":2,"channelID":"02:00:00:00:00:01-RCS-1",
        "seed":-0x0123_4567_89ab_cdef_i64,"clientUUID":"00000000-0000-4000-8000-000000000001",
        "type":130,"wantsDedicatedSocket":true,"sendMessageAsIs":true,"clientTypeUUID":IAP_DATASTREAM_UUID,
    });
    let mut bplist = Vec::new();
    catplay_plist::to_writer_binary(&mut bplist, &input).unwrap();
    for stream in [
        serde_json::from_value::<StreamDescription>(input).unwrap(),
        catplay_plist::from_bytes(&bplist).unwrap(),
    ] {
        let StreamDescription::Data(stream) = stream else {
            panic!("type130 must decode as Data")
        };
        assert_eq!(stream.stream_type, StreamType::Data);
        assert_eq!(stream.seed, 0xfedc_ba98_7654_3211);
        assert_eq!(stream.stream_connection_id, None);
        assert_eq!(stream.control_type, Some(2));
    }
}

#[test]
fn data_variant_precedes_screen_even_when_connection_id_is_supplied() {
    let stream: StreamDescription = serde_json::from_value(json!({
        "type":130,"clientTypeUUID":IAP_DATASTREAM_UUID,"seed":-1,"streamConnectionID":-2,
    }))
    .unwrap();
    let StreamDescription::Data(stream) = stream else {
        panic!("data descriptor was mistaken for screen")
    };
    assert_eq!(stream.seed, u64::MAX);
    assert_eq!(stream.stream_connection_id, Some(u64::MAX - 1));
}

#[test]
fn data_response_matches_diplay_and_only_echoes_supplied_connection_id() {
    let response = StreamDescriptionDataResponse::new(54321, None);
    assert_eq!(wire_value(&response), json!({"type":130,"streamID":1,"dataPort":54321}));
    assert_eq!(
        wire_value(&StreamDescriptionDataResponse::new(54321, Some(u64::MAX))),
        json!({"type":130,"streamID":1,"dataPort":54321,"streamConnectionID":-1})
    );
    assert_eq!(
        wire_value(&StreamDescriptionDataResponse::new(54321, Some(0))),
        json!({"type":130,"streamID":1,"dataPort":54321,"streamConnectionID":0})
    );
}

#[test]
fn existing_audio_and_screen_responses_keep_their_wire_fields() {
    let audio = StreamDescriptionResponse::new_audio(StreamType::MainAudio, u64::MAX, 1001, 1002, false, true);
    assert_eq!(
        wire_value(&audio),
        json!({
            "dataPort":1001,"type":100,"streamConnectionID":-1,"controlPort":1002,
            "supportsRTPPacketRedundancy":false,"supportsHighAccuracyTimestamps":true,
        })
    );
    let screen = StreamDescriptionResponse::new_screen(StreamType::Screen, 1003);
    assert_eq!(
        wire_value(&screen),
        json!({
            "dataPort":1003,"type":110,"streamConnectionID":0,
            "supportsRTPPacketRedundancy":false,"supportsHighAccuracyTimestamps":false,
        })
    );
}

#[test]
fn audio_response_without_connection_id_still_deserializes() {
    let response: StreamDescriptionResponse = serde_json::from_value(json!({"dataPort":65526,"type":100})).unwrap();
    assert_eq!(response.data_port, 65526);
    assert_eq!(response.stream_type, StreamType::MainAudio);
    assert_eq!(response.stream_connection_id, 0);
}

fn audio_descriptor(category: &str, input: Option<serde_json::Value>, stream_type: u8, port: Option<u16>) -> serde_json::Value {
    let mut value = json!({
        "type":stream_type,"streamConnectionID":1,"audioFormat":16,
        "audioLatencyMs":100,"audioType":category,
    });
    if let Some(port) = port {
        value["dataPort"] = json!(port);
    }
    if let Some(input) = input {
        value["input"] = input;
    }
    value
}

fn decoded_audio(value: serde_json::Value) -> [StreamDescriptionAudio; 4] {
    let mut bytes = Vec::new();
    catplay_plist::to_writer_binary(&mut bytes, &value).unwrap();
    let direct = serde_json::from_value(value.clone()).unwrap();
    let from_setup = [
        serde_json::from_value::<StreamDescription>(value).unwrap(),
        catplay_plist::from_bytes::<StreamDescription>(&bytes).unwrap(),
    ]
    .map(|stream| match stream {
        StreamDescription::Audio(stream) => stream,
        other => panic!("audio SETUP must decode as Audio: {other:?}"),
    });
    let [json_setup, bplist_setup] = from_setup;
    [direct, catplay_plist::from_bytes(&bytes).unwrap(), json_setup, bplist_setup]
}

#[test]
fn app_audio_preserves_missing_and_explicit_boolean_or_integer_input() {
    for category in ["default", "compatibility"] {
        for (input, stored, duplex) in [
            (None, None, true),
            (Some(json!(false)), Some(false), false),
            (Some(json!(0)), Some(false), false),
            (Some(json!(true)), Some(true), true),
            (Some(json!(1)), Some(true), true),
        ] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert_eq!(stream.input, stored, "category={category}");
                assert_eq!(stream.is_duplex(), duplex, "category={category}, input={stored:?}");
                let encoded = wire_value(&stream);
                assert_eq!(encoded.get("input").cloned(), stored.map(serde_json::Value::Bool));
            }
        }
    }
}

#[test]
fn microphone_requires_main_audio_and_valid_uplink_port_even_with_explicit_input() {
    for category in ["default", "compatibility", "telephony", "speechRecognition"] {
        for input in [None, Some(json!(true))] {
            for (stream_type, port) in [
                (100, None),
                (100, Some(0)),
                (101, Some(50000)),
                (102, Some(50000)),
                (96, Some(50000)),
            ] {
                for stream in decoded_audio(audio_descriptor(category, input.clone(), stream_type, port)) {
                    assert!(!stream.is_duplex(), "category={category}, type={stream_type}, port={port:?}");
                }
            }
        }
        for port in [1, u16::MAX] {
            for stream in decoded_audio(audio_descriptor(category, None, 100, Some(port))) {
                assert!(stream.is_duplex());
            }
        }
    }
}

#[test]
fn telephony_and_siri_request_input_with_a_valid_port_regardless_of_input_flag() {
    for category in ["telephony", "speechRecognition"] {
        for input in [None, Some(json!(false)), Some(json!(0)), Some(json!(true))] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert!(stream.is_duplex());
            }
        }
    }
}

#[test]
fn media_and_alerts_never_request_microphone() {
    for category in ["media", "alert"] {
        for input in [None, Some(json!(true)), Some(json!(false))] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert!(!stream.is_duplex());
            }
        }
    }
}

#[test]
fn out_of_range_uplink_ports_fail_descriptor_decoding() {
    for port in [-1, 65536] {
        let mut value = audio_descriptor("default", None, 100, None);
        value["dataPort"] = json!(port);
        assert!(serde_json::from_value::<StreamDescriptionAudio>(value.clone()).is_err());
        let mut bytes = Vec::new();
        catplay_plist::to_writer_binary(&mut bytes, &value).unwrap();
        assert!(catplay_plist::from_bytes::<StreamDescriptionAudio>(&bytes).is_err());
    }
}
