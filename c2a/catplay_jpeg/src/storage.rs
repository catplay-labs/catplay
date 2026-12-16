//! Storage for bytes that the decoder writes completely before exposing them.
use crate::DecodeError;
use std::mem::{ManuallyDrop, MaybeUninit};

pub(crate) fn uninit(n: usize) -> Result<Vec<MaybeUninit<u8>>, DecodeError> {
    let mut out = Vec::new();
    out.try_reserve_exact(n).map_err(|_| DecodeError::limit())?;
    out.resize_with(n, MaybeUninit::uninit);
    Ok(out)
}
/// Every element must have been written. Both element types have the same
/// size/alignment; preserving pointer and capacity preserves the allocation
/// layout and ownership, including for a custom global allocator.
pub(crate) unsafe fn initialized(out: Vec<MaybeUninit<u8>>) -> Vec<u8> {
    let mut out = ManuallyDrop::new(out);
    unsafe { Vec::from_raw_parts(out.as_mut_ptr().cast(), out.len(), out.capacity()) }
}
