//! Typed plist operations. Binary inputs borrow their document and XML inputs
//! share the same decoding logic through an owned Value.
pub mod builder;
pub mod decode;
pub mod encode;
pub(crate) use crate::bplist::serde::encode::EmitError;
pub use crate::bplist::serde::encode::Error as EncodeError;
pub use builder::Builder;
pub use catplay_reflect::{static_objects, static_strings};
pub use decode::{Decode, Error, Input, Parsed};
pub use encode::Encode;
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Root,
    Field,
    Explicit,
}
pub use catplay_plist_macros::Plist;

/// Shared metadata for both directions. Each declaration owns an independent
/// reflect pool, so a field handle cannot be used with another message.
#[doc(hidden)]
pub struct Field {
    pub key: &'static str,
    pub required: bool,
}

#[doc(hidden)]
pub fn read_fields<'a, H: catplay_reflect::StaticHandle<Target = Field> + Copy, const N: usize>(
    input: Input<'a>,
    fields: [H; N],
    mut assign: impl FnMut(H, Input<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut seen = [false; N];
    input.entries(|key, value| {
        if let Some((index, field)) = fields.iter().enumerate().find(|(_, h)| h.get().key == key) {
            if core::mem::replace(&mut seen[index], true) {
                return Err(Error::duplicate(key));
            }
            assign(*field, value)?;
        }
        Ok(())
    })?;
    for (field, present) in fields.into_iter().zip(seen) {
        if !present && field.get().required {
            return Err(Error::missing(field.get().key));
        }
    }
    Ok(())
}
