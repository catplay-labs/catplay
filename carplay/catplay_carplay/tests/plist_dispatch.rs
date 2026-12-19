use catplay_carplay::msg::{Command, CommandError, StreamDescription, StreamType};
use catplay_plist::{CachingSerializer, Dictionary, Value, from_bytes, from_value, to_writer_binary, to_writer_xml};

fn wire(input: &Value) -> [Vec<u8>; 2] {
    let mut binary = Vec::new();
    let mut xml = Vec::new();
    to_writer_binary(&mut binary, input).unwrap();
    to_writer_xml(&mut xml, input).unwrap();
    [binary, xml]
}

#[test]
fn command_failures_keep_the_dispatch_stage() {
    let cases = [
        (Dictionary::new(), "missing"),
        (Dictionary::from_iter([("type", Value::from(1u64))]), "wrong"),
        (Dictionary::from_iter([("type", Value::from("unknown"))]), "unknown"),
        (
            Dictionary::from_iter([("params", Value::from(1u64)), ("type", "duckAudio".into())]),
            "params",
        ),
        (
            Dictionary::from_iter([
                ("type", Value::from("requestSiri")),
                ("params", Dictionary::from_iter([("siriAction", 256u64)]).into()),
            ]),
            "enum",
        ),
    ];
    for (fields, case) in cases {
        for (index, data) in wire(&fields.into()).iter().enumerate() {
            let check = |result| match (result, case) {
                (Err(CommandError::InvalidPayload(_)), "missing" | "wrong") => {}
                (Err(CommandError::UnknownCommand(name)), "unknown") => assert_eq!(name, "unknown"),
                (Err(CommandError::FailedDeserialize(name, _)), "params") => assert_eq!(name, "duckAudio"),
                (Err(CommandError::FailedDeserialize(name, error)), "enum") => {
                    assert_eq!(name, "requestSiri");
                    assert!(error.to_string().contains("invalid value"), "{error}")
                }
                (other, _) => panic!("{case}: {other:?}"),
            };
            check(Command::deserialize(data));
            if index == 0 {
                check(Command::deserialize_caching(data, &mut CachingSerializer::default()))
            }
        }
    }
}

#[test]
fn ambiguous_stream_uses_first_successful_variant() {
    let mut fields = Dictionary::from_iter([
        ("streamConnectionID", 1u64),
        ("type", 100),
        ("audioFormat", 16),
        ("audioLatencyMs", 10),
    ]);
    for case in 0..3 {
        if case == 1 {
            fields.insert("audioLatencyMs".into(), "invalid".into());
        }
        if case == 2 {
            fields.insert("type".into(), 999u64.into());
        }
        let input = Value::Dictionary(fields.clone());
        let [bin, xml] = wire(&input);
        for result in [
            from_value::<StreamDescription>(&input).map_err(|e| e.to_string()),
            from_bytes(&bin).map_err(|e| e.to_string()),
            from_bytes(&xml).map_err(|e| e.to_string()),
        ] {
            match (case, result) {
                (0, Ok(StreamDescription::Audio(a))) => assert_eq!(a.stream_type, StreamType::MainAudio),
                (1, Ok(StreamDescription::Screen(s))) => assert_eq!(s.stream_type, StreamType::MainAudio),
                (2, Err(e)) => assert!(e.contains("data did not match any variant"), "{e}"),
                other => panic!("{other:?}"),
            }
        }
    }
}

#[test]
fn binary_command_rejects_duplicate_type_but_uses_last_body_fields() {
    fn duplicate(fields: Dictionary, key: &[u8]) -> Vec<u8> {
        let mut bytes = wire(&fields.into())[0].clone();
        let marker = vec![b'_'; key.len()];
        let at = bytes.windows(key.len()).position(|v| v == marker).unwrap();
        bytes[at..at + key.len()].copy_from_slice(key);
        bytes
    }
    let kind = Value::from("requestUI");
    let params = Value::Dictionary(Dictionary::from_iter([("url", "wanted")]));
    let two_tags = duplicate(Dictionary::from_iter([("type", kind.clone()), ("____", kind.clone())]), b"type");
    assert!(matches!(Command::deserialize(&two_tags), Err(CommandError::InvalidPayload(_))));
    let two_bodies = duplicate(
        Dictionary::from_iter([("type", kind.clone()), ("params", 1u64.into()), ("______", params)]),
        b"params",
    );
    let nested = Dictionary::from_iter([("url", 1u64.into()), ("___", Value::from("wanted"))]);
    let two_urls = duplicate(Dictionary::from_iter([("type", kind), ("params", nested.into())]), b"url");
    for bytes in [two_bodies, two_urls] {
        let Command::RequestUI(body) = Command::deserialize(&bytes).unwrap() else {
            panic!("expected requestUI")
        };
        assert_eq!(body.url.as_deref(), Some("wanted"));
    }
}
