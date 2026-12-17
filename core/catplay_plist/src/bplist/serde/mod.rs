//! Serde adapters over the allocation-free wire reader and writer.

pub mod decode;
pub mod encode;
pub mod xml;

pub(crate) use crate::codec::builder;
