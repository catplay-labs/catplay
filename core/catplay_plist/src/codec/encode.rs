use super::{Builder, Mode, builder::ValueBuilder};
use crate::{
    Date, Dictionary, Integer, PlistByteArray, Uid, Value,
    bplist::wire::encode::{self as wire, Encoder, Scratch},
};
use alloc::{boxed::Box, collections::BTreeMap, string::String, vec::Vec};

use core::fmt;
pub(crate) type EmitError = Box<dyn ::core::error::Error + Send + Sync>;

#[derive(Debug)]
pub enum Error {
    Core(wire::Error<EmitError>),
    Message(String),
    MissingValue,
    InvalidMap,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(e) => write!(f, "bplist writer: {e:?}"),
            Self::Message(s) => f.write_str(s),
            Self::MissingValue => f.write_str("plist value is absent"),
            Self::InvalidMap => f.write_str("invalid plist dictionary"),
        }
    }
}
impl ::core::error::Error for Error {}
impl From<wire::Error<EmitError>> for Error {
    fn from(e: wire::Error<EmitError>) -> Self {
        Self::Core(e)
    }
}

pub trait Encode {
    fn as_key(&self) -> Result<&str, Error> {
        Err(Error::InvalidMap)
    }
    fn encode<B: Builder>(&self, b: &mut B, mode: Mode) -> Result<Option<B::Item>, Error>;
}

pub fn encode<T: Encode + ?Sized, F, E>(value: &T, scratch: Scratch<'_>, mut emit: F) -> Result<(), Error>
where
    F: FnMut(&[u8]) -> Result<(), E>,
    E: core::error::Error + Send + Sync + 'static,
{
    let mut b = Encoder::new(scratch, |chunk: &[u8]| emit(chunk).map_err(|e| Box::new(e) as EmitError))?;
    let root = value
        .encode(&mut b, Mode::Root)?
        .ok_or(Error::MissingValue)?;
    b.finish(root)?;
    Ok(())
}

pub fn to_value<T: Encode + ?Sized>(v: &T) -> Result<Value, Error> {
    v.encode(&mut ValueBuilder, Mode::Root)?
        .ok_or(Error::MissingValue)
}

pub fn field<B: Builder, T: Encode + ?Sized>(b: &mut B, state: &mut B::Collection, key: &str, v: &T, mode: Mode) -> Result<(), Error> {
    if let Some(item) = v.encode(b, mode)? {
        let name = b.string(key)?;
        b.child(state, name)?;
        b.child(state, item)?;
    }
    Ok(())
}

pub fn named<B: Builder, T: Encode + ?Sized>(b: &mut B, key: &str, v: &T, mode: Mode) -> Result<Option<B::Item>, Error> {
    let Some(item) = v.encode(b, mode)? else { return Ok(None) };
    let mut state = b.begin_dict()?;
    let name = b.string(key)?;
    b.child(&mut state, name)?;
    b.child(&mut state, item)?;
    b.end(state).map(Some)
}

impl<T: Encode + ?Sized> Encode for &T {
    fn as_key(&self) -> Result<&str, Error> {
        (**self).as_key()
    }
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        (**self).encode(b, m)
    }
}
impl<T: Encode> Encode for Option<T> {
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        match (m, self) {
            (Mode::Explicit, Some(x)) => named(b, "Some", x, Mode::Explicit),
            (Mode::Explicit, None) => named(b, "None", "", Mode::Explicit),
            (_, Some(x)) => x.encode(b, Mode::Explicit),
            (_, None) => Ok(None),
        }
    }
}

macro_rules! scalar {
    ($ty:ty,$method:ident,$v:ident => $expr:expr) => {
        impl Encode for $ty {
            fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
                let $v = self;
                b.$method($expr).map(Some)
            }
        }
    };
}
scalar!(bool,boolean,v=>*v);
impl Encode for str {
    fn as_key(&self) -> Result<&str, Error> {
        Ok(self)
    }
    fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
        b.string(self).map(Some)
    }
}
impl Encode for String {
    fn as_key(&self) -> Result<&str, Error> {
        Ok(self)
    }
    fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
        b.string(self).map(Some)
    }
}
scalar!(Date,date,v=>*v);
scalar!(Uid,uid,v=>v.get());
scalar!(PlistByteArray,data,v=>v.as_ref());
scalar!(f32,real,v=>*v as f64);
scalar!(f64,real,v=>*v);
scalar!((),string,_unit=>"");
macro_rules! integers {
    ($method:ident,$($t:ty),*) => { $(scalar!($t,$method,v=> (*v).try_into().map_err(|_|Error::Message("integer out of range".into()))?);)* }
}
integers!(integer, i8, i16, i32, i64, i128, isize);
integers!(unsigned_integer, u8, u16, u32, u64, u128, usize);

impl Encode for Integer {
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        if let Some(x) = self.as_unsigned() {
            x.encode(b, m)
        } else {
            self.as_signed().unwrap().encode(b, m)
        }
    }
}
impl Encode for Value {
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        match self {
            Value::Data(v) => b.data(v).map(Some),
            Value::Boolean(v) => v.encode(b, m),
            Value::String(v) => v.encode(b, m),
            Value::Integer(v) => v.encode(b, m),
            Value::Real(v) => v.encode(b, m),
            Value::Date(v) => v.encode(b, m),
            Value::Uid(v) => v.encode(b, m),
            Value::Array(v) => v.encode(b, m),
            Value::Dictionary(v) => v.encode(b, m),
        }
    }
}
fn map<'a, B: Builder, K: Encode + 'a, T: Encode + 'a>(
    b: &mut B,
    iter: impl Iterator<Item = (&'a K, &'a T)>,
) -> Result<Option<B::Item>, Error> {
    let mut state = b.begin_dict()?;
    for (key, value) in iter {
        entry(b, &mut state, key.as_key()?, value)?;
    }
    b.end(state).map(Some)
}
impl Encode for Dictionary {
    fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
        map(b, self.iter())
    }
}
impl<K: Encode, T: Encode> Encode for BTreeMap<K, T> {
    fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
        map(b, self.iter())
    }
}
impl<T: Encode> Encode for [T] {
    fn encode<B: Builder>(&self, b: &mut B, _: Mode) -> Result<Option<B::Item>, Error> {
        let mut state = b.begin_array()?;
        for value in self {
            let item = value
                .encode(b, Mode::Explicit)?
                .ok_or(Error::MissingValue)?;
            b.child(&mut state, item)?;
        }
        b.end(state).map(Some)
    }
}
impl<T: Encode> Encode for Vec<T> {
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        self.as_slice().encode(b, m)
    }
}
impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode<B: Builder>(&self, b: &mut B, m: Mode) -> Result<Option<B::Item>, Error> {
        self.as_slice().encode(b, m)
    }
}

/// Maps emit the key before the value and represent optional entries explicitly.
pub fn entry<B: Builder, T: Encode + ?Sized>(b: &mut B, state: &mut B::Collection, key: &str, value: &T) -> Result<(), Error> {
    let name = b.string(key)?;
    b.child(state, name)?;
    let item = value
        .encode(b, Mode::Explicit)?
        .ok_or(Error::MissingValue)?;
    b.child(state, item)
}
