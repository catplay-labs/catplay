use alloc::vec::Vec;
use core::ops::Deref;

/// Read-only bytes backed by a fixed-capacity array. Only the used prefix is exposed.
#[derive(Debug, Clone)]
pub struct SmallVec<const N: usize> {
    pub(super) bytes: [u8; N],
    pub(super) len: usize,
}

impl<const N: usize> Default for SmallVec<N> {
    fn default() -> Self {
        Self { bytes: [0; N], len: 0 }
    }
}

impl<const N: usize> AsRef<[u8]> for SmallVec<N> {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<const N: usize> Deref for SmallVec<N> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

impl<const N: usize> SmallVec<N> {
    pub fn try_from_slice(bytes: &[u8]) -> Result<Self, BufferTooSmall> {
        if bytes.len() > N {
            return Err(BufferTooSmall {
                required: bytes.len(),
                capacity: N,
            });
        }
        let mut out = Self::default();
        out.bytes[..bytes.len()].copy_from_slice(bytes);
        out.len = bytes.len();
        Ok(out)
    }
}

impl<const N: usize> PartialEq for SmallVec<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

impl<const N: usize> Eq for SmallVec<N> {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("SRP byte buffer requires {required} bytes, capacity is {capacity}")]
pub struct BufferTooSmall {
    pub required: usize,
    pub capacity: usize,
}

impl<const N: usize> From<SmallVec<N>> for Vec<u8> {
    fn from(bytes: SmallVec<N>) -> Self {
        bytes.as_ref().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::{BufferTooSmall, SmallVec};
    use std::vec::Vec;

    #[test]
    fn small_vec_preserves_exact_bytes_and_checks_capacity() {
        let bytes = SmallVec::<3>::try_from_slice(&[0, 1, 0]).unwrap();
        assert_eq!(bytes.len(), 3);
        assert_eq!(bytes.as_ref(), &[0, 1, 0]);
        let heap: Vec<u8> = bytes.into();
        assert_eq!(heap, [0, 1, 0]);
        assert_eq!(
            SmallVec::<2>::try_from_slice(&[0, 1, 0]),
            Err(BufferTooSmall { required: 3, capacity: 2 })
        );
        assert!(SmallVec::<0>::try_from_slice(&[]).unwrap().is_empty());
        assert_eq!(
            SmallVec::<0>::try_from_slice(&[1]),
            Err(BufferTooSmall { required: 1, capacity: 0 })
        );
    }
}
