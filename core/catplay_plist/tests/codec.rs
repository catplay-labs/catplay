#![cfg(feature = "codec")]
use catplay_plist::{
    Dictionary, Value,
    codec::{Parsed, Plist, encode},
    to_writer_binary, to_writer_xml,
};

#[derive(Plist, Default, Debug, PartialEq)]
struct Command {
    #[plist(rename = "type")]
    kind: String,
    #[plist(default)]
    omitted: bool,
    params: Option<u8>,
}

#[test]
fn select_then_decode_from_same_document() {
    let raw = Value::Dictionary(Dictionary::from_iter([("type", Value::from("go")), ("params", 42u64.into())]));
    let mut bin = Vec::new();
    let mut xml = Vec::new();
    to_writer_binary(&mut bin, &raw).unwrap();
    to_writer_xml(&mut xml, &raw).unwrap();
    for bytes in [bin, xml] {
        let doc = Parsed::parse(&bytes).unwrap();
        let root = doc.root();
        assert_eq!(root.required("type").unwrap().decode::<String>().unwrap(), "go");
        assert_eq!(root.required("params").unwrap().decode::<u8>().unwrap(), 42);
        let cmd = root.decode::<Command>().unwrap();
        assert_eq!(
            cmd,
            Command {
                kind: "go".into(),
                omitted: false,
                params: Some(42)
            }
        );
        assert_eq!(encode::to_value(&cmd).unwrap().as_dictionary().unwrap()["type"], "go".into());
    }
}

#[test]
fn fixed_scratch_preserves_optional_fields() {
    use catplay_plist::bplist::ScratchBuffers;
    catplay_plist::plist_struct! {
        struct Reference {
            #[plist(rename="type")]
            kind:String,
            omitted:bool,
            params:Option<u8>,
        }
    }
    let mut scratch = ScratchBuffers::default();
    for params in [Some(42), None] {
        let reference = Reference {
            kind: "go".into(),
            omitted: false,
            params,
        };
        let mut bytes = Vec::new();
        to_writer_binary(&mut bytes, &reference).unwrap();
        let cmd = catplay_plist::codec::decode::from_slice::<Command>(&bytes).unwrap();
        assert_eq!(cmd.params, params);
        let mut output = Vec::new();
        for kind in [
            catplay_plist::bplist::wire::encode::ScratchKind::Offsets,
            catplay_plist::bplist::wire::encode::ScratchKind::Collections,
            catplay_plist::bplist::wire::encode::ScratchKind::Edges,
        ] {
            scratch.grow(kind, 32).unwrap();
        }
        encode::encode(&cmd, scratch.as_scratch(), |chunk| {
            output.extend_from_slice(chunk);
            Ok::<_, core::convert::Infallible>(())
        })
        .unwrap();
        assert_eq!(catplay_plist::from_bytes::<Command>(&output).unwrap(), cmd);
    }
}

#[test]
fn generic_fields_keep_their_concrete_codec() {
    catplay_plist::plist_struct! {
        struct Envelope<T> {
            payload: T,
        }
    }
    let value = Envelope { payload: 42u16 };
    let raw = catplay_plist::to_value(&value).unwrap();
    assert_eq!(catplay_plist::from_value::<Envelope<u16>>(&raw).unwrap(), value);
    assert!(catplay_plist::from_value::<Envelope<String>>(&raw).is_err());
}
