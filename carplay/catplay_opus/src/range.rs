//! The Opus entropy decoder, including the raw-bit stream at the packet tail.
//!
//! This is a direct, integer-only port of the classical libopus range coder.
//! Input is borrowed; neither construction nor decoding allocates. The input
//! is implicitly padded with zero bytes, as in libopus. Consequently, reaching
//! the end of the slice is **not** itself a corruption error: the future packet
//! decoder must also check its bit budget with [`RangeDecoder::tell`].
//!
//! C API preconditions are checked here. Inverse CDFs are validated once at
//! construction, so decoding a symbol does not rescan the entire model.

const CODE_TOP: u32 = 1 << 31;
const CODE_BOT: u32 = CODE_TOP >> 8;
const CODE_EXTRA: u32 = 7;

/// A misuse of the entropy decoder API, distinct from a corrupt coded integer.
/// Rejected operations do not change the decoder state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RangeError {
    /// The reference format uses a 32-bit storage length.
    InputTooLong,
    /// A new logical storage length would extend the current input.
    InvalidSize,
    /// A frequency is zero, too large for the current range, or inconsistent.
    InvalidFrequency,
    /// The bit width is outside the operation's supported interval.
    InvalidBitCount,
    /// An inverse CDF is empty, increases, exceeds its precision, or lacks a zero terminator.
    InvalidIcdf,
    /// A cumulative-frequency query is awaiting its corresponding update.
    UpdateRequired,
    /// No cumulative-frequency query precedes the update.
    NoPendingUpdate,
    /// The update does not match the query's total or decoded interval.
    InvalidUpdate,
    /// More than the representable reference bit-counter range was requested.
    BitCountOverflow,
}

/// An already validated 8-bit inverse CDF. Equal adjacent entries are allowed.
#[derive(Clone, Copy, Debug)]
pub struct Icdf8<'a> {
    values: &'a [u8],
    precision: u32,
}

impl<'a> Icdf8<'a> {
    pub(crate) fn values(&self) -> &'a [u8] {
        self.values
    }

    pub(crate) fn precision(&self) -> u32 {
        self.precision
    }

    /// Validate an inverse CDF with `precision` in `0..=8`.
    pub fn new(values: &'a [u8], precision: u32) -> Result<Self, RangeError> {
        if precision > 8 {
            return Err(RangeError::InvalidBitCount);
        }
        validate_icdf(values.iter().map(|&v| u32::from(v)), precision)?;
        Ok(Self { values, precision })
    }
}

/// Compile-time validated concatenated 8-bit models and cached prefix lengths.
/// Each offset resolves to its first zero, matching the SILK table convention.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StaticIcdf8 {
    values: &'static [u8],
    lengths: &'static [u8],
}

impl StaticIcdf8 {
    pub(crate) const fn lengths<const N: usize>(values: &[u8; N]) -> [u8; N] {
        let mut lengths = [0; N];
        let mut i = N;
        let mut length = 0_usize;
        while i > 0 {
            i -= 1;
            if values[i] == 0 {
                length = 1;
            } else {
                assert!(length > 0 && values[i] >= values[i + 1]);
                length += 1;
            }
            assert!(length <= u8::MAX as usize);
            lengths[i] = length as u8;
        }
        lengths
    }

    pub(crate) const fn new(values: &'static [u8], lengths: &'static [u8]) -> Self {
        assert!(!values.is_empty() && values.len() == lengths.len());
        let mut i = values.len();
        let mut length = 0_usize;
        while i > 0 {
            i -= 1;
            if values[i] == 0 {
                length = 1;
            } else {
                assert!(length > 0 && values[i] >= values[i + 1]);
                length += 1;
            }
            assert!(length == lengths[i] as usize);
        }
        Self { values, lengths }
    }

    pub(crate) fn model(&self, offset: usize) -> Icdf8<'static> {
        let length = usize::from(self.lengths[offset]);
        Icdf8 {
            values: &self.values[offset..offset + length],
            precision: 8,
        }
    }

    pub(crate) const fn len(&self) -> usize {
        self.values.len()
    }
}

/// An already validated 16-bit inverse CDF. Equal adjacent entries are allowed.
#[derive(Clone, Copy, Debug)]
pub struct Icdf16<'a> {
    values: &'a [u16],
    precision: u32,
}

impl<'a> Icdf16<'a> {
    pub(crate) fn values(&self) -> &'a [u16] {
        self.values
    }

    pub(crate) fn precision(&self) -> u32 {
        self.precision
    }

    /// Validate an inverse CDF with `precision` in `0..=16`.
    pub fn new(values: &'a [u16], precision: u32) -> Result<Self, RangeError> {
        if precision > 16 {
            return Err(RangeError::InvalidBitCount);
        }
        validate_icdf(values.iter().map(|&v| u32::from(v)), precision)?;
        Ok(Self { values, precision })
    }
}

fn validate_icdf(values: impl Iterator<Item = u32>, precision: u32) -> Result<(), RangeError> {
    let mut previous = 1u32 << precision;
    let mut seen = false;
    for value in values {
        if value > previous {
            return Err(RangeError::InvalidIcdf);
        }
        previous = value;
        seen = true;
    }
    if !seen || previous != 0 {
        return Err(RangeError::InvalidIcdf);
    }
    Ok(())
}

/// A read-only view of the reference coder's numeric state.
///
/// The field order is also used by the native differential-test adapter. It is
/// not a serialized stream format or an API for restoring arbitrary state.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecoderState {
    pub storage: u32,
    pub end_offs: u32,
    pub end_window: u32,
    pub nend_bits: u32,
    pub nbits_total: u32,
    pub offs: u32,
    pub rng: u32,
    pub val: u32,
    pub ext: u32,
    pub rem: u32,
    pub error: u32,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    total: u32,
    cumulative: u32,
}

/// Allocation-free, forward range decoder plus backward raw-bit reader.
#[derive(Clone, Debug)]
pub struct RangeDecoder<'a> {
    input: &'a [u8],
    state: DecoderState,
    pending: Option<Pending>,
}

/// A SILK frame has at most 20 blocks. Each block consumes at most
/// 11 sums, 15 tree splits, 160 low bits and 16 signs. Reserve the
/// normalization headroom for all 4041 symbols including the rate.
pub(crate) struct PulseRange<'r, 'a>(&'r mut RangeDecoder<'a>);

impl PulseRange<'_, '_> {
    #[inline]
    pub(crate) fn binary(&mut self, p: u8) -> bool {
        self.0.binary_q8_inner(p)
    }

    pub(crate) fn symbol(&mut self, table: &StaticIcdf8, offset: usize) -> usize {
        let values = &table.values[offset..];
        self.0.icdf_impl(values.iter().map(|&v| u32::from(v)), 8)
    }
}

impl<'a> RangeDecoder<'a> {
    /// Begin decoding a borrowed entropy-coded payload, including an empty one.
    pub fn new(input: &'a [u8]) -> Result<Self, RangeError> {
        let storage = u32::try_from(input.len()).map_err(|_| RangeError::InputTooLong)?;
        let mut decoder = Self {
            input,
            state: DecoderState {
                storage,
                end_offs: 0,
                end_window: 0,
                nend_bits: 0,
                nbits_total: 32 + 1 - ((32 - CODE_EXTRA) / 8) * 8,
                offs: 0,
                rng: 1 << CODE_EXTRA,
                val: 0,
                // ec_dec_init does not initialize ext; no operation may use it
                // before decode/decode_bin. Zero gives deterministic snapshots.
                ext: 0,
                rem: 0,
                error: 0,
            },
            pending: None,
        };
        decoder.state.rem = decoder.read_byte();
        decoder.state.val = decoder.state.rng - 1 - (decoder.state.rem >> (8 - CODE_EXTRA));
        decoder.normalize();
        Ok(decoder)
    }

    /// Query the next cumulative frequency in `0..total`.
    ///
    /// `total` must be nonzero and no larger than the current numeric range.
    /// Follow this with exactly one matching [`Self::update`] before any other
    /// decoding operation.
    pub fn decode(&mut self, total: u32) -> Result<u32, RangeError> {
        self.ready()?;
        if total == 0 || total > self.state.rng {
            return Err(RangeError::InvalidFrequency);
        }
        self.state.ext = self.state.rng / total;
        let value = total - (self.state.val / self.state.ext + 1).min(total);
        self.pending = Some(Pending { total, cumulative: value });
        Ok(value)
    }

    /// Equivalent to [`Self::decode`] with total frequency `1 << bits`.
    /// `bits` must be in `0..=31` and its total must fit the current range.
    pub fn decode_bin(&mut self, bits: u32) -> Result<u32, RangeError> {
        self.ready()?;
        if bits > 31 {
            return Err(RangeError::InvalidBitCount);
        }
        let total = 1u32 << bits;
        if total > self.state.rng {
            return Err(RangeError::InvalidFrequency);
        }
        self.state.ext = self.state.rng >> bits;
        let value = total - (self.state.val / self.state.ext + 1).min(total);
        self.pending = Some(Pending { total, cumulative: value });
        Ok(value)
    }

    /// Commit the queried symbol interval `[low, high)` with the same `total`.
    /// The interval must contain the preceding query's result.
    pub fn update(&mut self, low: u32, high: u32, total: u32) -> Result<(), RangeError> {
        let pending = self.pending.ok_or(RangeError::NoPendingUpdate)?;
        if total != pending.total || low > pending.cumulative || high <= pending.cumulative || high > total {
            return Err(RangeError::InvalidUpdate);
        }
        self.update_unchecked(low, high, total);
        self.pending = None;
        Ok(())
    }

    /// Decode a bit whose probability of being one is `1 / (1 << logp)`.
    /// `logp` must be in `0..=31` and leave a nonzero subrange.
    pub fn bit_logp(&mut self, logp: u32) -> Result<bool, RangeError> {
        self.ready()?;
        if logp > 31 {
            return Err(RangeError::InvalidBitCount);
        }
        let r = self.state.rng;
        let s = r >> logp;
        if s == 0 {
            return Err(RangeError::InvalidFrequency);
        }
        let bit = self.state.val < s;
        if !bit {
            self.state.val -= s;
        }
        self.state.rng = if bit { s } else { r - s };
        self.normalize();
        Ok(bit)
    }

    /// Decode one symbol with a previously validated 8-bit inverse CDF.
    pub fn icdf(&mut self, model: &Icdf8<'_>) -> Result<usize, RangeError> {
        self.ready()?;
        Ok(self.icdf_impl(model.values.iter().map(|&v| u32::from(v)), model.precision))
    }

    pub(crate) fn pulse_range(&mut self) -> Result<PulseRange<'_, 'a>, RangeError> {
        self.ready()?;
        if self.state.nbits_total > i32::MAX as u32 - 4041 * 24 - 64 {
            return Err(RangeError::BitCountOverflow);
        }
        Ok(PulseRange(self))
    }

    /// Two-symbol Q8 inverse CDF [p, 0]. As in ec_dec_icdf, truncate
    /// the range before the multiply, including for the LSB model.
    #[inline]
    fn binary_q8_inner(&mut self, p: u8) -> bool {
        let r = self.state.rng;
        let split = (r >> 8) * u32::from(p);
        let one = self.state.val < split;
        // The zero branch has val >= split, and p <= 255 ensures split <= r.
        if !one {
            self.state.val = self.state.val.wrapping_sub(split);
        }
        self.state.rng = if one { split } else { r.wrapping_sub(split) };
        self.normalize();
        one
    }

    /// Each suffix of a static SILK table reaches zero within 255
    /// entries. The first zero always selects a symbol, so the decoder
    /// need not load the cached length or construct a temporary model.
    pub(crate) fn icdf_static(&mut self, table: &StaticIcdf8, offset: usize) -> Result<u8, RangeError> {
        self.ready()?;
        let values = &table.values[offset..];
        Ok(self.icdf_impl(values.iter().map(|&v| u32::from(v)), 8) as u8)
    }

    /// Decode one symbol with a previously validated 16-bit inverse CDF.
    pub fn icdf16(&mut self, model: &Icdf16<'_>) -> Result<usize, RangeError> {
        self.ready()?;
        Ok(self.icdf_impl(model.values.iter().map(|&v| u32::from(v)), model.precision))
    }

    /// Decode a uniformly distributed integer in `0..total`, where `total >= 2`.
    ///
    /// Invalid coded integers set [`Self::has_error`] and are clamped to
    /// `total - 1`, exactly like `ec_dec_uint`; this is not an API error.
    pub fn uint(&mut self, total: u32) -> Result<u32, RangeError> {
        self.ready()?;
        if total < 2 {
            return Err(RangeError::InvalidFrequency);
        }
        let max = total - 1;
        let bits = 32 - max.leading_zeros();
        if bits > 8 {
            let raw_bits = bits - 8;
            let frequency = (max >> raw_bits) + 1;
            let symbol = self.decode(frequency)?;
            self.update(symbol, symbol + 1, frequency)?;
            let value = (symbol << raw_bits) | self.bits_unchecked(raw_bits);
            if value <= max {
                Ok(value)
            } else {
                self.state.error = 1;
                Ok(max)
            }
        } else {
            let symbol = self.decode(total)?;
            self.update(symbol, symbol + 1, total)?;
            Ok(symbol)
        }
    }

    /// Read `0..=25` raw bits from the end of the input, least significant first.
    pub fn bits(&mut self, bits: u32) -> Result<u32, RangeError> {
        self.ready()?;
        if bits > 25 {
            return Err(RangeError::InvalidBitCount);
        }
        Ok(self.bits_unchecked(bits))
    }

    /// Whole-bit usage, including the range coder's conservative rounding.
    pub fn tell(&self) -> u32 {
        self.state.nbits_total - (32 - self.state.rng.leading_zeros())
    }

    /// Bit usage in eighths of a bit, matching `ec_tell_frac` modulo `2^32`.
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

    /// Whether a non-power-of-two integer overflowed its coded range.
    /// This does not detect every truncated or otherwise invalid packet.
    pub fn has_error(&self) -> bool {
        self.state.error != 0
    }

    /// The number of bytes actually fetched from the front of the input.
    pub fn range_bytes(&self) -> u32 {
        self.state.offs
    }

    /// Inspect numeric state for differential tests and decoder integration.
    pub fn snapshot(&self) -> DecoderState {
        self.state
    }

    /// Remove trailing packet storage after parsing an Opus redundancy header.
    ///
    /// This changes only the logical length, exactly like assigning C's
    /// `ec_dec.storage`. Already-buffered range/raw bits and byte offsets remain
    /// unchanged, even if a forward offset exceeds the new length. Future reads
    /// beyond the shorter input still return zero, as required by the coder.
    pub fn shrink_storage(&mut self, length: usize) -> Result<(), RangeError> {
        if self.pending.is_some() {
            return Err(RangeError::UpdateRequired);
        }
        if length > self.state.storage as usize {
            return Err(RangeError::InvalidSize);
        }
        self.state.storage = length as u32;
        Ok(())
    }

    /// Account for implicit bits without consuming bytes or changing the
    /// arithmetic range. Used by CELT after its all-silence flag.
    pub fn account_bits(&mut self, extra: u32) -> Result<(), RangeError> {
        if self.pending.is_some() {
            return Err(RangeError::UpdateRequired);
        }
        let total = self
            .state
            .nbits_total
            .checked_add(extra)
            .filter(|&v| v <= i32::MAX as u32)
            .ok_or(RangeError::BitCountOverflow)?;
        self.state.nbits_total = total;
        Ok(())
    }

    fn ready(&self) -> Result<(), RangeError> {
        if self.pending.is_some() {
            return Err(RangeError::UpdateRequired);
        }
        // A public operation adds at most 24 normalization bits + 25 raw bits.
        // C uses a signed int counter; stop before its representable range.
        if self.state.nbits_total > i32::MAX as u32 - 64 {
            return Err(RangeError::BitCountOverflow);
        }
        Ok(())
    }

    fn read_byte(&mut self) -> u32 {
        if self.state.offs < self.state.storage {
            let byte = self.input[self.state.offs as usize];
            self.state.offs += 1;
            u32::from(byte)
        } else {
            0
        }
    }

    fn read_byte_from_end(&mut self) -> u32 {
        if self.state.end_offs < self.state.storage {
            self.state.end_offs += 1;
            u32::from(self.input[(self.state.storage - self.state.end_offs) as usize])
        } else {
            0
        }
    }

    fn normalize(&mut self) {
        // Every caller preserves rng > 0 and val < rng. At most three
        // iterations are needed, including for a one-unit symbol interval.
        if self.state.rng <= CODE_BOT {
            self.normalize_slow();
        }
    }

    // Keep byte refill and its live state out of the signed pulse and ICDF loops.
    #[inline(never)]
    fn normalize_slow(&mut self) {
        loop {
            self.state.nbits_total += 8;
            self.state.rng <<= 8;
            let previous = self.state.rem;
            self.state.rem = self.read_byte();
            let symbol = ((previous << 8) | self.state.rem) >> (8 - CODE_EXTRA);
            self.state.val = self.state.val.wrapping_shl(8).wrapping_add(255 & !symbol) & (CODE_TOP - 1);
            if self.state.rng > CODE_BOT {
                break;
            }
        }
    }

    fn update_unchecked(&mut self, low: u32, high: u32, total: u32) {
        let s = self.state.ext * (total - high);
        self.state.val -= s;
        self.state.rng = if low > 0 {
            self.state.ext * (high - low)
        } else {
            self.state.rng - s
        };
        self.normalize();
    }

    fn icdf_impl(&mut self, values: impl Iterator<Item = u32>, precision: u32) -> usize {
        let mut s = self.state.rng;
        let d = self.state.val;
        let r = s >> precision;
        let mut index = 0usize;
        for value in values {
            let t = s;
            // Validated ICDF entries decrease from at most 2^precision.
            // Thus s <= t <= rng. As in ec_dec_icdf all operations fit
            // u32 without a widening multiply or per-entry overflow test.
            s = r.wrapping_mul(value);
            if d >= s {
                self.state.val = d.wrapping_sub(s);
                self.state.rng = t.wrapping_sub(s);
                self.normalize();
                return index;
            }
            // All callers pass finite slice iterators, so index cannot wrap.
            index = index.wrapping_add(1);
        }
        // Construction requires a zero terminator, which always selects a
        // symbol because d is unsigned. The loop therefore always returns.
        unreachable!("validated inverse CDF must terminate")
    }

    fn bits_unchecked(&mut self, bits: u32) -> u32 {
        let mut window = self.state.end_window;
        let mut available = self.state.nend_bits;
        if available < bits {
            loop {
                window |= self.read_byte_from_end() << available;
                available += 8;
                if available > 24 {
                    break;
                }
            }
        }
        let value = window & ((1u32 << bits) - 1);
        self.state.end_window = window >> bits;
        self.state.nend_bits = available - bits;
        self.state.nbits_total += bits;
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_payload_is_zero_padded_and_starts_at_one_bit() {
        let mut decoder = RangeDecoder::new(&[]).unwrap();
        assert_eq!(decoder.tell(), 1);
        assert_eq!(decoder.tell_frac(), 8);
        assert_eq!(decoder.range_bytes(), 0);
        for width in 0..=25 {
            assert_eq!(decoder.bits(width), Ok(0));
        }
        assert!(!decoder.has_error());
    }

    #[test]
    fn invalid_models_are_rejected_before_decode() {
        assert!(matches!(Icdf8::new(&[], 8), Err(RangeError::InvalidIcdf)));
        assert!(matches!(Icdf8::new(&[1], 8), Err(RangeError::InvalidIcdf)));
        assert!(matches!(Icdf8::new(&[2, 3, 0], 8), Err(RangeError::InvalidIcdf)));
        assert!(matches!(Icdf8::new(&[129, 0], 7), Err(RangeError::InvalidIcdf)));
        assert!(matches!(Icdf8::new(&[0], 9), Err(RangeError::InvalidBitCount)));
        assert!(matches!(Icdf16::new(&[0], 17), Err(RangeError::InvalidBitCount)));
        assert!(matches!(Icdf16::new(&[32769, 0], 15), Err(RangeError::InvalidIcdf)));
        assert!(Icdf8::new(&[1, 1, 0, 0], 0).is_ok());
        assert!(Icdf16::new(&[65535, 65535, 0], 16).is_ok());
    }

    #[test]
    fn rejected_calls_preserve_state_and_pending_query() {
        let mut decoder = RangeDecoder::new(&[0xa6, 0xc3, 0x12, 0xfe]).unwrap();
        let initial = decoder.snapshot();
        assert_eq!(decoder.decode(0), Err(RangeError::InvalidFrequency));
        assert_eq!(decoder.decode(u32::MAX), Err(RangeError::InvalidFrequency));
        assert_eq!(decoder.decode_bin(32), Err(RangeError::InvalidBitCount));
        assert_eq!(decoder.bits(26), Err(RangeError::InvalidBitCount));
        assert_eq!(decoder.uint(1), Err(RangeError::InvalidFrequency));
        assert_eq!(decoder.bit_logp(32), Err(RangeError::InvalidBitCount));
        assert_eq!(decoder.update(0, 1, 2), Err(RangeError::NoPendingUpdate));
        assert_eq!(decoder.snapshot(), initial);
        let cumulative = decoder.decode(100).unwrap();
        let pending = decoder.snapshot();
        assert_eq!(decoder.decode(100), Err(RangeError::UpdateRequired));
        assert_eq!(decoder.bits(0), Err(RangeError::UpdateRequired));
        assert_eq!(decoder.update(cumulative, cumulative + 1, 101), Err(RangeError::InvalidUpdate));
        assert_eq!(decoder.update(cumulative, cumulative, 100), Err(RangeError::InvalidUpdate));
        assert_eq!(decoder.snapshot(), pending);
        decoder.update(cumulative, cumulative + 1, 100).unwrap();
        assert_eq!(decoder.update(0, 1, 100), Err(RangeError::NoPendingUpdate));
        decoder.bits(1).unwrap();
    }

    #[test]
    fn bit_counter_guard_is_transactional() {
        let mut decoder = RangeDecoder::new(&[]).unwrap();
        decoder.state.nbits_total = i32::MAX as u32 - 63;
        let snapshot = decoder.snapshot();
        assert_eq!(decoder.uint(300), Err(RangeError::BitCountOverflow));
        assert_eq!(decoder.snapshot(), snapshot);
    }

    #[test]
    fn cloned_coder_preserves_borrowed_state() {
        let bytes = [0x3f, 0x12, 0x8e, 0xb9, 0x2a];
        let mut decoder = RangeDecoder::new(&bytes).unwrap();
        decoder.uint(1000).unwrap();
        let mut checkpoint = decoder.clone();
        for total in [2, 256, 257, 65536, u32::MAX] {
            assert_eq!(decoder.uint(total), checkpoint.uint(total));
            assert_eq!(decoder.snapshot(), checkpoint.snapshot());
        }
    }
}

#[cfg(test)]
mod static_metadata_regression {
    use super::*;
    #[test]
    fn cached_prefixes_match_checked_models_including_equal_entries() {
        const DATA: [u8; 8] = [250, 120, 0, 200, 200, 40, 0, 0];
        const LENGTHS: [u8; 8] = StaticIcdf8::lengths(&DATA);
        const MODELS: StaticIcdf8 = StaticIcdf8::new(&DATA, &LENGTHS);
        for start in 0..DATA.len() {
            let end = start + DATA[start..].iter().position(|&x| x == 0).unwrap() + 1;
            let checked = Icdf8::new(&DATA[start..end], 8).unwrap();
            let cached = MODELS.model(start);
            assert_eq!(cached.values, checked.values);
            assert_eq!(cached.precision, checked.precision);
        }
    }
}

#[test]
fn pulse_frame_reserves_normalization_headroom() {
    let mut decoder = RangeDecoder::new(&[]).unwrap();
    decoder.state.nbits_total = i32::MAX as u32 - 4041 * 24 - 64;
    assert!(decoder.pulse_range().is_ok());
    decoder.state.nbits_total += 1;
    assert!(matches!(decoder.pulse_range(), Err(RangeError::BitCountOverflow)));
}
