#![cfg(feature = "codec")]

use catplay_plist::*;

plist_enum! {
    enum Tag {
        #[default]
        Start,
        Stop,
    }
}
plist_enum! {
    enum OpenTag {
        #[default]
        Start,
        #[plist(other)]
        Unknown,
    }
}
plist_enum_repr! {
    #[repr(u8)]
    enum Code {
        #[default]
        Start = 1,
        Stop = 2,
    }
}
plist_struct! {
    struct Packet {
        #[plist(rename = "type")]
        tag: Tag,
        count: u8,
        #[plist(default)]
        message: String,
    }
}
plist_enum_untagged! {
    enum Choice {
        Small(u8),
        Wide(u16),
        #[default]
        Invalid,
    }
}

fn dict(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Dictionary(Dictionary::from_iter(entries))
}

fn decode<T: catplay_plist::Owned>(input: Value) -> [Result<T, String>; 3] {
    let mut binary = Vec::new();
    let mut xml = Vec::new();
    to_writer_binary(&mut binary, &input).unwrap();
    to_writer_xml(&mut xml, &input).unwrap();
    [
        from_bytes(&binary).map_err(|e| e.to_string()),
        from_xml_bytes(&xml).map_err(|e| e.to_string()),
        from_value(&input).map_err(|e| e.to_string()),
    ]
}

fn rejects<T: catplay_plist::Owned + std::fmt::Debug>(input: Value, reasons: [&str; 3]) {
    for (result, reason) in decode::<T>(input).into_iter().zip(reasons) {
        let error = result.unwrap_err();
        assert!(error.contains(reason), "{error} should contain {reason}");
    }
}

plist_struct! {
    struct Batch {
        limit: Option<u8>,
        values: Vec<u8>,
        #[plist(default)]
        history: Vec<u8>,
        selected: Option<Vec<u8>>,
        #[plist(default)]
        slots: Vec<Option<u8>>,
    }
}

fn check_batch(expected: Batch, wire: Value) {
    assert_eq!(to_value(&expected).unwrap(), wire);
    let mut binary = Vec::new();
    let mut xml = Vec::new();
    to_writer_binary(&mut binary, &expected).unwrap();
    to_writer_xml(&mut xml, &expected).unwrap();
    assert_eq!(from_bytes::<Value>(&binary).unwrap(), wire);
    assert_eq!(from_xml_bytes::<Value>(&xml).unwrap(), wire);
    for result in decode::<Batch>(wire) {
        assert_eq!(result.unwrap(), expected);
    }
}

#[test]
fn missing_optional_and_default_fields_differ_from_required_vectors() {
    rejects::<Batch>(dict([]), ["missing field `values`"; 3]);
    for result in decode::<Batch>(dict([("values", Value::Array(vec![]))])) {
        assert_eq!(result.unwrap(), Batch::default());
    }
    check_batch(
        Batch::default(),
        dict([
            ("values", Value::Array(vec![])),
            ("history", Value::Array(vec![])),
            ("slots", Value::Array(vec![])),
        ]),
    );
}

#[test]
fn optional_fields_are_bare_but_vector_elements_use_explicit_options() {
    check_batch(
        Batch {
            limit: Some(0),
            values: vec![255, 0, 255],
            history: vec![1],
            selected: Some(vec![]),
            slots: vec![Some(7), None, Some(0)],
        },
        dict([
            ("limit", 0u64.into()),
            ("values", Value::Array(vec![255u64.into(), 0u64.into(), 255u64.into()])),
            ("history", Value::Array(vec![1u64.into()])),
            ("selected", Value::Array(vec![])),
            (
                "slots",
                Value::Array(vec![
                    dict([("Some", 7u64.into())]),
                    dict([("None", "".into())]),
                    dict([("Some", 0u64.into())]),
                ]),
            ),
        ]),
    );
}

#[test]
fn present_optional_and_default_fields_propagate_invalid_values() {
    for (value, reason) in [
        (Value::from("1"), "invalid type: string"),
        (256u64.into(), "invalid value: integer"),
        ((-1i64).into(), "invalid value: integer"),
    ] {
        rejects::<Batch>(dict([("values", Value::Array(vec![])), ("limit", value.clone())]), [reason; 3]);
        for key in ["values", "history", "selected"] {
            let array = Value::Array(vec![1u64.into(), value.clone(), 2u64.into()]);
            let input = if key == "values" {
                dict([(key, array)])
            } else {
                dict([("values", Value::Array(vec![])), (key, array)])
            };
            rejects::<Batch>(input, [reason; 3]);
        }
    }
}

#[test]
fn vectors_reject_scalars_and_data_even_for_bytes() {
    for (input, reason) in [
        (1u64.into(), "invalid type: integer"),
        (Value::Data(vec![1, 2]), "invalid type: byte array"),
    ] {
        rejects::<Batch>(dict([("values", input)]), [reason, "expected plist array", "expected plist array"]);
    }
}

#[test]
fn malformed_explicit_options_are_not_missing_elements() {
    for bad in [
        7u64.into(),
        dict([]),
        dict([("Other", "".into())]),
        dict([("None", 1u64.into())]),
        dict([("Some", 1u64.into()), ("None", "".into())]),
    ] {
        rejects::<Batch>(
            dict([("values", Value::Array(vec![])), ("slots", Value::Array(vec![bad]))]),
            ["InvalidOption", "invalid plist option", "invalid plist option"],
        );
    }
}

plist_struct! {
    struct Packets {
        primary: Option<Packet>,
        others: Vec<Packet>,
    }
}

#[test]
fn nested_optional_and_vector_fields_validate_the_whole_packet() {
    let packet = dict([("type", "stop".into()), ("count", 7u64.into())]);
    let input = dict([("primary", packet.clone()), ("others", Value::Array(vec![packet.clone()]))]);
    let expected = Packet {
        tag: Tag::Stop,
        count: 7,
        message: String::new(),
    };
    for result in decode::<Packets>(input) {
        let packets = result.unwrap();
        assert_eq!(packets.primary.as_ref(), Some(&expected));
        assert_eq!(packets.others, [expected.clone()]);
    }
    let missing = dict([("type", "start".into())]);
    rejects::<Packets>(
        dict([("primary", missing.clone()), ("others", Value::Array(vec![]))]),
        ["missing field `count`"; 3],
    );
    rejects::<Packets>(
        dict([("others", Value::Array(vec![packet, missing]))]),
        ["missing field `count`"; 3],
    );
}

#[test]
fn required_fields_and_numeric_bounds() {
    rejects::<Packet>(dict([("count", 1u64.into())]), ["missing field `type`"; 3]);
    for (value, reason) in [
        ("1".into(), "invalid type: string"),
        (256u64.into(), "invalid value: integer"),
        ((-1i64).into(), "invalid value: integer"),
    ] {
        rejects::<Packet>(dict([("type", "start".into()), ("count", value)]), [reason; 3]);
    }
    rejects::<String>(1u64.into(), ["invalid type: integer"; 3]);
    for packet in decode::<Packet>(dict([("count", 255u64.into()), ("type", "stop".into())])) {
        assert_eq!(
            packet.unwrap(),
            Packet {
                tag: Tag::Stop,
                count: 255,
                message: String::new()
            }
        );
    }
}

#[test]
fn enum_tags_check_shape_and_payload_before_accepting_fallback() {
    rejects::<Tag>("other".into(), ["unknown variant `other`"; 3]);
    for value in [1u64.into(), dict([]), dict([("start", "".into()), ("stop", "".into())])] {
        rejects::<OpenTag>(value, ["TypeMismatch", "invalid plist enum", "invalid plist enum"]);
    }
    for result in decode::<OpenTag>("other".into()) {
        assert_eq!(result.unwrap(), OpenTag::Unknown);
    }
    for result in decode::<Tag>(dict([("start", "".into())])) {
        assert_eq!(result.unwrap(), Tag::Start);
    }
    rejects::<OpenTag>(
        dict([("other", 1u64.into())]),
        ["TypeMismatch", "expected plist unit", "expected plist unit"],
    );
    rejects::<Code>(3u64.into(), ["invalid value"; 3]);
    rejects::<Code>("1".into(), ["invalid type: string"; 3]);
}

#[test]
fn untagged_attempts_follow_declaration_order() {
    for (input, expected) in [(255u64, Choice::Small(255)), (256, Choice::Wide(256))] {
        for result in decode::<Choice>(input.into()) {
            assert_eq!(result.unwrap(), expected);
        }
    }
    rejects::<Choice>("1".into(), ["data did not match any variant"; 3]);
}

#[test]
fn xml_dictionary_collapses_duplicate_tags_before_struct_decoding() {
    let xml = b"<dict><key>type</key><string>start</string><key>type</key><string>stop</string><key>count</key><integer>0</integer></dict>";
    assert_eq!(from_xml_bytes::<Packet>(xml).unwrap().tag, Tag::Stop);
}

#[test]
fn binary_struct_rejects_duplicate_tags() {
    let mut bytes = Vec::new();
    let value = dict([("type", "start".into()), ("copy", "stop".into()), ("count", 1u64.into())]);
    to_writer_binary(&mut bytes, &value).unwrap();
    let key = bytes.windows(4).position(|v| v == b"copy").unwrap();
    bytes[key..key + 4].copy_from_slice(b"type");
    assert!(
        from_bytes::<Packet>(&bytes)
            .unwrap_err()
            .to_string()
            .contains("duplicate field `type`")
    );
}

#[derive(Debug, PartialEq, codec::Plist)]
#[plist(external)]
enum Payload {
    Byte(u8),
    Unit,
}

#[test]
fn external_tag_distinguishes_absent_payload_from_invalid_payload() {
    rejects::<Payload>("Byte".into(), ["invalid type: unit variant, expected newtype variant"; 3]);
    rejects::<Payload>(dict([("Byte", 256u64.into())]), ["invalid value: integer `256`, expected u8"; 3]);
    rejects::<Payload>(dict([("Byte", "1".into())]), ["invalid type: string"; 3]);
    for result in decode::<Payload>(dict([("Unit", "abc".into())])) {
        assert_eq!(result.unwrap(), Payload::Unit);
    }
    let valid = dict([("Byte", 255u64.into())]);
    assert_eq!(to_value(&Payload::Byte(255)).unwrap(), valid);
    for result in decode::<Payload>(valid) {
        assert_eq!(result.unwrap(), Payload::Byte(255));
    }
}
