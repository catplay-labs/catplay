//! CarPlay audio streams share one arbiter per car connection.
mod audio_arbiter;
pub(crate) mod audio_proxy;
mod pcm;

pub(crate) use audio_arbiter::{AudioArbiter, DIAGNOSTIC_VOICE};
use std::sync::atomic::AtomicU64;

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Media,
    Nav,
    Speech,
    Telephony,
    Alert,
}
impl Role {
    pub const fn index(self) -> usize {
        self as usize
    }
}
#[derive(Default)]
pub struct AudioMetrics {
    pub samples: AtomicU64,
    pub dropped: AtomicU64,
    pub padded: AtomicU64,
    pub gaps: AtomicU64,
    pub full: AtomicU64,
}
