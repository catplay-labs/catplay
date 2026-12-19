//! Allocation-free Opus entropy encoder, including backward raw-bit storage.
//!
//! The caller lends a mutable output slice. Capacity failures are sticky and
//! preserve the reference coder's subsequent numeric behavior; invalid API
//! arguments are rejected before changing state. The final payload occupies
//! the complete current storage length, so call [`RangeEncoder::shrink`]
//! before [`RangeEncoder::done`] when choosing a smaller packet budget.

use crate::range::{Icdf8, Icdf16};

const CODE_TOP: u32 = 1 << 31;
const CODE_BOT: u32 = CODE_TOP >> 8;
const CODE_SHIFT: u32 = 23;

// A positive Q8 interval. The high byte stores the upper endpoint modulo
// 256. Zero denotes the first symbol of each strictly decreasing ICDF.
#[derive(Clone, Copy)]
pub(crate) struct Q8Interval(u16);

impl Q8Interval {
    pub(crate) const fn table<const N: usize>(values: &[u8; N]) -> [Self; N] {
        let mut intervals = [Self(0); N];
        let mut previous = 256u16;
        let mut i = 0;
        while i < N {
            let value = values[i] as u16;
            assert!(value < previous);
            intervals[i] = Self((previous << 8) | value);
            previous = if value == 0 { 256 } else { value };
            i += 1;
        }
        assert!(previous == 256);
        intervals
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeError {
    OutputTooLong,
    InvalidFrequency,
    InvalidSymbol,
    InvalidBitCount,
    InvalidSize,
    /// Output writes collided, or initial bits were patched before encoding them.
    OutputError,
    AlreadyFinished,
    BitCountOverflow,
    BackupTooSmall,
    InvalidCheckpoint,
}

/// Numeric encoder state, in the same order as the C oracle's `ec_ctx` fields.
/// This view is not an API for constructing arbitrary coder states.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncoderState {
    pub storage: u32,
    pub end_offs: u32,
    pub end_window: u32,
    pub nend_bits: u32,
    pub nbits_total: u32,
    pub offs: u32,
    pub rng: u32,
    pub val: u32,
    pub ext: u32,
    pub rem: i32,
    pub error: i32,
}

/// A state token paired with the caller-owned bytes copied by `checkpoint`.
/// Keep that byte backup unchanged until restoring this token.
#[derive(Clone, Copy, Debug)]
pub struct EncoderCheckpoint {
    state: EncoderState,
    buffer_address: usize,
    buffer_capacity: usize,
    finished: bool,
}

#[derive(Debug)]
pub struct RangeEncoder<'a> {
    output: &'a mut [u8],
    state: EncoderState,
    finished: bool,
    scratch_prefix_only: bool,
}

impl<'a> RangeEncoder<'a> {
    /// Initialize without modifying output bytes, exactly like `ec_enc_init`.
    pub fn new(output: &'a mut [u8]) -> Result<Self, EncodeError> {
        let storage = u32::try_from(output.len()).map_err(|_| EncodeError::OutputTooLong)?;
        Ok(Self {
            output,
            state: EncoderState {
                storage,
                end_offs: 0,
                end_window: 0,
                nend_bits: 0,
                nbits_total: 33,
                offs: 0,
                rng: CODE_TOP,
                val: 0,
                ext: 0,
                rem: -1,
                error: 0,
            },
            finished: false,
            scratch_prefix_only: false,
        })
    }

    /// Encode the nonempty interval `[low, high)` within `0..total`.
    pub fn encode(&mut self, low: u32, high: u32, total: u32) -> Result<(), EncodeError> {
        self.ready()?;
        self.check_interval(low, high, total)?;
        self.encode_interval(low, high, total, self.state.rng / total);
        self.status()
    }

    /// Encode with total frequency `1 << bits`, with `bits` in `0..=31`.
    pub fn encode_bin(&mut self, low: u32, high: u32, bits: u32) -> Result<(), EncodeError> {
        self.ready()?;
        if bits > 31 {
            return Err(EncodeError::InvalidBitCount);
        }
        let total = 1u32 << bits;
        self.check_interval(low, high, total)?;
        self.encode_interval(low, high, total, self.state.rng >> bits);
        self.status()
    }

    /// Encode a bit with probability `1/(1 << logp)` of being one.
    /// `logp == 0` is valid only for the certain event `true`.
    pub fn bit_logp(&mut self, value: bool, logp: u32) -> Result<(), EncodeError> {
        self.ready()?;
        if logp > 31 {
            return Err(EncodeError::InvalidBitCount);
        }
        let r = self.state.rng;
        let s = r >> logp;
        if s == 0 || (!value && s == r) {
            return Err(EncodeError::InvalidFrequency);
        }
        if value {
            self.state.val = self.state.val.wrapping_add(r - s);
        }
        self.state.rng = if value { s } else { r - s };
        self.normalize();
        self.status()
    }

    #[inline]
    pub(crate) fn interval_q8(&mut self, interval: Q8Interval) -> Result<(), EncodeError> {
        // Widen at the load site so packed_q8 can use the whole register.
        self.packed_q8(u32::from(interval.0))
    }

    #[inline(never)]
    fn packed_q8(&mut self, interval: u32) -> Result<(), EncodeError> {
        self.ready()?;
        let previous = interval >> 8;
        let value = interval & 255;
        // The table constructor has already rejected zero-width intervals.
        self.encode_positive_icdf(previous, value, 8, previous == 0)
    }

    /// Encode a nonzero-probability symbol from a validated inverse CDF.
    #[inline]
    pub fn icdf(&mut self, symbol: usize, model: &Icdf8<'_>) -> Result<(), EncodeError> {
        if model.precision() == 8 {
            self.icdf_q8(symbol, model.values())
        } else {
            self.icdf_values(symbol, model.values(), model.precision())
        }
    }

    // SILK always uses precision 8. Pass the validated slice in registers
    // and specialize the shift without replicating normalization at each call.
    #[inline(never)]
    fn icdf_q8(&mut self, symbol: usize, values: &[u8]) -> Result<(), EncodeError> {
        self.icdf_values(symbol, values, 8)
    }

    #[inline]
    fn icdf_values(&mut self, symbol: usize, values: &[u8], bits: u32) -> Result<(), EncodeError> {
        self.ready()?;
        let value = values
            .get(symbol)
            .copied()
            .ok_or(EncodeError::InvalidSymbol)? as u32;
        let previous = if symbol == 0 { 1 << bits } else { values[symbol - 1] as u32 };
        self.encode_icdf(previous, value, bits, symbol == 0)
    }

    pub fn icdf16(&mut self, symbol: usize, model: &Icdf16<'_>) -> Result<(), EncodeError> {
        self.ready()?;
        let value = model
            .values()
            .get(symbol)
            .copied()
            .ok_or(EncodeError::InvalidSymbol)? as u32;
        let previous = if symbol == 0 {
            1 << model.precision()
        } else {
            model.values()[symbol - 1] as u32
        };
        self.encode_icdf(previous, value, model.precision(), symbol == 0)
    }

    /// Encode a uniformly distributed integer, `value < total` and `total >= 2`.
    pub fn uint(&mut self, value: u32, total: u32) -> Result<(), EncodeError> {
        self.ready()?;
        if total < 2 {
            return Err(EncodeError::InvalidFrequency);
        }
        if value >= total {
            return Err(EncodeError::InvalidSymbol);
        }
        let max = total - 1;
        let bits = 32 - max.leading_zeros();
        if bits > 8 {
            let raw = bits - 8;
            let frequency = (max >> raw) + 1;
            let symbol = value >> raw;
            self.encode_interval(symbol, symbol + 1, frequency, self.state.rng / frequency);
            self.bits_unchecked(value & ((1 << raw) - 1), raw);
        } else {
            self.encode_interval(value, value + 1, total, self.state.rng / total);
        }
        self.status()
    }

    /// Append `0..=25` raw bits at the packet tail; zero bits require value zero.
    pub fn bits(&mut self, value: u32, bits: u32) -> Result<(), EncodeError> {
        self.ready()?;
        if bits > 25 {
            return Err(EncodeError::InvalidBitCount);
        }
        if value >= 1u32 << bits {
            return Err(EncodeError::InvalidSymbol);
        }
        if bits != 0 {
            self.bits_unchecked(value, bits);
        }
        self.status()
    }

    /// Replace up to eight already-encoded leading flags. Their original
    /// probabilities must be exact powers of two, as required by libopus.
    /// Too few range-coded bits sets the sticky C-compatible output error.
    pub fn patch_initial_bits(&mut self, value: u32, bits: u32) -> Result<(), EncodeError> {
        self.check_open()?;
        if bits > 8 {
            return Err(EncodeError::InvalidBitCount);
        }
        if value >= 1u32 << bits {
            return Err(EncodeError::InvalidSymbol);
        }
        let shift = 8 - bits;
        let mask = ((1u32 << bits) - 1) << shift;
        if self.state.offs > 0 {
            self.output[0] = ((self.output[0] as u32 & !mask) | value << shift) as u8;
        } else if self.state.rem >= 0 {
            self.state.rem = ((self.state.rem as u32 & !mask) | value << shift) as i32;
        } else if self.state.rng <= CODE_TOP >> bits {
            self.state.val = (self.state.val & !(mask << CODE_SHIFT)) | value << (CODE_SHIFT + shift);
        } else {
            self.state.error = -1;
        }
        self.status()
    }

    /// Reduce the active output budget and move already-written raw-tail bytes.
    /// Buffered carry/raw bits may still need room when `done` is called.
    pub fn shrink(&mut self, length: usize) -> Result<(), EncodeError> {
        self.check_open()?;
        let written = (self.state.offs + self.state.end_offs) as usize;
        if length > self.state.storage as usize || length < written {
            return Err(EncodeError::InvalidSize);
        }
        let old_end = self.state.storage as usize;
        let tail = self.state.end_offs as usize;
        self.output
            .copy_within(old_end - tail..old_end, length - tail);
        self.state.storage = length as u32;
        self.status()
    }

    /// Flush range/raw bits and zero unused bytes. Further encoding is rejected.
    /// On capacity failure the partial bytes and numeric state still match C.
    pub fn done(&mut self) -> Result<(), EncodeError> {
        self.check_open()?;
        let mut bits = (32 - (32 - self.state.rng.leading_zeros())) as i32;
        let mut mask = (CODE_TOP - 1) >> bits;
        let mut end = self.state.val.wrapping_add(mask) & !mask;
        if end | mask >= self.state.val.wrapping_add(self.state.rng) {
            bits += 1;
            mask >>= 1;
            end = self.state.val.wrapping_add(mask) & !mask;
        }
        while bits > 0 {
            self.carry_out(end >> CODE_SHIFT);
            end = end.wrapping_shl(8) & (CODE_TOP - 1);
            bits -= 8;
        }
        if self.state.rem >= 0 || self.state.ext > 0 {
            self.carry_out(0);
        }
        let mut window = self.state.end_window;
        let mut used = self.state.nend_bits;
        while used >= 8 {
            self.write_at_end(window & 255);
            window >>= 8;
            used -= 8;
        }
        if self.state.error == 0 {
            let storage = self.state.storage as usize;
            let front = self.state.offs as usize;
            let tail = self.state.end_offs as usize;
            self.output[front..storage - tail].fill(0);
            if used > 0 {
                if tail >= storage {
                    self.state.error = -1;
                } else {
                    let free_bits = (-bits) as u32;
                    if front + tail >= storage && free_bits < used {
                        window &= (1u32 << free_bits) - 1;
                        self.state.error = -1;
                    }
                    self.output[storage - tail - 1] |= window as u8;
                }
            }
        }
        self.finished = true;
        self.status()
    }

    /// Finalize if necessary and return the entire active packet buffer.
    pub fn finish(mut self) -> Result<&'a mut [u8], EncodeError> {
        if !self.finished {
            self.done()?;
        }
        self.status()?;
        let size = self.state.storage as usize;
        Ok(&mut self.output[..size])
    }

    pub fn tell(&self) -> u32 {
        self.state.nbits_total - (32 - self.state.rng.leading_zeros())
    }

    /// Account for an implicit bit budget without changing the arithmetic range
    /// or output bytes. CELT uses this after its all-silence flag.
    pub fn account_bits(&mut self, extra: u32) -> Result<(), EncodeError> {
        self.check_open()?;
        let total = self
            .state
            .nbits_total
            .checked_add(extra)
            .filter(|&v| v <= i32::MAX as u32)
            .ok_or(EncodeError::BitCountOverflow)?;
        self.state.nbits_total = total;
        self.status()
    }

    pub fn tell_frac(&self) -> u32 {
        const CORRECTION: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];
        let l = 32 - self.state.rng.leading_zeros();
        let r = self.state.rng >> (l - 16);
        let b = (r >> 12) - 8;
        let b = b + u32::from(r > CORRECTION[b as usize]);
        self.state
            .nbits_total
            .wrapping_shl(3)
            .wrapping_sub((l << 3) + b)
    }

    pub fn has_error(&self) -> bool {
        self.state.error != 0
    }
    pub fn is_finished(&self) -> bool {
        self.finished
    }
    pub fn range_bytes(&self) -> u32 {
        self.state.offs
    }
    pub fn snapshot(&self) -> EncoderState {
        self.state
    }
    pub fn buffer(&self) -> &[u8] {
        &self.output[..self.state.storage as usize]
    }

    /// Internal SILK trials only. The caller must finalize before reading
    /// the packet, so done() overwrites any stale bytes after the prefix.
    pub(crate) fn new_silk_scratch(output: &'a mut [u8]) -> Result<Self, EncodeError> {
        let mut coder = Self::new(output)?;
        coder.scratch_prefix_only = true;
        Ok(coder)
    }

    fn backup_size(&self, state: &EncoderState, finished: bool) -> usize {
        if self.scratch_prefix_only && !finished && state.end_offs == 0 {
            state.offs as usize
        } else {
            state.storage as usize
        }
    }

    /// Save numeric state **and** all active bytes into caller-owned storage.
    /// This includes delayed-carry and raw-tail writes, patches and unused bytes.
    pub fn checkpoint(&self, backup: &mut [u8]) -> Result<EncoderCheckpoint, EncodeError> {
        let size = self.backup_size(&self.state, self.finished);
        if backup.len() < size {
            return Err(EncodeError::BackupTooSmall);
        }
        backup[..size].copy_from_slice(&self.output[..size]);
        Ok(EncoderCheckpoint {
            state: self.state,
            buffer_address: self.output.as_ptr() as usize,
            buffer_capacity: self.output.len(),
            finished: self.finished,
        })
    }

    /// Restore a token to the same output buffer using its unchanged byte backup.
    pub fn restore(&mut self, checkpoint: EncoderCheckpoint, backup: &[u8]) -> Result<(), EncodeError> {
        if checkpoint.buffer_address != self.output.as_ptr() as usize || checkpoint.buffer_capacity != self.output.len() {
            return Err(EncodeError::InvalidCheckpoint);
        }
        let size = self.backup_size(&checkpoint.state, checkpoint.finished);
        if backup.len() < size {
            return Err(EncodeError::BackupTooSmall);
        }
        self.output[..size].copy_from_slice(&backup[..size]);
        self.state = checkpoint.state;
        self.finished = checkpoint.finished;
        Ok(())
    }

    fn ready(&self) -> Result<(), EncodeError> {
        self.check_open()?;
        // All updates cap nbits_total at i32::MAX. Adding the margin cannot
        // wrap u32 and lets the compiler test the sign bit directly.
        if self.state.nbits_total.wrapping_add(64) > i32::MAX as u32 {
            return Err(EncodeError::BitCountOverflow);
        }
        Ok(())
    }

    fn check_open(&self) -> Result<(), EncodeError> {
        if self.finished { Err(EncodeError::AlreadyFinished) } else { Ok(()) }
    }

    fn status(&self) -> Result<(), EncodeError> {
        if self.state.error == 0 {
            Ok(())
        } else {
            Err(EncodeError::OutputError)
        }
    }

    fn check_interval(&self, low: u32, high: u32, total: u32) -> Result<(), EncodeError> {
        if total == 0 || total > self.state.rng || low >= high || high > total {
            Err(EncodeError::InvalidFrequency)
        } else {
            Ok(())
        }
    }

    fn encode_interval(&mut self, low: u32, high: u32, total: u32, r: u32) {
        if low > 0 {
            self.state.val = self
                .state
                .val
                .wrapping_add(self.state.rng - r * (total - low));
            self.state.rng = r * (high - low);
        } else {
            self.state.rng -= r * (total - high);
        }
        self.normalize();
    }

    fn encode_icdf(&mut self, previous: u32, value: u32, bits: u32, first: bool) -> Result<(), EncodeError> {
        if previous == value {
            return Err(EncodeError::InvalidSymbol);
        }
        self.encode_positive_icdf(previous, value, bits, first)
    }

    #[inline]
    fn encode_positive_icdf(&mut self, previous: u32, value: u32, bits: u32, first: bool) -> Result<(), EncodeError> {
        let r = self.state.rng >> bits;
        // The first-symbol distinction matters for leading zero-probability
        // entries: the C ICDF operation does not use generic low==0 handling.
        // After the first symbol, previous > value and both are <= 2^bits,
        // so each product/subtraction fits within rng. Express the C unsigned
        // operations explicitly: checked builds otherwise emit UMULL and panic
        // branches for these already-proven bounds on every encoded symbol.
        if first {
            self.state.rng = self.state.rng.wrapping_sub(r.wrapping_mul(value));
        } else {
            self.state.val = self
                .state
                .val
                .wrapping_add(self.state.rng.wrapping_sub(r.wrapping_mul(previous)));
            self.state.rng = r.wrapping_mul(previous.wrapping_sub(value));
        }
        self.normalize();
        self.status()
    }

    fn bits_unchecked(&mut self, value: u32, bits: u32) {
        let mut window = self.state.end_window;
        let mut used = self.state.nend_bits;
        if used + bits > 32 {
            loop {
                self.write_at_end(window & 255);
                window >>= 8;
                used -= 8;
                if used < 8 {
                    break;
                }
            }
        }
        window |= value << used;
        self.state.end_window = window;
        self.state.nend_bits = used + bits;
        self.state.nbits_total += bits;
    }

    fn write_byte(&mut self, value: u32) {
        if self.state.offs >= self.state.storage - self.state.end_offs {
            self.state.error = -1;
        } else {
            self.output[self.state.offs as usize] = value as u8;
            self.state.offs += 1;
        }
    }

    fn write_at_end(&mut self, value: u32) {
        if self.state.offs >= self.state.storage - self.state.end_offs {
            self.state.error = -1;
        } else {
            self.state.end_offs += 1;
            self.output[(self.state.storage - self.state.end_offs) as usize] = value as u8;
        }
    }

    fn carry_out(&mut self, value: u32) {
        if value != 255 {
            let carry = value >> 8;
            if self.state.rem >= 0 {
                self.write_byte(self.state.rem as u32 + carry);
            }
            let symbol = (255 + carry) & 255;
            while self.state.ext > 0 {
                self.write_byte(symbol);
                self.state.ext -= 1;
            }
            self.state.rem = (value & 255) as i32;
        } else {
            self.state.ext += 1;
        }
    }

    fn normalize(&mut self) {
        while self.state.rng <= CODE_BOT {
            self.carry_out(self.state.val >> CODE_SHIFT);
            self.state.val = self.state.val.wrapping_shl(8) & (CODE_TOP - 1);
            self.state.rng <<= 8;
            // ready() reserved 64 bits. A nonzero range needs at most three shifts.
            self.state.nbits_total = self.state.nbits_total.wrapping_add(8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_intervals_match_each_icdf_in_a_concatenated_table() {
        const TABLE: [Q8Interval; 6] = Q8Interval::table(&[255, 1, 0, 0, 112, 0]);
        let mut a = [0; 32];
        let mut b = a;
        let mut packed = RangeEncoder::new(&mut a).unwrap();
        let mut reference = RangeEncoder::new(&mut b).unwrap();
        let mut intervals = TABLE.into_iter();
        for values in [&[255, 1, 0][..], &[0], &[112, 0]] {
            let model = Icdf8::new(values, 8).unwrap();
            for symbol in 0..values.len() {
                packed.interval_q8(intervals.next().unwrap()).unwrap();
                reference.icdf(symbol, &model).unwrap();
                assert_eq!(packed.snapshot(), reference.snapshot());
            }
        }
        assert_eq!(packed.finish().unwrap(), reference.finish().unwrap());
    }

    #[test]
    fn bit_count_margin_includes_the_last_legal_symbol() {
        let mut data = [0; 32];
        let mut enc = RangeEncoder::new(&mut data).unwrap();
        let margin = i32::MAX as u32 - 64;
        enc.account_bits(margin - enc.snapshot().nbits_total)
            .unwrap();
        enc.bit_logp(true, 8).unwrap();
        assert_eq!(enc.bit_logp(true, 8), Err(EncodeError::BitCountOverflow));
        enc.account_bits(i32::MAX as u32 - enc.snapshot().nbits_total)
            .unwrap();
        assert_eq!(enc.bit_logp(true, 8), Err(EncodeError::BitCountOverflow));
    }

    #[test]
    fn silk_scratch_discards_only_unused_bytes_across_trials() {
        let mut a = [0xa5; 128];
        let mut b = a;
        let mut scratch = RangeEncoder::new_silk_scratch(&mut a).unwrap();
        let mut full = RangeEncoder::new(&mut b).unwrap();
        for enc in [&mut scratch, &mut full] {
            let mut base = [0; 128];
            let mut lower = [0; 128];
            let start = enc.checkpoint(&mut base).unwrap();
            for _ in 0..50 {
                enc.bit_logp(true, 3).unwrap();
            }
            let saved = enc.checkpoint(&mut lower).unwrap();
            enc.restore(start, &base).unwrap();
            for _ in 0..200 {
                enc.bit_logp(false, 1).unwrap();
            }
            enc.restore(saved, &lower).unwrap();
            enc.patch_initial_bits(2, 2).unwrap();
            enc.shrink(32).unwrap();
            enc.done().unwrap();
        }
        assert_eq!(scratch.snapshot(), full.snapshot());
        assert_eq!(scratch.buffer(), full.buffer());
    }

    #[test]
    fn rejects_invalid_arguments_without_changing_bytes_or_state() {
        let mut bytes = [0x5a; 32];
        let mut enc = RangeEncoder::new(&mut bytes).unwrap();
        let before = enc.snapshot();
        assert_eq!(enc.encode(0, 0, 1), Err(EncodeError::InvalidFrequency));
        assert_eq!(enc.encode_bin(0, 1, 32), Err(EncodeError::InvalidBitCount));
        assert_eq!(enc.bit_logp(false, 0), Err(EncodeError::InvalidFrequency));
        assert_eq!(enc.uint(2, 2), Err(EncodeError::InvalidSymbol));
        assert_eq!(enc.bits(1, 0), Err(EncodeError::InvalidSymbol));
        assert_eq!(enc.bits(0, 26), Err(EncodeError::InvalidBitCount));
        assert_eq!(enc.patch_initial_bits(256, 8), Err(EncodeError::InvalidSymbol));
        assert_eq!(enc.shrink(33), Err(EncodeError::InvalidSize));
        assert_eq!(enc.snapshot(), before);
        assert_eq!(enc.buffer(), &[0x5a; 32]);
        let model = Icdf8::new(&[200, 200, 0], 8).unwrap();
        assert_eq!(enc.icdf(1, &model), Err(EncodeError::InvalidSymbol));
        assert_eq!(enc.snapshot(), before);
    }

    #[test]
    fn checkpoint_restores_patches_tail_bytes_shrink_and_finalization() {
        let mut bytes = [0x5a; 128];
        let mut backup = [0; 128];
        let mut enc = RangeEncoder::new(&mut bytes).unwrap();
        enc.encode_bin(0, 1, 8).unwrap();
        enc.bits(0x1ffffff, 25).unwrap();
        enc.bits(0x1ffffff, 25).unwrap();
        let checkpoint = enc.checkpoint(&mut backup).unwrap();
        let state = enc.snapshot();
        enc.patch_initial_bits(255, 8).unwrap();
        enc.shrink(16).unwrap();
        enc.uint(999_999, 1_000_000).unwrap();
        enc.done().unwrap();
        enc.restore(checkpoint, &backup).unwrap();
        assert_eq!(enc.snapshot(), state);
        assert_eq!(enc.buffer(), backup);
        assert!(!enc.is_finished());
        enc.uint(12, 17).unwrap();
        enc.done().unwrap();
        assert_eq!(enc.uint(1, 2), Err(EncodeError::AlreadyFinished));
        assert_eq!(enc.done(), Err(EncodeError::AlreadyFinished));
    }
}
