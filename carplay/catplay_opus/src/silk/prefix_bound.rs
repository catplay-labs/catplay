//! Conservative Q8 lower bound for disposable, private WB320 gain trials.
//! Tables and rounding proof are documented in the parent workflow artifacts.
mod data {
    pub(super) use super::super::tables::*;
    include!("prefix_luts.rs");
}
use super::nsq::Observer;
const fn symbol(values: &[u8], start: usize, index: usize) -> u16 {
    let previous = if index == 0 { 256 } else { values[start + index - 1] as usize };
    let frequency = previous - values[start + index] as usize;
    assert!(frequency > 0 && frequency <= 256);
    if index == 0 {
        data::FIRST[frequency]
    } else {
        data::IDEAL[frequency]
    }
}
const fn pulse_costs() -> [[u16; 18]; 10] {
    let mut out = [[0; 18]; 10];
    let mut row = 0;
    while row < 10 {
        let mut i = 0;
        while i < 18 {
            out[row][i] = symbol(&data::PULSES_PER_BLOCK_ICDF, row * 18, i);
            i += 1;
        }
        row += 1;
    }
    out
}
const PULSE: [[u16; 18]; 10] = pulse_costs();
const fn shell_costs() -> [[u16; 152]; 4] {
    let raw = [
        &data::SHELL_CODE_TABLE0,
        &data::SHELL_CODE_TABLE1,
        &data::SHELL_CODE_TABLE2,
        &data::SHELL_CODE_TABLE3,
    ];
    let mut out = [[0; 152]; 4];
    let mut depth = 0;
    while depth < 4 {
        let mut sum = 1;
        while sum <= 16 {
            let start = data::SHELL_CODE_TABLE_OFFSETS[sum] as usize;
            let mut left = 0;
            while left <= sum {
                out[depth][start + left] = symbol(raw[depth], start, left);
                left += 1;
            }
            sum += 1;
        }
        depth += 1;
    }
    out
}
const SHELL: [[u16; 152]; 4] = shell_costs();
const fn rate_costs() -> [[u16; 9]; 2] {
    let mut out = [[0; 9]; 2];
    let mut kind = 0;
    while kind < 2 {
        let mut r = 0;
        while r < 9 {
            out[kind][r] = symbol(&data::RATE_LEVELS_ICDF, kind * 9, r);
            r += 1;
        }
        kind += 1;
    }
    out
}
const RATE: [[u16; 9]; 2] = rate_costs();
const fn unknown_costs() -> [u16; 9] {
    let mut tail = u16::MAX;
    let mut s = 0;
    while s < 17 {
        if PULSE[9][s] < tail {
            tail = PULSE[9][s];
        }
        s += 1;
    }
    let mut out = [0; 9];
    let mut r = 0;
    while r < 9 {
        let mut best = PULSE[r][17] + tail;
        s = 0;
        while s < 17 {
            if PULSE[r][s] < best {
                best = PULSE[r][s];
            }
            s += 1;
        }
        out[r] = best;
        r += 1;
    }
    out
}
const UNKNOWN: [u16; 9] = unknown_costs();
const fn sign_costs() -> [[u16; 2]; 42] {
    let mut out = [[0; 2]; 42];
    let mut i = 0;
    while i < 42 {
        let p = data::SIGN_ICDF[i] as usize;
        assert!(p > 0 && p < 256);
        out[i] = [data::FIRST[256 - p], data::IDEAL[p]];
        i += 1;
    }
    out
}
const SIGNS: [[u16; 2]; 42] = sign_costs();
const fn popcounts() -> [u8; 256] {
    let mut out = [0; 256];
    let mut i = 0;
    while i < 256 {
        out[i] = (i as u8).count_ones() as u8;
        i += 1;
    }
    out
}
const POP: [u8; 256] = popcounts();
const LSB_ZERO: u32 = data::FIRST[136] as u32;
const LSB_ONE: u32 = data::IDEAL[120] as u32;

#[derive(Clone, Copy)]
pub(super) struct PreparedBlock {
    pub(super) scaled: [u8; 16],
    pub(super) sum: u8,
    pub(super) shifts: u8,
}
#[derive(Clone, Copy)]
pub(super) struct BlockResult {
    pub(super) prepared: PreparedBlock,
    pub(super) exceeded: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Error {
    InvalidContext,
    TooManyBlocks,
}

pub(super) struct Bounder {
    running: [u32; 9],
    common: u32,
    header: u32,
    budget: u32,
    sign_base: usize,
    known: u8,
}
impl Bounder {
    pub(super) fn new(signal: usize, offset: usize, header_tell: u32, budget_bits: u32) -> Result<Self, Error> {
        if signal > 2 || offset > 1 || header_tell > 4096 || budget_bits > 16384 {
            return Err(Error::InvalidContext);
        }
        let mut running = [0; 9];
        for r in 0..9 {
            running[r] = u32::from(RATE[signal >> 1][r]) + 20 * u32::from(UNKNOWN[r]);
        }
        Ok(Self {
            running,
            common: 0,
            header: header_tell.saturating_sub(2) * 256,
            budget: budget_bits * 256,
            sign_base: 7 * (offset + 2 * signal),
            known: 0,
        })
    }
    pub(super) fn lower_q8(&self) -> u32 {
        let mut minimum = self.running[0];
        for &value in &self.running[1..] {
            minimum = minimum.min(value);
        }
        self.header + self.common + minimum
    }
    pub(super) fn exceeded(&self) -> bool {
        self.lower_q8() > self.budget
    }

    pub(super) fn push(&mut self, pulses: &[i8; 16]) -> Result<BlockResult, Error> {
        if self.known >= 20 {
            return Err(Error::TooManyBlocks);
        }
        let mut absolute = [0_u8; 16];
        let mut positive = 0_u32;
        let mut negative = 0_u32;
        for i in 0..16 {
            absolute[i] = pulses[i].unsigned_abs();
            positive += u32::from(pulses[i] > 0);
            negative += u32::from(pulses[i] < 0);
        }
        let mut scaled = absolute;
        let mut shifts = 0_u8;
        let mut pair = [0_u16; 8];
        let mut quarter = [0_u16; 4];
        let mut half = [0_u16; 2];
        let sum;
        loop {
            let mut retry = false;
            for i in 0..8 {
                pair[i] = u16::from(scaled[2 * i]) + u16::from(scaled[2 * i + 1]);
                retry |= pair[i] > u16::from(data::MAX_PULSES_TABLE[0]);
            }
            for i in 0..4 {
                quarter[i] = pair[2 * i] + pair[2 * i + 1];
                retry |= quarter[i] > u16::from(data::MAX_PULSES_TABLE[1]);
            }
            for i in 0..2 {
                half[i] = quarter[2 * i] + quarter[2 * i + 1];
                retry |= half[i] > u16::from(data::MAX_PULSES_TABLE[2]);
            }
            let total = half[0] + half[1];
            retry |= total > u16::from(data::MAX_PULSES_TABLE[3]);
            if !retry {
                sum = total as u8;
                break;
            }
            shifts += 1;
            for v in &mut scaled {
                *v >>= 1;
            }
        }
        let mut common = node(3, u16::from(sum), half[0]);
        for i in 0..2 {
            common += node(2, half[i], quarter[2 * i]);
        }
        for i in 0..4 {
            common += node(1, quarter[i], pair[2 * i]);
        }
        for i in 0..8 {
            common += node(0, pair[i], u16::from(scaled[2 * i]));
        }
        if shifts > 0 {
            let mask = (1_u8 << shifts) - 1;
            let mut ones = 0_u32;
            for &value in &absolute {
                ones += u32::from(POP[usize::from(value & mask)]);
            }
            let bits = 16 * u32::from(shifts);
            common += (bits - ones) * LSB_ZERO + ones * LSB_ONE;
        }
        if sum > 0 {
            let costs = SIGNS[self.sign_base + usize::from(sum.min(6))];
            common += negative * u32::from(costs[0]) + positive * u32::from(costs[1]);
        }
        self.common += common;
        let extra = if shifts > 0 {
            u32::from(shifts - 1) * u32::from(PULSE[9][17]) + u32::from(PULSE[9][usize::from(sum)])
        } else {
            0
        };
        for r in 0..9 {
            let value = if shifts == 0 {
                u32::from(PULSE[r][usize::from(sum)])
            } else {
                u32::from(PULSE[r][17]) + extra
            };
            self.running[r] += value - u32::from(UNKNOWN[r]);
        }
        self.known += 1;
        let bound_q8 = self.lower_q8();
        Ok(BlockResult {
            prepared: PreparedBlock { scaled, sum, shifts },
            exceeded: bound_q8 > self.budget,
        })
    }
}
#[inline]
fn node(depth: usize, sum: u16, left: u16) -> u32 {
    if sum == 0 {
        0
    } else {
        u32::from(SHELL[depth][usize::from(data::SHELL_CODE_TABLE_OFFSETS[usize::from(sum)]) + usize::from(left)])
    }
}

/// Metadata is private and is produced only by complete observed 320-sample runs.
pub(super) struct PrefixPlan {
    bound: Bounder,
    pub(super) absolute: [u8; 320],
    pub(super) sums: [usize; 20],
    pub(super) shifts: [u32; 20],
    count: usize,
}
impl PrefixPlan {
    pub(super) fn new(signal: usize, offset: usize, tell: u32, budget: u32) -> Option<Self> {
        Some(Self {
            bound: Bounder::new(signal, offset, tell, budget).ok()?,
            absolute: [0; 320],
            sums: [0; 20],
            shifts: [0; 20],
            count: 0,
        })
    }
    pub(super) fn complete(&self) -> bool {
        self.count == 20
    }
}
impl Observer for PrefixPlan {
    const ACTIVE: bool = true;
    fn start(&mut self) -> bool {
        !self.bound.exceeded()
    }
    fn block(&mut self, pulses: &[i8; 16]) -> bool {
        let result = self
            .bound
            .push(pulses)
            .expect("WB320 has exactly twenty blocks");
        let i = self.count;
        self.absolute[i * 16..i * 16 + 16].copy_from_slice(&result.prepared.scaled);
        self.sums[i] = usize::from(result.prepared.sum);
        self.shifts[i] = u32::from(result.prepared.shifts);
        self.count += 1;
        !result.exceeded
    }
}

#[cfg(test)]
mod regression {
    use super::*;
    use crate::{range_encoder::RangeEncoder, silk::encode_entropy};

    #[test]
    fn prefix_bound_and_prepared_data_match_actual_entropy() {
        let mut seed = 42_u32;
        for case in 0..64 {
            let pulses: [i8; 320] = core::array::from_fn(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                match case % 8 {
                    0 => 0,
                    1 => i8::MIN,
                    2 => i8::MAX,
                    3 => {
                        if i % 2 == 0 {
                            i8::MIN
                        } else {
                            i8::MAX
                        }
                    }
                    4 => {
                        if i % 16 == 0 {
                            i8::MAX
                        } else {
                            0
                        }
                    }
                    _ => (seed >> 24) as i8,
                }
            });
            for signal in 0..=2 {
                for offset in 0..=1 {
                    let mut a = [0_u8; 1274];
                    let mut b = a;
                    let mut ordinary = RangeEncoder::new(&mut a).unwrap();
                    let mut prepared = RangeEncoder::new(&mut b).unwrap();
                    for range in [&mut ordinary, &mut prepared] {
                        range.bit_logp(signal != 0, 1).unwrap();
                        range.bit_logp(false, 1).unwrap();
                    }
                    let header = ordinary.tell();
                    encode_entropy::encode_pulses(&mut ordinary, &pulses, signal, offset, 320).unwrap();
                    let tell = ordinary.tell();
                    let mut plan = PrefixPlan::new(signal, offset, header, 16384).unwrap();
                    assert!(plan.start());
                    for block in pulses.as_chunks::<16>().0 {
                        assert!(plan.block(block));
                    }
                    assert!(plan.complete());
                    assert!(
                        encode_entropy::encode_pulses_prepared_budgeted(&mut prepared, &pulses, signal, offset, 16384, &plan,).unwrap()
                    );
                    assert_eq!(ordinary.tell(), prepared.tell());
                    ordinary.done().unwrap();
                    prepared.done().unwrap();
                    assert_eq!(ordinary.buffer(), prepared.buffer());
                    for budget in [0, tell.saturating_sub(1), tell, tell + 1] {
                        let mut bound = Bounder::new(signal, offset, header, budget).unwrap();
                        assert!(bound.lower_q8() <= tell * 256);
                        if bound.exceeded() {
                            assert!(tell > budget);
                        }
                        for block in pulses.as_chunks::<16>().0 {
                            let result = bound.push(block).unwrap();
                            assert!(bound.lower_q8() <= tell * 256);
                            if result.exceeded {
                                assert!(tell > budget);
                            }
                        }
                    }
                }
            }
        }
    }
}
