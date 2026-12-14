use crate::MEDIA_PACKET_BYTES as MAX_AUDIO_BYTES;
use crossbeam_queue::ArrayQueue;
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// 160 ms at 16 kHz mono: a full legal 4096-byte/128-ms packet plus headroom.
/// This is capacity, not a fill threshold; the recorder still consumes every10ms.
pub const MICROPHONE_CAPACITY_SAMPLES: usize = 2560;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicrophoneError {
    OddByteLength(usize),
    PayloadTooLarge(usize),
}
impl fmt::Display for MicrophoneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CarLife Ch5 16 kHz mono PCM input: {self:?}")
    }
}
impl std::error::Error for MicrophoneError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicrophonePushReport {
    /// All samples submitted, including any overwritten later in this push.
    pub accepted_samples: usize,
    pub overwritten_samples: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicrophoneReadReport {
    pub provided_samples: usize,
    pub silence_samples: usize,
}

/// Counters are lifetime totals shared by all clones. A concurrent status call
/// is an observational snapshot, not an atomic transaction across all fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicrophoneStatus {
    pub queued_samples: usize,
    pub capacity_samples: usize,
    pub received_samples: u64,
    pub overwritten_samples: u64,
    pub provided_samples: u64,
    pub silence_samples: u64,
    pub cleared_samples: u64,
}

struct Inner {
    samples: ArrayQueue<i16>,
    received: AtomicU64,
    overwritten: AtomicU64,
    provided: AtomicU64,
    silence: AtomicU64,
    cleared: AtomicU64,
}

/// Standalone bounded, lock-free Ch5 input, shared between USB RX and the
/// existing upstream encoder's recorder. No resampling or encoder lives here.
/// Overflow overwrites oldest samples; underflow supplies counted silence.
#[derive(Clone)]
pub struct MicrophoneInput {
    inner: Arc<Inner>,
}
impl Default for MicrophoneInput {
    fn default() -> Self {
        Self::new()
    }
}
impl MicrophoneInput {
    pub fn new() -> Self {
        Self::with_capacity_samples(MICROPHONE_CAPACITY_SAMPLES)
    }

    /// The application validates the configured 128–320 ms range before calling.
    pub fn with_capacity_samples(capacity: usize) -> Self {
        assert!((MAX_AUDIO_BYTES / 2..=5120).contains(&capacity));
        Self {
            inner: Arc::new(Inner {
                samples: ArrayQueue::new(capacity),
                received: AtomicU64::new(0),
                overwritten: AtomicU64::new(0),
                provided: AtomicU64::new(0),
                silence: AtomicU64::new(0),
                cleared: AtomicU64::new(0),
            }),
        }
    }

    /// Accepts one already-framed CarLife Ch5 payload in 16 kHz mono s16le.
    /// Invalid byte lengths are rejected before any queued sample is changed.
    pub fn push(&self, pcm_le: &[u8]) -> Result<MicrophonePushReport, MicrophoneError> {
        if !pcm_le.len().is_multiple_of(2) {
            return Err(MicrophoneError::OddByteLength(pcm_le.len()));
        }
        if pcm_le.len() > MAX_AUDIO_BYTES {
            return Err(MicrophoneError::PayloadTooLarge(pcm_le.len()));
        }
        let mut overwritten = 0;
        for bytes in pcm_le.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes([bytes[0], bytes[1]]);
            if self.inner.samples.force_push(sample).is_some() {
                overwritten += 1;
            }
        }
        let accepted = pcm_le.len() / 2;
        self.inner
            .received
            .fetch_add(accepted as u64, Ordering::Relaxed);
        self.inner
            .overwritten
            .fetch_add(overwritten as u64, Ordering::Relaxed);
        Ok(MicrophonePushReport {
            accepted_samples: accepted,
            overwritten_samples: overwritten,
        })
    }

    /// Fills every output slot, without waiting for future input.
    pub fn fill(&self, output: &mut [i16]) -> MicrophoneReadReport {
        let mut provided = 0;
        while provided < output.len() {
            let Some(sample) = self.inner.samples.pop() else {
                break;
            };
            output[provided] = sample;
            provided += 1;
        }
        output[provided..].fill(0);
        let silence = output.len() - provided;
        self.inner
            .provided
            .fetch_add(provided as u64, Ordering::Relaxed);
        self.inner
            .silence
            .fetch_add(silence as u64, Ordering::Relaxed);
        MicrophoneReadReport {
            provided_samples: provided,
            silence_samples: silence,
        }
    }

    /// Removes up to the current occupancy. The caller stops RX first when a
    /// reset must also exclude samples from an in-flight push. Work is bounded
    /// by the configured capacity even if producers continue concurrently.
    pub fn clear(&self) -> usize {
        let mut cleared = 0;
        for _ in 0..self.inner.samples.len() {
            if self.inner.samples.pop().is_none() {
                break;
            }
            cleared += 1;
        }
        self.inner
            .cleared
            .fetch_add(cleared as u64, Ordering::Relaxed);
        cleared
    }

    pub fn status(&self) -> MicrophoneStatus {
        MicrophoneStatus {
            queued_samples: self.inner.samples.len(),
            capacity_samples: self.inner.samples.capacity(),
            received_samples: self.inner.received.load(Ordering::Relaxed),
            overwritten_samples: self.inner.overwritten.load(Ordering::Relaxed),
            provided_samples: self.inner.provided.load(Ordering::Relaxed),
            silence_samples: self.inner.silence.load(Ordering::Relaxed),
            cleared_samples: self.inner.cleared.load(Ordering::Relaxed),
        }
    }
}
