use super::Mode;
use crate::{
    Date, Dictionary, Integer, PlistByteArray, Uid, Value,
    bplist::wire::decode::{self, Document, Integer as WireInteger, Object},
};
use alloc::{
    borrow::Cow,
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt;
const MAX_DEPTH: usize = 128;

#[derive(Debug)]
pub enum Error {
    Format(decode::Error),
    DepthLimit,
    TypeMismatch,
    TrailingElements,
    InvalidDate,
    InvalidUtf16,
    InvalidOption,
    Message(String),
}

impl From<decode::Error> for Error {
    fn from(value: decode::Error) -> Self {
        Self::Format(value)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(msg) => f.write_str(msg),
            other => write!(f, "{other:?}"),
        }
    }
}
impl core::error::Error for Error {}
fn utf16_string(bytes: &[u8]) -> Result<String, Error> {
    let chars = || {
        char::decode_utf16(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_be_bytes),
        )
    };
    // Validate and size first: collecting Result<char, _> loses the size hint
    // and repeatedly grows the String, even with a warm CachingSerializer.
    let len = chars().try_fold(0usize, |len, ch| {
        len.checked_add(ch.map_err(|_| Error::InvalidUtf16)?.len_utf8())
            .ok_or(Error::Format(decode::Error::OutOfBounds))
    })?;
    let mut text = String::with_capacity(len);
    for ch in chars() {
        text.push(ch.map_err(|_| Error::InvalidUtf16)?);
    }
    Ok(text)
}

pub trait Decode<'a>: Sized {
    fn decode(input: Input<'a>) -> Result<Self, Error>;
}
pub trait Owned: for<'a> Decode<'a> {}
impl<T: for<'a> Decode<'a>> Owned for T {}

/// A parsed payload can be inspected before choosing a concrete message type.
pub enum Parsed<'a> {
    Binary(Document<'a>),
    Xml(Value),
}
impl<'a> Parsed<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.starts_with(b"bplist00") {
            return Ok(Self::Binary(Document::parse(bytes)?));
        }
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        if text.trim_ascii_start().starts_with(b"<") {
            return super::xml::from_slice(bytes)
                .map(Self::Xml)
                .map_err(|e| Error::Message(e.to_string()));
        }
        Err(Error::Message("unsupported plist format".into()))
    }
    pub fn root(&self) -> Input<'_> {
        match self {
            Self::Binary(d) => Input::binary(*d, d.root()),
            Self::Xml(v) => Input::value(v),
        }
    }
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Binary(Document<'a>, u64),
    Value(&'a Value),
    Empty,
}
#[derive(Clone, Copy)]
pub struct Input<'a> {
    source: Source<'a>,
    depth: u8,
    mode: Mode,
    pub(super) last_wins: bool,
}

pub fn from_slice<'a, T: Decode<'a>>(bytes: &'a [u8]) -> Result<T, Error> {
    let doc = Document::parse(bytes)?;
    from_object(&doc, doc.root())
}
pub fn from_object<'a, T: Decode<'a>>(doc: &Document<'a>, id: u64) -> Result<T, Error> {
    T::decode(Input::binary(*doc, id))
}

enum Node<'a> {
    Text(Cow<'a, str>),
    Data(&'a [u8]),
    Integer(Integer),
    Bool(bool),
    Real(f64),
    Date(Date),
    Uid(Uid),
    Array,
    Dict(usize),
}
impl Node<'_> {
    fn mismatch(&self, expected: &str) -> Error {
        let kind = match self {
            Self::Text(_) => "string",
            Self::Data(_) => "byte array",
            Self::Integer(_) | Self::Uid(_) => "integer",
            Self::Bool(_) => "boolean",
            Self::Real(_) => "floating point",
            Self::Date(_) => "date",
            Self::Array => "sequence",
            Self::Dict(_) => "map",
        };
        Error::Message(format!("invalid type: {kind}, expected {expected}"))
    }
}
impl<'a> Input<'a> {
    fn binary(doc: Document<'a>, id: u64) -> Self {
        Self {
            source: Source::Binary(doc, id),
            depth: 0,
            mode: Mode::Root,
            last_wins: false,
        }
    }
    pub fn value(v: &'a Value) -> Self {
        Self {
            source: Source::Value(v),
            depth: 0,
            mode: Mode::Root,
            last_wins: false,
        }
    }
    pub fn empty_dict() -> Self {
        Self {
            source: Source::Empty,
            depth: 0,
            mode: Mode::Root,
            last_wins: false,
        }
    }
    pub fn decode<T: Decode<'a>>(self) -> Result<T, Error> {
        T::decode(self)
    }
    fn child(self, source: Source<'a>, mode: Mode) -> Result<Self, Error> {
        if self.depth as usize + 1 >= MAX_DEPTH {
            return Err(Error::DepthLimit);
        }
        Ok(Self {
            source,
            depth: self.depth + 1,
            last_wins: self.last_wins,
            mode,
        })
    }
    fn node(self) -> Result<Node<'a>, Error> {
        Ok(match self.source {
            Source::Empty => Node::Dict(0),
            Source::Binary(doc, id) => match doc.object(id)? {
                Object::Boolean(x) => Node::Bool(x),
                Object::Real(x) => Node::Real(x),
                Object::Integer(WireInteger::Signed(x)) => Node::Integer(x.into()),
                Object::Integer(WireInteger::Unsigned(x)) => Node::Integer(x.into()),
                Object::String(x) => Node::Text(Cow::Borrowed(x)),
                Object::Utf16(x) => Node::Text(Cow::Owned(utf16_string(x)?)),
                Object::Data(x) => Node::Data(x),
                Object::Uid(x) => Node::Uid(Uid::new(x)),
                Object::Date(x) => Node::Date(Date::from_seconds_since_plist_epoch(x).ok_or(Error::InvalidDate)?),
                Object::Array(_) => Node::Array,
                Object::Dictionary { keys, .. } => Node::Dict(keys.len()),
            },
            Source::Value(v) => match v {
                Value::Boolean(x) => Node::Bool(*x),
                Value::Real(x) => Node::Real(*x),
                Value::Integer(x) => Node::Integer(*x),
                Value::String(x) => Node::Text(Cow::Borrowed(x)),
                Value::Data(x) => Node::Data(x),
                Value::Uid(x) => Node::Uid(*x),
                Value::Date(x) => Node::Date(*x),
                Value::Array(_) => Node::Array,
                Value::Dictionary(x) => Node::Dict(x.len()),
            },
        })
    }
    // A sequence element cannot be omitted. Its option wrapper must be
    // a single-key dictionary, even when the payload is a unit.
    fn explicit_option(self) -> Result<Option<Self>, Error> {
        let invalid = || match self.source {
            Source::Binary(..) => Error::InvalidOption,
            _ => Error::Message("invalid plist option".into()),
        };
        if !matches!(self.node()?, Node::Dict(1)) {
            return Err(invalid());
        }
        let mut payload = None;
        self.entries(|key, value| {
            match key {
                "Some" => {
                    payload = Some(Self {
                        mode: Mode::Explicit,
                        ..value
                    })
                }
                "None" if matches!(value.node()?, Node::Text(_)) => {}
                _ => return Err(invalid()),
            }
            Ok(())
        })?;
        Ok(payload)
    }

    fn array(self) -> Result<impl Iterator<Item = Result<Self, Error>>, Error> {
        let (len, refs) = match self.source {
            Source::Binary(doc, id) => {
                let Object::Array(refs) = doc.object(id)? else {
                    return Err(self.node()?.mismatch("a sequence"));
                };
                (refs.len(), Some((doc, refs)))
            }
            Source::Value(Value::Array(values)) => (values.len(), None),
            _ => return Err(Error::Message("expected plist array".into())),
        };
        Ok((0..len).map(move |index| {
            let source = match (refs, self.source) {
                (Some((doc, refs)), _) => Source::Binary(doc, refs.get(index).ok_or(Error::TypeMismatch)?),
                (_, Source::Value(Value::Array(values))) => Source::Value(&values[index]),
                _ => return Err(Error::TypeMismatch),
            };
            self.child(source, Mode::Explicit)
        }))
    }
    /// Visit every dictionary entry in wire order, including repeated binary keys.
    pub fn entries(self, visit: impl FnMut(&str, Self) -> Result<(), Error>) -> Result<(), Error> {
        self.visit(false, visit)
    }

    /// Resolve repeated field names as an owned Dictionary would, including
    /// in nested structs. The default for typed fields is to reject duplicates.
    pub fn last_key_wins(self) -> Self {
        Self { last_wins: true, ..self }
    }

    pub(super) fn visit(self, reverse: bool, mut visit: impl FnMut(&str, Self) -> Result<(), Error>) -> Result<(), Error> {
        match self.source {
            Source::Empty => {}
            Source::Binary(doc, id) => {
                let Object::Dictionary { keys, values } = doc.object(id)? else {
                    return Err(Error::TypeMismatch);
                };
                for index in 0..keys.len() {
                    let i = if reverse { keys.len() - 1 - index } else { index };
                    let key = self.child(Source::Binary(doc, keys.get(i).ok_or(Error::TypeMismatch)?), Mode::Explicit)?;
                    let Node::Text(name) = key.node()? else {
                        return Err(Error::TypeMismatch);
                    };
                    visit(
                        &name,
                        self.child(Source::Binary(doc, values.get(i).ok_or(Error::TypeMismatch)?), Mode::Field)?,
                    )?;
                }
            }
            Source::Value(Value::Dictionary(map)) => {
                for (k, v) in map {
                    visit(k, self.child(Source::Value(v), Mode::Field)?)?
                }
            }
            _ => return Err(Error::Message("expected plist dictionary".into())),
        }
        Ok(())
    }
    /// Look up a field using the current duplicate-key policy.
    pub fn get(self, key: &str) -> Result<Option<Self>, Error> {
        let mut result = None;
        self.entries(|k, v| {
            if k == key && result.replace(v).is_some() && !self.last_wins {
                return Err(Error::duplicate(k));
            }
            Ok(())
        })?;
        Ok(result)
    }
    pub fn required(self, key: &str) -> Result<Self, Error> {
        self.get(key)?.ok_or_else(|| Error::missing(key))
    }
    #[doc(hidden)]
    pub fn variant(self) -> Result<(Cow<'a, str>, Option<Self>), Error> {
        match self.node()? {
            Node::Text(name) => Ok((name, None)),
            Node::Dict(1) => {
                let mut pair = None;
                self.entries(|k, v| {
                    pair = Some((Cow::Owned(k.into()), Some(Self { mode: self.mode, ..v })));
                    Ok(())
                })?;
                pair.ok_or(Error::TypeMismatch)
            }
            _ if matches!(self.source, Source::Binary(..)) => Err(Error::TypeMismatch),
            _ => Err(Error::Message("invalid plist enum".into())),
        }
    }
}
impl Error {
    pub fn missing(k: &str) -> Self {
        Self::Message(format!("missing field `{k}`"))
    }
    pub fn duplicate(k: &str) -> Self {
        Self::Message(format!("duplicate field `{k}`"))
    }
    pub fn unknown(k: &str) -> Self {
        Self::Message(format!("unknown variant `{k}`"))
    }
    pub fn invalid(n: impl fmt::Display, expected: &str) -> Self {
        Self::Message(format!("invalid value: integer `{n}`, expected {expected}"))
    }
}
impl<'a> Decode<'a> for &'a str {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        match i.node()? {
            Node::Text(Cow::Borrowed(s)) => Ok(s),
            _ => Err(Error::TypeMismatch),
        }
    }
}
impl<'a> Decode<'a> for &'a [u8] {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        match i.node()? {
            Node::Data(s) => Ok(s),
            _ => Err(Error::TypeMismatch),
        }
    }
}
macro_rules! decode {
    ($t:ty,$i:ident,$body:expr) => {
        impl<'a> Decode<'a> for $t {
            fn decode($i: Input<'a>) -> Result<Self, Error> {
                $body
            }
        }
    };
}
decode!(
    String,
    i,
    match i.node()? {
        Node::Text(x) => Ok(x.into_owned()),
        Node::Date(x) => Ok(x.to_xml_format()),
        x => Err(x.mismatch("a string")),
    }
);
decode!(
    bool,
    i,
    match i.node()? {
        Node::Bool(x) => Ok(x),
        x => Err(x.mismatch("a boolean")),
    }
);
decode!(PlistByteArray, i, Ok(i.decode::<&[u8]>()?.to_vec().into()));
decode!(
    Date,
    i,
    match i.node()? {
        Node::Date(d) => Ok(d),
        Node::Text(s) => Date::from_xml_format(&s).map_err(|_| Error::InvalidDate),
        _ => Err(Error::InvalidDate),
    }
);
decode!(Uid, i, Ok(Uid::new(i.decode()?)));
decode!(
    (),
    i,
    match i.node()? {
        Node::Text(_) => Ok(()),
        _ if matches!(i.source, Source::Binary(..)) => Err(Error::TypeMismatch),
        _ => Err(Error::Message("expected plist unit".into())),
    }
);
impl Input<'_> {
    fn integer(self, expected: &str) -> Result<Integer, Error> {
        match self.node()? {
            Node::Integer(x) => Ok(x),
            Node::Uid(x) => Ok(x.get().into()),
            x => Err(x.mismatch(expected)),
        }
    }
}
decode!(Integer, i, i.integer("an integer"));
macro_rules! integers {
    ($($t:ty),*) => {$(
        decode!($t, i, {
            let n = i.integer(stringify!($t))?;
            Self::try_from(n.as_i128()).map_err(|_| Error::invalid(n, stringify!($t)))
        });
    )*}
}
integers!(u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize);
decode!(
    f64,
    i,
    match i.node()? {
        Node::Real(x) => Ok(x),
        Node::Integer(n) => Ok(n.as_i128() as f64),
        Node::Uid(x) => Ok(x.get() as f64),
        x => Err(x.mismatch("a float")),
    }
);
decode!(f32, i, Ok(f64::decode(i)? as f32));
impl<'a, T: Decode<'a>> Decode<'a> for Option<T> {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        if i.mode != Mode::Explicit {
            return T::decode(Input { mode: Mode::Explicit, ..i }).map(Some);
        }
        i.explicit_option()?.map(T::decode).transpose()
    }
}
impl<'a, T: Decode<'a>> Decode<'a> for Vec<T> {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        i.array()?.map(|x| x?.decode()).collect()
    }
}
impl<'a, T: Decode<'a>, const N: usize> Decode<'a> for [T; N] {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        Vec::<T>::decode(i)?
            .try_into()
            .map_err(|_| Error::TrailingElements)
    }
}
macro_rules! tuple {
    ($($t:ident),*)=>{impl<'a,$($t:Decode<'a>),*> Decode<'a> for ($($t,)*){
        fn decode(i:Input<'a>)->Result<Self,Error>{
            let mut items=i.array()?;
            let tuple=($($t::decode(items.next().ok_or(Error::TypeMismatch)??)?,)*);
            if items.next().is_some(){return Err(Error::TrailingElements)}
            Ok(tuple)
        }
    }}
}
tuple!(A, B);
tuple!(A, B, C);
impl<'a, T: Decode<'a>> Decode<'a> for BTreeMap<String, T> {
    fn decode(i: Input<'a>) -> Result<Self, Error> {
        let mut map = Self::new();
        i.entries(|k, v| {
            map.insert(k.into(), Input { mode: Mode::Explicit, ..v }.decode()?);
            Ok(())
        })?;
        Ok(map)
    }
}
decode!(Dictionary, i, {
    let mut map = Dictionary::new();
    i.entries(|k, v| {
        map.insert(k.into(), v.decode()?);
        Ok(())
    })?;
    Ok(map)
});
decode!(
    Value,
    i,
    Ok(match i.node()? {
        Node::Text(x) => Value::String(x.into_owned()),
        Node::Data(x) => Value::Data(x.to_vec()),
        Node::Bool(x) => Value::Boolean(x),
        Node::Date(x) => Value::Date(x),
        Node::Uid(x) => Value::Uid(x),
        Node::Real(x) => Value::Real(x),
        Node::Integer(x) => Value::Integer(x),
        Node::Array => Value::Array(i.decode()?),
        Node::Dict(_) => Value::Dictionary(i.decode()?),
    })
);
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PlistByteArray, bplist::ScratchBuffers};
    use bytes::BytesMut;

    #[derive(Debug, PartialEq, Default, crate::codec::Plist)]
    struct Sample {
        name: String,
        data: PlistByteArray,
        nested: Vec<Vec<i64>>,
        absent: Option<String>,
        present: Option<String>,
    }

    #[test]
    fn decodes_minimal_integer_fixture() {
        // One integer object (42), one offset-table entry, then the 32-byte trailer.
        let mut bytes = [0u8; 43];
        bytes[..8].copy_from_slice(b"bplist00");
        bytes[8..11].copy_from_slice(&[0x10, 42, 8]);
        bytes[17] = 1; // offsetIntSize
        bytes[18] = 1; // objectRefSize
        bytes[26] = 1; // numObjects
        bytes[42] = 10; // offsetTableOffset
        assert_eq!(from_slice::<u64>(&bytes).unwrap(), 42);
    }

    #[test]
    fn decodes_owned_writer_output() {
        let sample = Sample {
            name: "zażółć 🚗".into(),
            data: PlistByteArray::from(vec![7; 512]),
            nested: vec![vec![1, -1], vec![3, 4]],
            absent: None,
            present: Some("yes".into()),
        };
        let mut encoded = BytesMut::new();
        ScratchBuffers::default()
            .encode_into(&sample, &mut encoded)
            .unwrap();
        assert_eq!(from_slice::<Sample>(&encoded).unwrap(), sample);
        let mut streamed = Vec::new();
        crate::to_writer_binary(&mut streamed, &sample).unwrap();
        assert_eq!(streamed, encoded);
    }

    #[test]
    fn plist_value_date_uid_and_options() {
        let date = crate::Date::from_xml_format("2024-01-01T00:00:00Z").unwrap();
        let values = crate::Value::Array(vec![
            crate::Value::Date(date),
            crate::Value::Uid(crate::Uid::new(123)),
            crate::Value::String("hello".into()),
        ]);
        let mut bytes = Vec::new();
        crate::to_writer_binary(&mut bytes, &values).unwrap();
        assert_eq!(from_slice::<crate::Value>(&bytes).unwrap(), values);

        let options = vec![Some(1u64), None, Some(3)];
        bytes.clear();
        crate::to_writer_binary(&mut bytes, &options).unwrap();
        assert_eq!(from_slice::<Vec<Option<u64>>>(&bytes).unwrap(), options);
    }

    #[test]
    fn selective_dictionary_lookup() {
        let mut dictionary = crate::Dictionary::new();
        dictionary.insert("type".into(), "duckAudio".into());
        dictionary.insert("params".into(), crate::Value::Array(vec![1u64.into(), 2u64.into()]));
        let mut bytes = Vec::new();
        crate::to_writer_binary(&mut bytes, &dictionary).unwrap();
        let doc = Document::parse(&bytes).unwrap();
        let type_id = doc.dictionary_get(doc.root(), "type").unwrap().unwrap();
        let params_id = doc.dictionary_get(doc.root(), "params").unwrap().unwrap();
        assert_eq!(from_object::<&str>(&doc, type_id).unwrap(), "duckAudio");
        assert_eq!(from_object::<Vec<u64>>(&doc, params_id).unwrap(), vec![1, 2]);
        assert_eq!(doc.dictionary_get(doc.root(), "missing").unwrap(), None);
    }

    #[test]
    fn core_borrows_ascii_and_data() {
        let mut bytes = Vec::new();
        crate::to_writer_binary(&mut bytes, &"hello").unwrap();
        let doc = Document::parse(&bytes).unwrap();
        let Object::String(text) = doc.object(doc.root()).unwrap() else {
            panic!("expected string")
        };
        assert_eq!(text, "hello");
        assert!(text.as_ptr() >= bytes.as_ptr());
        assert!((text.as_ptr() as usize) < bytes.as_ptr() as usize + bytes.len());
    }

    #[test]
    fn malformed_input_and_cycle_are_bounded() {
        assert!(Document::parse(b"bad").is_err());
        let mut bytes = Vec::new();
        crate::to_writer_binary(&mut bytes, &vec![1u64]).unwrap();
        let doc = Document::parse(&bytes).unwrap();
        let root = doc.root();
        let Object::Array(refs) = doc.object(root).unwrap() else {
            panic!("expected array")
        };
        let ref_ptr = refs.bytes.as_ptr() as usize - bytes.as_ptr() as usize;
        bytes[ref_ptr] = root as u8;
        assert!(matches!(from_slice::<crate::Value>(&bytes), Err(Error::DepthLimit)));
    }

    #[test]
    fn out_of_range_date_returns_error() {
        let mut offsets = [0u64; 1];
        let mut collections = [];
        let mut edges = [];
        let mut bytes = Vec::new();
        let scratch = crate::bplist::wire::encode::Scratch {
            offsets: &mut offsets,
            collections: &mut collections,
            edges: &mut edges,
        };
        let mut writer = crate::bplist::wire::encode::Encoder::new(scratch, |chunk: &[u8]| -> Result<(), core::convert::Infallible> {
            bytes.extend_from_slice(chunk);
            Ok(())
        })
        .unwrap();
        let root = writer.date(1e100).unwrap();
        writer.finish(root).unwrap();
        assert!(matches!(from_slice::<crate::Date>(&bytes), Err(Error::InvalidDate)));
    }

    #[test]
    fn mutated_binary_input_does_not_panic() {
        let mut valid = Vec::new();
        crate::to_writer_binary(&mut valid, &vec!["hello", "zażółć", "world"]).unwrap();
        for index in 0..valid.len() {
            for replacement in [0, 0xff] {
                let mut mutated = valid.clone();
                mutated[index] = replacement;
                assert!(
                    std::panic::catch_unwind(|| from_slice::<crate::Value>(&mutated)).is_ok(),
                    "panic at byte {index}"
                );
            }
        }
    }

    #[test]
    fn accepts_three_byte_offset_table_entries() {
        let mut bytes = Vec::new();
        crate::to_writer_binary(&mut bytes, &"hello").unwrap();
        let trailer = bytes.len() - 32;
        let table = u64::from_be_bytes(bytes[trailer + 24..trailer + 32].try_into().unwrap()) as usize;
        assert_eq!(bytes[trailer + 6], 1);
        bytes.splice(table..table, [0, 0]);
        let trailer = bytes.len() - 32;
        bytes[trailer + 6] = 3;
        assert_eq!(from_slice::<String>(&bytes).unwrap(), "hello");
    }
}
