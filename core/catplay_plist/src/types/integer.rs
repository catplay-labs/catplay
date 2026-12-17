use core::fmt;

#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Integer {
    value: i128,
}

impl Integer {
    #[cfg(feature = "codec")]
    pub(crate) fn as_i128(self) -> i128 {
        self.value
    }
    pub fn as_signed(self) -> Option<i64> {
        i64::try_from(self.value).ok()
    }
    pub fn as_unsigned(self) -> Option<u64> {
        u64::try_from(self.value).ok()
    }
}

impl fmt::Debug for Integer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}
impl fmt::Display for Integer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.value.fmt(f)
    }
}

macro_rules! from_int {
    ($($ty:ty),*) => {$ (
        impl From<$ty> for Integer {
            fn from(value: $ty) -> Self { Self { value: value.into() } }
        }
    )*};
}
from_int!(i8, i16, i32, i64, u8, u16, u32, u64);
