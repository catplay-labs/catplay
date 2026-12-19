//! Typed plist operations. Binary inputs borrow their document and XML inputs
//! share the same decoding logic through an owned Value.
mod builder;
pub mod decode;
pub mod encode;
pub mod xml;
pub use builder::Builder;
#[doc(hidden)]
pub use catplay_reflect::static_objects;
pub use decode::{Decode, Error, Input, Parsed};
pub(crate) use encode::EmitError;
pub use encode::Encode;
pub use encode::Error as EncodeError;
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
    // Visit binary fields in reverse for dictionary semantics so overwritten
    // values are never decoded, even when their types are invalid.
    input.visit(input.last_wins, |key, value| {
        if let Some((index, field)) = fields.iter().enumerate().find(|(_, h)| h.get().key == key) {
            if core::mem::replace(&mut seen[index], true) {
                if input.last_wins {
                    return Ok(());
                }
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
