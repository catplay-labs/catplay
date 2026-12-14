use catplay_csm::decoder::{CsmPacketBox, CsmPacketHeader, CsmPacketRegistry};

use crate::{CsmSessionError, CsmSessionResult};

// Includes complete, not-yet-dispatched messages and a possible partial frame.
pub(super) const MAX_CSM_BUFFER: usize = 64 * 1024;
const HEADER_SIZE: usize = 6;

pub(super) struct CsmStream {
    buffer: Vec<u8>,
    consumed: usize,
}

impl Default for CsmStream {
    fn default() -> Self {
        // Reserve the fixed budget once; incremental growth must never double it.
        Self {
            buffer: Vec::with_capacity(MAX_CSM_BUFFER),
            consumed: 0,
        }
    }
}

impl CsmStream {
    pub(super) fn push(&mut self, input: &[u8]) -> CsmSessionResult<()> {
        let pending = self.buffer.len() - self.consumed;
        if input.len() > MAX_CSM_BUFFER - pending {
            return Err("CSM input exceeds 64 KiB total reassembly budget".into());
        }
        if self.consumed != 0 {
            self.buffer.copy_within(self.consumed.., 0);
            self.buffer.truncate(pending);
            self.consumed = 0;
        }
        self.buffer.extend_from_slice(input);
        Ok(())
    }

    pub(super) fn next(&mut self) -> CsmSessionResult<Option<CsmPacketBox>> {
        let pending = &self.buffer[self.consumed..];
        if pending.len() < HEADER_SIZE {
            return Ok(None);
        }
        let header = CsmPacketHeader::try_from(pending).map_err(|_| CsmSessionError::ReceivedCorruptedCsmPayload)?;
        let length = HEADER_SIZE + usize::from(header.payload_length);
        if pending.len() < length {
            return Ok(None);
        }
        let packet = CsmPacketRegistry::static_registry()
            .decode(&pending[..length])
            .ok_or(CsmSessionError::ReceivedCorruptedCsmPayload)?;
        self.consumed += length;
        if self.consumed == self.buffer.len() {
            self.buffer.clear();
            self.consumed = 0;
        }
        Ok(Some(packet))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/csm_memory.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/csm_stream.rs"]
mod stream_tests;
