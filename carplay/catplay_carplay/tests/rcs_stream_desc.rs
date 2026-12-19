use catplay_carplay::msg::*;
use catplay_plist::{Dictionary, Encode, Value, from_bytes, from_value, to_writer_binary};
use catplay_rcs::protocol::IAP_DATASTREAM_UUID;

fn wire_value(value: &impl Encode) -> Value {
    let mut bytes = Vec::new();
    to_writer_binary(&mut bytes, value).unwrap();
    from_bytes(&bytes).unwrap()
}

fn dict(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Dictionary(Dictionary::from_iter(entries))
}

#[test]
fn synthetic_type130_without_connection_id_and_signed_seed_decodes() {
    let input = dict([
        ("controlType", Value::from(2u64)),
        ("channelID", Value::from("02:00:00:00:00:01-RCS-1")),
        ("seed", Value::from(-0x0123_4567_89ab_cdef_i64)),
        ("clientUUID", Value::from("00000000-0000-4000-8000-000000000001")),
        ("type", Value::from(130u64)),
        ("wantsDedicatedSocket", Value::Boolean(true)),
        ("sendMessageAsIs", Value::Boolean(true)),
        ("clientTypeUUID", Value::from(IAP_DATASTREAM_UUID)),
    ]);
    let mut bplist = Vec::new();
    to_writer_binary(&mut bplist, &input).unwrap();
    for stream in [
        from_value::<StreamDescription>(&input).unwrap(),
        from_bytes::<StreamDescription>(&bplist).unwrap(),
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
    let input = dict([
        ("type", Value::from(130u64)),
        ("clientTypeUUID", Value::from(IAP_DATASTREAM_UUID)),
        ("seed", Value::from(-1i64)),
        ("streamConnectionID", Value::from(-2i64)),
    ]);
    let mut bplist = Vec::new();
    to_writer_binary(&mut bplist, &input).unwrap();
    for stream in [
        from_value::<StreamDescription>(&input).unwrap(),
        from_bytes::<StreamDescription>(&bplist).unwrap(),
    ] {
        let StreamDescription::Data(stream) = stream else {
            panic!("data descriptor was mistaken for screen")
        };
        assert_eq!(stream.seed, u64::MAX);
        assert_eq!(stream.stream_connection_id, Some(u64::MAX - 1));
    }
}

#[test]
fn data_response_matches_diplay_and_only_echoes_supplied_connection_id() {
    let response = StreamDescriptionDataResponse::new(54321, None);
    assert_eq!(
        wire_value(&response),
        dict([
            ("type", Value::from(130u64)),
            ("streamID", Value::from(1u64)),
            ("dataPort", Value::from(54321u64)),
        ])
    );
    assert_eq!(
        wire_value(&StreamDescriptionDataResponse::new(54321, Some(u64::MAX))),
        dict([
            ("type", Value::from(130u64)),
            ("streamID", Value::from(1u64)),
            ("dataPort", Value::from(54321u64)),
            ("streamConnectionID", Value::from(-1i64)),
        ])
    );
    assert_eq!(
        wire_value(&StreamDescriptionDataResponse::new(54321, Some(0))),
        dict([
            ("type", Value::from(130u64)),
            ("streamID", Value::from(1u64)),
            ("dataPort", Value::from(54321u64)),
            ("streamConnectionID", Value::from(0i64)),
        ])
    );
}

#[test]
fn existing_audio_and_screen_responses_keep_their_wire_fields() {
    let audio = StreamDescriptionResponse::new_audio(StreamType::MainAudio, u64::MAX, 1001, 1002, false, true);
    assert_eq!(
        wire_value(&audio),
        dict([
            ("dataPort", Value::from(1001u64)),
            ("type", Value::from(100u64)),
            ("streamConnectionID", Value::from(-1i64)),
            ("controlPort", Value::from(1002u64)),
            ("supportsRTPPacketRedundancy", Value::Boolean(false)),
            ("supportsHighAccuracyTimestamps", Value::Boolean(true)),
        ])
    );
    let screen = StreamDescriptionResponse::new_screen(StreamType::Screen, 1003);
    assert_eq!(
        wire_value(&screen),
        dict([
            ("dataPort", Value::from(1003u64)),
            ("type", Value::from(110u64)),
            ("streamConnectionID", Value::from(0i64)),
            ("supportsRTPPacketRedundancy", Value::Boolean(false)),
            ("supportsHighAccuracyTimestamps", Value::Boolean(false)),
        ])
    );
}

#[test]
fn audio_response_without_connection_id_still_deserializes() {
    let input = dict([
        ("dataPort", Value::from(65526u64)),
        ("type", Value::from(100u64)),
    ]);
    let mut bplist = Vec::new();
    to_writer_binary(&mut bplist, &input).unwrap();
    for response in [
        from_value::<StreamDescriptionResponse>(&input).unwrap(),
        from_bytes::<StreamDescriptionResponse>(&bplist).unwrap(),
    ] {
        assert_eq!(response.data_port, 65526);
        assert_eq!(response.stream_type, StreamType::MainAudio);
        assert_eq!(response.stream_connection_id, 0);
    }
}

fn audio_descriptor(category: &str, input: Option<Value>, stream_type: u8, port: Option<u16>) -> Value {
    let mut fields = Dictionary::from_iter([
        ("type", Value::from(u64::from(stream_type))),
        ("streamConnectionID", Value::from(1u64)),
        ("audioFormat", Value::from(16u64)),
        ("audioLatencyMs", Value::from(100u64)),
        ("audioType", Value::from(category)),
    ]);
    if let Some(port) = port {
        fields.insert("dataPort".into(), Value::from(u64::from(port)));
    }
    if let Some(input) = input {
        fields.insert("input".into(), input);
    }
    Value::Dictionary(fields)
}

fn decoded_audio(value: Value) -> [StreamDescriptionAudio; 4] {
    let mut bytes = Vec::new();
    to_writer_binary(&mut bytes, &value).unwrap();
    let direct = from_value(&value).unwrap();
    let from_setup = [
        from_value::<StreamDescription>(&value).unwrap(),
        from_bytes::<StreamDescription>(&bytes).unwrap(),
    ]
    .map(|stream| match stream {
        StreamDescription::Audio(stream) => stream,
        other => panic!("audio SETUP must decode as Audio: {other:?}"),
    });
    let [value_setup, bplist_setup] = from_setup;
    [direct, from_bytes(&bytes).unwrap(), value_setup, bplist_setup]
}

#[test]
fn app_audio_preserves_missing_and_explicit_boolean_or_integer_input() {
    for category in ["default", "compatibility"] {
        for (input, stored, duplex) in [
            (None, None, true),
            (Some(Value::Boolean(false)), Some(false), false),
            (Some(Value::from(0i64)), Some(false), false),
            (Some(Value::Boolean(true)), Some(true), true),
            (Some(Value::from(1i64)), Some(true), true),
        ] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert_eq!(stream.input, stored, "category={category}");
                assert_eq!(stream.is_duplex(), duplex, "category={category}, input={stored:?}");
                let encoded = wire_value(&stream);
                assert_eq!(
                    encoded.as_dictionary().unwrap().get("input").cloned(),
                    stored.map(Value::Boolean)
                );
            }
        }
    }
}

#[test]
fn microphone_requires_main_audio_and_valid_uplink_port_even_with_explicit_input() {
    for category in ["default", "compatibility", "telephony", "speechRecognition"] {
        for input in [None, Some(Value::Boolean(true))] {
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
        for input in [
            None,
            Some(Value::Boolean(false)),
            Some(Value::from(0i64)),
            Some(Value::Boolean(true)),
        ] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert!(stream.is_duplex());
            }
        }
    }
}

#[test]
fn media_and_alerts_never_request_microphone() {
    for category in ["media", "alert"] {
        for input in [None, Some(Value::Boolean(true)), Some(Value::Boolean(false))] {
            for stream in decoded_audio(audio_descriptor(category, input, 100, Some(50000))) {
                assert!(!stream.is_duplex());
            }
        }
    }
}

#[test]
fn out_of_range_uplink_ports_fail_descriptor_decoding() {
    for port in [-1i64, 65536] {
        let mut value = audio_descriptor("default", None, 100, None);
        value
            .as_dictionary_mut()
            .unwrap()
            .insert("dataPort".into(), Value::from(port));
        assert!(from_value::<StreamDescriptionAudio>(&value).is_err());
        let mut bytes = Vec::new();
        to_writer_binary(&mut bytes, &value).unwrap();
        assert!(from_bytes::<StreamDescriptionAudio>(&bytes).is_err());
    }
}
