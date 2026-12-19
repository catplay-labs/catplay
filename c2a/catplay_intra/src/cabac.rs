use super::cabac_tables::{I_CONTEXT_INIT, RANGE_LPS, TRANSITION};

// RV32 without Zbb expands ctlz into software bit spreading and popcount.
// CABAC only renormalizes subranges 2..511, so an 8-bit index is sufficient.
#[cfg(any(test, all(target_arch = "riscv32", not(target_feature = "zbb"))))]
const RENORM_SHIFTS: [u8; 256] = {
    let mut shifts = [8; 256];
    let mut index = 1u32;
    while index < 256 {
        shifts[index as usize] = (index.leading_zeros() - 24) as u8;
        index += 1;
    }
    shifts
};

// Keep the two decision lookups in one power-of-two row. The range is
// normalized to 256..=511, so bits 6 and 7 select the LPS column.
#[derive(Clone, Copy)]
#[repr(align(8))]
struct Decision {
    lps: [u8; 4],
    next: [u8; 2],
}

// Cover the full u8 index without masking the context state on the
// critical path. Only the first 128 states are reachable.
const DECISIONS: [Decision; 256] = {
    let mut table = [Decision { lps: [0; 4], next: [0; 2] }; 256];
    let mut row = 0;
    while row < table.len() {
        let state = row & 127;
        table[row] = Decision {
            lps: RANGE_LPS[state >> 1],
            next: TRANSITION[state],
        };
        row += 1;
    }
    table
};

pub(super) struct EncodedSlice {
    pub rbsp: Vec<u8>,
    pub bins: usize,
}

pub(super) struct Cabac {
    bins: usize,
    header_len: usize,
    low: u32,
    range: u32,
    queue: i32,
    states: [u8; I_CONTEXT_INIT.len()],
    bytes: Vec<u8>,
}

impl Cabac {
    pub(super) fn new(qp: u8, header: Vec<u8>) -> Self {
        debug_assert!(!header.is_empty());
        let states = I_CONTEXT_INIT.map(|[m, n]| {
            let state = (((m as i32 * qp as i32) >> 4) + n as i32).clamp(1, 126);
            ((state.min(127 - state) << 1) | (state >> 6)) as u8
        });
        Self {
            bins: 0,
            header_len: header.len(),
            low: 0,
            range: 510,
            queue: -9,
            states,
            bytes: header,
        }
    }

    #[inline]
    fn put_word(&mut self) {
        // The first byte is ready at queue == 0. Defer it until the second
        // byte is ready, halving calls across the hot decision loop.
        if self.queue >= 8 {
            self.emit::<2>();
        }
    }

    fn emit<const BYTES: usize>(&mut self) {
        let bits = BYTES as i32 * 8;
        self.queue -= bits;
        let shift = self.queue + 18;
        let out = self.low >> shift;
        self.low &= (1 << shift) - 1;
        if out >> bits != 0 {
            self.carry();
        }
        self.bytes
            .extend_from_slice(&out.to_be_bytes()[4 - BYTES..]);
    }

    #[cold]
    fn carry(&mut self) {
        // The initial range of 510 keeps the first byte below 0xff.
        // Increment the preceding byte, rolling over any trailing 0xff.
        for byte in self.bytes[self.header_len..].iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                return;
            }
        }
        unreachable!("CABAC carry into slice header");
    }

    #[inline]
    fn renormalize(&mut self) {
        debug_assert!((2..512).contains(&self.range));
        #[cfg(all(target_arch = "riscv32", not(target_feature = "zbb")))]
        let shift = u32::from(RENORM_SHIFTS[(self.range >> 1) as u8 as usize]);
        #[cfg(not(all(target_arch = "riscv32", not(target_feature = "zbb"))))]
        let shift = self.range.leading_zeros() - 23;
        self.range <<= shift;
        // After emission queue >= -8 and low + range < 1.5 * 2^(queue + 18).
        // Decisions only narrow that interval before shifting. LPS >= 6, so
        // queue grows from at most 7 to at most 13, keeping the sum below 3 * 2^30.
        debug_assert!(shift <= 6);
        debug_assert!(self.low <= u32::MAX >> shift);
        self.low <<= shift;
        self.queue += shift as i32;
        self.put_word();
    }

    #[inline(always)]
    pub(super) fn decision(&mut self, context: usize, bit: bool) {
        self.bins += 1;
        let state = self.states[context] as usize;
        debug_assert!(state < 128 && (256..512).contains(&self.range));
        let decision = &DECISIONS[state];
        let lps = decision.lps[(self.range as usize >> 6) & 3] as u32;
        self.range -= lps;
        if bit as usize != state & 1 {
            self.low += self.range;
            self.range = lps;
        }
        self.states[context] = decision.next[bit as usize];
        self.renormalize();
    }

    #[inline]
    pub(super) fn bypass(&mut self, bit: bool) {
        self.bins += 1;
        self.low = (self.low << 1) + u32::from(bit) * self.range;
        self.queue += 1;
        self.put_word();
    }

    // Bypass-coded order-zero Exp-Golomb with a prefix of one bits (9.3.2.3).
    pub(super) fn exp_golomb_bypass(&mut self, value: u16) {
        let code = u32::from(value) + 1;
        let bits = code.ilog2();
        for _ in 0..bits {
            self.bypass(true);
        }
        self.bypass(false);
        for shift in (0..bits).rev() {
            self.bypass(code & (1 << shift) != 0);
        }
    }

    pub(super) fn terminate_zero(&mut self) {
        self.bins += 1;
        self.range -= 2;
        self.renormalize();
    }

    pub(super) fn decoder_reads(&self) -> usize {
        // Each renormalization shift or bypass bit advances the queue by one.
        // Each emitted word subtracts sixteen.
        // The queue starts at -9 after CABAC initialization.
        let emitted = self.bytes.len() - self.header_len;
        emitted * 8 + (self.queue + 9) as usize
    }

    // The final termination bin (one) selects the upper subinterval; flush its
    // bits, including the stop bit, using x264's frame-zero padding choice.
    pub(super) fn finish(mut self) -> EncodedSlice {
        // Drain the single pending byte before the nine-bit final shift.
        if self.queue >= 0 {
            self.emit::<1>();
        }
        self.low += self.range - 2;
        self.low = (self.low | 1) << 9;
        self.queue += 9;
        while self.queue >= 0 {
            self.emit::<1>();
        }
        self.low = (self.low << -self.queue) | (1 << 10);
        self.queue = 0;
        self.emit::<1>();
        EncodedSlice {
            rbsp: self.bytes,
            bins: self.bins + 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renormalization_table_matches_all_cabac_subranges() {
        for range in 2u32..512 {
            assert_eq!(u32::from(RENORM_SHIFTS[(range >> 1) as u8 as usize]), range.leading_zeros() - 23);
        }
    }

    #[test]
    fn word_emission_preserves_carries_and_headroom() {
        for qp in 0..=51 {
            assert!(
                Cabac::new(qp, vec![0xff])
                    .states
                    .iter()
                    .all(|&s| (2..128).contains(&s))
            );
        }
        for state in 2..128 {
            assert!(TRANSITION[state].iter().all(|&s| (2..128).contains(&s)));
            assert!(RANGE_LPS[state >> 1].iter().all(|&lps| lps >= 6));
        }
        let mut cabac = Cabac::new(23, vec![0xff]);
        cabac.bytes.extend_from_slice(&[0xfe, 0xff, 0xff, 0xff]);
        cabac.queue = 8;
        cabac.low = (0x1_9876 << 10) | 0x321;
        cabac.emit::<2>();
        assert_eq!(cabac.bytes, [0xff, 0xff, 0, 0, 0, 0x98, 0x76]);
        assert_eq!(cabac.queue, -8);
        assert_eq!(cabac.low, 0x321);
    }

    #[test]
    fn decoder_reads_match_bin_shifts_through_byte_carries() {
        for qp in [0, 23, 51] {
            let mut cabac = Cabac::new(qp, vec![0x88, 0x84, 0xff]);
            let mut random = 0xa2f9e3b1u32;
            let mut reads = 0;
            let mut bins = 0;
            let mut observed_pending = false;
            let mut observed_carry = false;
            let mut observed_zero_shift = false;
            for step in 0..8192 {
                random = random.wrapping_mul(1664525).wrapping_add(1013904223);
                let len = cabac.bytes.len();
                let last = cabac.bytes[len - 1];
                let bit = random & (1 << 31) != 0;
                match step % 17 {
                    0 => {
                        reads += (cabac.range - 2).leading_zeros() as usize - 23;
                        cabac.terminate_zero();
                        bins += 1;
                    }
                    1..=4 => {
                        cabac.bypass(bit);
                        reads += 1;
                        bins += 1;
                    }
                    5 => {
                        let value = (random >> 16) as u16;
                        let count = 2 * (u32::from(value) + 1).ilog2() as usize + 1;
                        cabac.exp_golomb_bypass(value);
                        reads += count;
                        bins += count;
                    }
                    _ => {
                        let context = random as usize % I_CONTEXT_INIT.len();
                        let state = cabac.states[context] as usize;
                        let lps = RANGE_LPS[state >> 1][(cabac.range as usize >> 6) - 4] as u32;
                        let range = if bit as usize == state & 1 { cabac.range - lps } else { lps };
                        let shift = range.leading_zeros() as usize - 23;
                        observed_zero_shift |= shift == 0;
                        reads += shift;
                        cabac.decision(context, bit);
                        bins += 1;
                    }
                }
                assert_eq!(cabac.decoder_reads(), reads, "QP {qp}, step {step}");
                assert_eq!(cabac.bins, bins);
                observed_pending |= cabac.queue >= 0;
                observed_carry |= cabac.bytes[len - 1] != last;
            }
            assert!(observed_pending && observed_carry && observed_zero_shift);
        }
    }
}
