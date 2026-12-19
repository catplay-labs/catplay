//! Entropy coding of SILK indices, pulse counts and signs.

use super::{
    decoder::Indices,
    models,
    nlsf::{self, Codebook},
    tables::*,
};
use crate::{
    range::StaticIcdf8,
    range_encoder::{EncodeError, Q8Interval, RangeEncoder},
};

fn symbol(range: &mut RangeEncoder<'_>, value: usize, table: &StaticIcdf8) -> Result<(), EncodeError> {
    range.icdf(value, &table.model(0))
}

fn symbol_at(range: &mut RangeEncoder<'_>, value: usize, table: &StaticIcdf8, offset: usize) -> Result<(), EncodeError> {
    range.icdf(value, &table.model(offset))
}

/// Encode SILK side information, updating the entropy predictor state.
/// All index bounds are checked before the first output mutation.
#[expect(
    clippy::too_many_arguments,
    reason = "SILK side information has two independent in-place entropy predictors"
)]
pub(crate) fn encode_indices(
    range: &mut RangeEncoder<'_>,
    x: &Indices,
    cb: Codebook,
    fs_khz: usize,
    subframes: usize,
    conditional: bool,
    prev_signal: &mut usize,
    prev_lag: &mut i16,
) -> Result<(), EncodeError> {
    encode_indices_mode(
        range,
        x,
        cb,
        fs_khz,
        subframes,
        if conditional { 2 } else { 0 },
        prev_signal,
        prev_lag,
    )
}

/// The three reference coding modes distinguish independent gains from LTP scaling.
#[expect(
    clippy::too_many_arguments,
    reason = "The coding mode and both predictors must match the independent SILK indices API"
)]
pub(crate) fn encode_indices_mode(
    range: &mut RangeEncoder<'_>,
    x: &Indices,
    cb: Codebook,
    fs_khz: usize,
    subframes: usize,
    coding_mode: u8,
    prev_signal: &mut usize,
    prev_lag: &mut i16,
) -> Result<(), EncodeError> {
    if coding_mode > 2 {
        return Err(EncodeError::InvalidSymbol);
    }
    let conditional = coding_mode == 2;
    if !matches!(fs_khz, 8 | 12 | 16) || !matches!(subframes, 2 | 4) || cb.order != if fs_khz == 16 { 16 } else { 10 } {
        return Err(EncodeError::InvalidSize);
    }
    let contour: &StaticIcdf8 = match (fs_khz, subframes) {
        (8, 4) => &models::PITCH_CONTOUR_NB_ICDF,
        (8, 2) => &models::PITCH_CONTOUR_10_MS_NB_ICDF,
        (_, 4) => &models::PITCH_CONTOUR_ICDF,
        _ => &models::PITCH_CONTOUR_10_MS_ICDF,
    };
    if x.signal > 2
        || x.quant_offset > 1
        || *prev_signal > 2
        || !(0..4).contains(&x.seed)
        || !(0..32).contains(&x.nlsf[0])
        || x.nlsf[1..=cb.order]
            .iter()
            .any(|&v| !(-10..=10).contains(&v))
        || x.gains[0] < 0
        || x.gains[0] > if conditional { 40 } else { 63 }
        || x.gains[1..subframes]
            .iter()
            .any(|&v| !(0..=40).contains(&v))
        || (subframes == 4 && !(0..5).contains(&x.interpolation))
        || (x.signal == 2
            && (x.lag < 0
                || x.lag as usize >= 16 * fs_khz
                || x.contour >= contour.len()
                || x.per > 2
                || x.ltp_scale > 2
                || (conditional && x.ltp_scale != 0)
                || x.ltp[..subframes]
                    .iter()
                    .any(|&v| v < 0 || v as usize >= 8 << x.per)))
    {
        return Err(EncodeError::InvalidSymbol);
    }

    let kind = 2 * x.signal + x.quant_offset;
    if kind >= 2 {
        symbol(range, kind - 2, &models::TYPE_OFFSET_VAD_ICDF)?;
    } else {
        symbol(range, kind, &models::TYPE_OFFSET_NO_VAD_ICDF)?;
    }
    if conditional {
        symbol(range, x.gains[0] as usize, &models::DELTA_GAIN_ICDF)?;
    } else {
        symbol_at(range, x.gains[0] as usize >> 3, &models::GAIN_ICDF, x.signal * 8)?;
        symbol(range, x.gains[0] as usize & 7, &models::UNIFORM8_ICDF)?;
    }
    for &gain in &x.gains[1..subframes] {
        symbol(range, gain as usize, &models::DELTA_GAIN_ICDF)?;
    }

    symbol_at(range, x.nlsf[0] as usize, cb.cb1_icdf, (x.signal >> 1) * 32)?;
    let mut entropy = [0; 16];
    let mut pred = [0; 16];
    nlsf::unpack(cb, x.nlsf[0] as usize, &mut entropy, &mut pred);
    for (i, &offset) in entropy[..cb.order].iter().enumerate() {
        let value = i32::from(x.nlsf[i + 1]);
        let table = cb.residual_icdf;
        if value >= 4 {
            symbol_at(range, 8, table, offset)?;
            symbol(range, (value - 4) as usize, &models::NLSF_EXT_ICDF)?;
        } else if value <= -4 {
            symbol_at(range, 0, table, offset)?;
            symbol(range, (-value - 4) as usize, &models::NLSF_EXT_ICDF)?;
        } else {
            symbol_at(range, (value + 4) as usize, table, offset)?;
        }
    }
    if subframes == 4 {
        symbol(range, x.interpolation as usize, &models::NLSF_INTERPOLATION_FACTOR_ICDF)?;
    }
    if x.signal == 2 {
        let mut absolute = true;
        if conditional && *prev_signal == 2 {
            let delta = i32::from(x.lag) - i32::from(*prev_lag);
            let index = if (-8..=11).contains(&delta) {
                absolute = false;
                (delta + 9) as usize
            } else {
                0
            };
            symbol(range, index, &models::PITCH_DELTA_ICDF)?;
        }
        if absolute {
            let low: &StaticIcdf8 = match fs_khz {
                8 => &models::UNIFORM4_ICDF,
                12 => &models::UNIFORM6_ICDF,
                _ => &models::UNIFORM8_ICDF,
            };
            let high = x.lag as usize / (fs_khz / 2);
            symbol(range, high, &models::PITCH_LAG_ICDF)?;
            symbol(range, x.lag as usize % (fs_khz / 2), low)?;
        }
        *prev_lag = x.lag;
        symbol(range, x.contour, contour)?;
        symbol(range, x.per, &models::LTP_PER_INDEX_ICDF)?;
        let ltp: &StaticIcdf8 = match x.per {
            0 => &models::LTP_GAIN_ICDF_0,
            1 => &models::LTP_GAIN_ICDF_1,
            _ => &models::LTP_GAIN_ICDF_2,
        };
        for &index in &x.ltp[..subframes] {
            symbol(range, index as usize, ltp)?;
        }
        if coding_mode == 0 {
            symbol(range, x.ltp_scale, &models::LTPSCALE_ICDF)?;
        }
    }
    *prev_signal = x.signal;
    symbol(range, x.seed as usize, &models::UNIFORM4_ICDF)
}

// The split tables contain one strictly decreasing row per nonzero
// parent mass. Precompute the two endpoints instead of slicing the
// dynamic model and fetching its length at each node.
static SPLITS: [[Q8Interval; 152]; 4] = [
    Q8Interval::table(&SHELL_CODE_TABLE0),
    Q8Interval::table(&SHELL_CODE_TABLE1),
    Q8Interval::table(&SHELL_CODE_TABLE2),
    Q8Interval::table(&SHELL_CODE_TABLE3),
];
static SIGNS: [[Q8Interval; 2]; 42] = {
    let mut signs = [Q8Interval::table(&[1, 0]); 42];
    let mut i = 0;
    while i < signs.len() {
        signs[i] = Q8Interval::table(&[SIGN_ICDF[i], 0]);
        i += 1;
    }
    signs
};
static LSB: [Q8Interval; 2] = Q8Interval::table(&LSB_ICDF);

#[inline]
fn encode_split(range: &mut RangeEncoder<'_>, left: usize, sum: usize, table: &[Q8Interval; 152]) -> Result<(), EncodeError> {
    if sum == 0 {
        return Ok(());
    }
    debug_assert!(left <= sum);
    range.interval_q8(table[SHELL_CODE_TABLE_OFFSETS[sum] as usize + left])
}

// The fixed sixteen-leaf tree and split order are silk_shell_encoder's.
// Each pair is added once; zero-mass parents emit no symbol.
fn shell(range: &mut RangeEncoder<'_>, pulses: &[u8; 16]) -> Result<(), EncodeError> {
    let mut p1 = [0_usize; 8];
    let mut p2 = [0_usize; 4];
    let mut p3 = [0_usize; 2];
    for i in 0..8 {
        p1[i] = usize::from(pulses[2 * i]) + usize::from(pulses[2 * i + 1]);
    }
    for i in 0..4 {
        p2[i] = p1[2 * i] + p1[2 * i + 1];
    }
    for i in 0..2 {
        p3[i] = p2[2 * i] + p2[2 * i + 1];
    }
    let total = p3[0] + p3[1];
    encode_split(range, p3[0], total, &SPLITS[3])?;
    encode_split(range, p2[0], p3[0], &SPLITS[2])?;
    encode_split(range, p1[0], p2[0], &SPLITS[1])?;
    encode_split(range, usize::from(pulses[0]), p1[0], &SPLITS[0])?;
    encode_split(range, usize::from(pulses[2]), p1[1], &SPLITS[0])?;
    encode_split(range, p1[2], p2[1], &SPLITS[1])?;
    encode_split(range, usize::from(pulses[4]), p1[2], &SPLITS[0])?;
    encode_split(range, usize::from(pulses[6]), p1[3], &SPLITS[0])?;
    encode_split(range, p2[2], p3[1], &SPLITS[2])?;
    encode_split(range, p1[4], p2[2], &SPLITS[1])?;
    encode_split(range, usize::from(pulses[8]), p1[4], &SPLITS[0])?;
    encode_split(range, usize::from(pulses[10]), p1[5], &SPLITS[0])?;
    encode_split(range, p1[6], p2[3], &SPLITS[1])?;
    encode_split(range, usize::from(pulses[12]), p1[6], &SPLITS[0])?;
    encode_split(range, usize::from(pulses[14]), p1[7], &SPLITS[0])
}

#[inline]
fn combine_and_check(pulses: &mut [usize; 8], pairs: usize, limit: usize) -> bool {
    for i in 0..pairs {
        let sum = pulses[2 * i] + pulses[2 * i + 1];
        if sum > limit {
            return true;
        }
        pulses[i] = sum;
    }
    false
}

/// Encode excitation with SILK's rate selection, shell tree, LSBs and signs.
/// The 120-sample medium-band frame is zero-padded locally, without modifying
/// input. The maximum temporary absolute-pulse array is 320 bytes.
pub(crate) fn encode_pulses(
    range: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal: usize,
    offset: usize,
    len: usize,
) -> Result<(), EncodeError> {
    encode_pulses_inner::<false>(range, pulses, signal, offset, len, 0).map(|_| ())
}

/// Encode until the monotonic bit count exceeds a disposable trial's budget.
/// False leaves a partial stream that must be discarded. The ordinary encoder
/// above retains its unlimited behavior and errors.
pub(crate) fn encode_pulses_budgeted(
    range: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal: usize,
    offset: usize,
    len: usize,
    max_bits: u32,
) -> Result<bool, EncodeError> {
    encode_pulses_inner::<true>(range, pulses, signal, offset, len, max_bits)
}

fn encode_pulses_inner<const BUDGETED: bool>(
    range: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal: usize,
    offset: usize,
    len: usize,
    max_bits: u32,
) -> Result<bool, EncodeError> {
    if len == 0 || len > 320 || pulses.len() < len || (!len.is_multiple_of(16) && len != 120) {
        return Err(EncodeError::InvalidSize);
    }
    if signal > 2 || offset > 1 {
        return Err(EncodeError::InvalidSymbol);
    }
    if BUDGETED && range.tell() > max_bits {
        return Ok(false);
    }
    let blocks = len.div_ceil(16);
    let mut absolute = [0_u8; 320];
    for (out, &pulse) in absolute.iter_mut().zip(&pulses[..len]) {
        *out = pulse.unsigned_abs();
    }
    let mut sums = [0_usize; 20];
    let mut shifts = [0_u32; 20];
    let mut combined = [0_usize; 8];
    for block in 0..blocks {
        let values = &mut absolute[block * 16..block * 16 + 16];
        loop {
            let mut scale = false;
            for i in 0..8 {
                let sum = usize::from(values[2 * i]) + usize::from(values[2 * i + 1]);
                if sum > usize::from(MAX_PULSES_TABLE[0]) {
                    scale = true;
                    break;
                }
                combined[i] = sum;
            }
            // On failure the entire block is shifted and recomputed.
            // No partial sums from the rejected scale are used.
            if !scale
                && !combine_and_check(&mut combined, 4, usize::from(MAX_PULSES_TABLE[1]))
                && !combine_and_check(&mut combined, 2, usize::from(MAX_PULSES_TABLE[2]))
            {
                let sum = combined[0] + combined[1];
                if sum <= usize::from(MAX_PULSES_TABLE[3]) {
                    sums[block] = sum;
                    break;
                }
            }
            shifts[block] += 1;
            for value in values.iter_mut() {
                *value >>= 1;
            }
        }
    }
    encode_pulses_prepared_inner::<BUDGETED>(range, &pulses[..len], signal, offset, max_bits, &absolute, &sums, &shifts)
}

pub(super) fn encode_pulses_prepared_budgeted(
    range: &mut RangeEncoder<'_>,
    pulses: &[i8; 320],
    signal: usize,
    offset: usize,
    max_bits: u32,
    plan: &super::prefix_bound::PrefixPlan,
) -> Result<bool, EncodeError> {
    if !plan.complete() {
        return encode_pulses_budgeted(range, pulses, signal, offset, 320, max_bits);
    }
    encode_pulses_prepared_inner::<true>(range, pulses, signal, offset, max_bits, &plan.absolute, &plan.sums, &plan.shifts)
}

// Accumulate two candidate rates per word. Each lane contains at
// most 20 costs of 255, so there is no carry into the adjacent lane.
const RATE_PAIRS: [[u32; 5]; 18] = {
    let mut rows = [[0; 5]; 18];
    let mut i = 0;
    while i < PULSES_PER_BLOCK_BITS_Q5.len() {
        let rate = i / 18;
        rows[i % 18][rate / 2] |= (PULSES_PER_BLOCK_BITS_Q5[i] as u32) << (16 * (rate & 1));
        i += 1;
    }
    rows
};

fn pulse_rate(signal: usize, sums: &[usize], shifts: &[u32]) -> usize {
    let mut totals = [0u32; 5];
    for (&sum, &shift) in sums.iter().zip(shifts) {
        let row = &RATE_PAIRS[if shift > 0 { 17 } else { sum }];
        for i in 0..5 {
            totals[i] = totals[i].wrapping_add(row[i]);
        }
    }
    let mut rate = 0;
    let mut best = u32::MAX;
    let start = (signal >> 1) * 9;
    for (k, &base) in RATE_LEVELS_BITS_Q5[start..start + 9].iter().enumerate() {
        let cost = u32::from(base) + ((totals[k / 2] >> (16 * (k & 1))) & 65535);
        if cost < best {
            best = cost;
            rate = k;
        }
    }
    rate
}

#[expect(
    clippy::too_many_arguments,
    reason = "Borrow the three prepared pulse tables from either scratch or a cached trial"
)]
fn encode_pulses_prepared_inner<const BUDGETED: bool>(
    range: &mut RangeEncoder<'_>,
    pulses: &[i8],
    signal: usize,
    offset: usize,
    max_bits: u32,
    absolute: &[u8; 320],
    sums: &[usize; 20],
    shifts: &[u32; 20],
) -> Result<bool, EncodeError> {
    let len = pulses.len();
    let blocks = len.div_ceil(16);
    if BUDGETED && range.tell() > max_bits {
        return Ok(false);
    }
    let rate = pulse_rate(signal, &sums[..blocks], &shifts[..blocks]);
    symbol_at(range, rate, &models::RATE_LEVELS_ICDF, (signal >> 1) * 9)?;
    if BUDGETED && range.tell() > max_bits {
        return Ok(false);
    }
    for i in 0..blocks {
        if shifts[i] == 0 {
            symbol_at(range, sums[i], &models::PULSES_PER_BLOCK_ICDF, rate * 18)?;
        } else {
            symbol_at(range, 17, &models::PULSES_PER_BLOCK_ICDF, rate * 18)?;
            for _ in 1..shifts[i] {
                symbol_at(range, 17, &models::PULSES_PER_BLOCK_ICDF, 9 * 18)?;
            }
            symbol_at(range, sums[i], &models::PULSES_PER_BLOCK_ICDF, 9 * 18)?;
        }
    }
    if BUDGETED && range.tell() > max_bits {
        return Ok(false);
    }
    for i in 0..blocks {
        if sums[i] > 0 {
            shell(range, absolute[i * 16..i * 16 + 16].try_into().unwrap())?;
        }
        if BUDGETED && range.tell() > max_bits {
            return Ok(false);
        }
    }
    for (i, &shift_count) in shifts[..blocks].iter().enumerate() {
        if shift_count == 0 {
            continue;
        }
        for k in 0..16 {
            let value = pulses.get(i * 16 + k).copied().unwrap_or(0).unsigned_abs();
            for shift in (0..shift_count).rev() {
                range.interval_q8(LSB[usize::from((value >> shift) & 1)])?;
            }
        }
        if BUDGETED && range.tell() > max_bits {
            return Ok(false);
        }
    }
    for i in 0..blocks {
        if sums[i] == 0 {
            continue;
        }
        let signs = &SIGNS[7 * (offset + 2 * signal) + sums[i].min(6)];
        for &value in &pulses[i * 16..(i * 16 + 16).min(len)] {
            if value != 0 {
                range.interval_q8(signs[usize::from(value > 0)])?;
            }
        }
        if BUDGETED && range.tell() > max_bits {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_indices_and_lengths_leave_encoder_unchanged() {
        let mut bytes = [0xa5; 256];
        let mut enc = RangeEncoder::new(&mut bytes).unwrap();
        enc.uint(2, 7).unwrap();
        let state = enc.snapshot();
        let previous_bytes = enc.buffer().to_vec();
        let mut indices = Indices::default();
        indices.gains[3] = 41;
        assert_eq!(
            encode_indices(&mut enc, &indices, nlsf::WB, 16, 4, false, &mut 0, &mut 0),
            Err(EncodeError::InvalidSymbol)
        );
        for len in [0, 119, 121, 321] {
            assert_eq!(encode_pulses(&mut enc, &[0; 321], 0, 0, len), Err(EncodeError::InvalidSize));
        }
        assert_eq!(encode_pulses(&mut enc, &[0; 16], 3, 0, 16), Err(EncodeError::InvalidSymbol));
        assert_eq!(enc.snapshot(), state);
        assert_eq!(enc.buffer(), previous_bytes);
    }
}
#[cfg(test)]
mod budget_tests {
    use super::*;
    fn rng(s: &mut u32) -> u32 {
        *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        *s
    }
    #[test]
    fn budgets_preserve_completed_streams_and_only_reject_oversized_ones() {
        let mut seed = 42;
        for case in 0..64 {
            let len = [16, 80, 120, 160, 240, 320][case % 6];
            let mut pulses = [0i8; 320];
            for (i, v) in pulses[..len].iter_mut().enumerate() {
                *v = match case % 8 {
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
                    _ => (rng(&mut seed) >> 16) as i8,
                };
            }
            let signal = case % 3;
            let offset = case % 2;
            let mut output = [0u8; 1274];
            let mut a = RangeEncoder::new(&mut output).unwrap();
            a.bit_logp(true, 1).unwrap();
            a.bit_logp(false, 1).unwrap();
            encode_pulses(&mut a, &pulses, signal, offset, len).unwrap();
            let bits = a.tell();
            let expected_state = a.snapshot();
            let bytes = bits.div_ceil(8) as usize;
            a.shrink(bytes).unwrap();
            a.done().unwrap();
            let expected = a.buffer().to_vec();
            for budget in [0, bits / 2, bits - 1, bits, bits + 1] {
                let mut output = [0xa5u8; 1274];
                let mut b = RangeEncoder::new(&mut output).unwrap();
                b.bit_logp(true, 1).unwrap();
                b.bit_logp(false, 1).unwrap();
                let completed = encode_pulses_budgeted(&mut b, &pulses, signal, offset, len, budget).unwrap();
                if !completed {
                    assert!(bits > budget, "case{case} budget{budget} bits{bits}");
                } else {
                    assert_eq!(b.snapshot(), expected_state);
                    assert!(bits <= budget);
                    b.shrink(bytes).unwrap();
                    b.done().unwrap();
                    assert_eq!(b.buffer(), expected, "case{case} budget{budget}");
                }
            }
        }
    }

    #[test]
    fn voice_entropy_capacity_bound_contract() {
        assert_eq!(MAX_PULSES_TABLE, [8, 10, 12, 16]);
        assert!(SIGN_ICDF.iter().all(|&v| v > 0));
        assert_eq!(LSB_ICDF, [120, 0]);
        // Eight worst-case LSB symbols cost less than nine bits, including
        // integer range subdivision at the minimum normalized range.
        assert!(30719_u128.pow(8) > (1_u128 << 119));
        let non_lsb = 50 + 1 + 20 * 8 + 20 * 15 + 320;
        assert!(non_lsb < 16384);
        assert!(1 + 2 + non_lsb * 8 + 2 + 2521 < 9200);
        assert!(9200_usize.div_ceil(8) < 1274);
        for table in [
            &models::SHELL_CODE_TABLE0,
            &models::SHELL_CODE_TABLE1,
            &models::SHELL_CODE_TABLE2,
            &models::SHELL_CODE_TABLE3,
        ] {
            for (sum, &offset) in SHELL_CODE_TABLE_OFFSETS.iter().enumerate().skip(1) {
                assert_eq!(table.model(usize::from(offset)).values().len(), sum + 1);
            }
        }
        macro_rules! positive {
            ($($table:path),* $(,)?) => {$(
                for offset in 0..$table.len() {
                    let mut previous = 256_u32;
                    for &value in $table.model(offset).values() {
                        assert!(u32::from(value) < previous);
                        previous = u32::from(value);
                    }
                }
            )*};
        }
        positive!(
            models::NLSF_CB1_ICDF_NB_MB,
            models::NLSF_CB2_ICDF_NB_MB,
            models::NLSF_CB1_ICDF_WB,
            models::NLSF_CB2_ICDF_WB,
            models::GAIN_ICDF,
            models::DELTA_GAIN_ICDF,
            models::LBRR_FLAGS_2_ICDF,
            models::LBRR_FLAGS_3_ICDF,
            models::LTPSCALE_ICDF,
            models::TYPE_OFFSET_VAD_ICDF,
            models::TYPE_OFFSET_NO_VAD_ICDF,
            models::NLSF_INTERPOLATION_FACTOR_ICDF,
            models::UNIFORM4_ICDF,
            models::UNIFORM6_ICDF,
            models::UNIFORM8_ICDF,
            models::NLSF_EXT_ICDF,
            models::PITCH_LAG_ICDF,
            models::PITCH_DELTA_ICDF,
            models::PITCH_CONTOUR_ICDF,
            models::PITCH_CONTOUR_NB_ICDF,
            models::PITCH_CONTOUR_10_MS_ICDF,
            models::PITCH_CONTOUR_10_MS_NB_ICDF,
            models::PULSES_PER_BLOCK_ICDF,
            models::RATE_LEVELS_ICDF,
            models::SHELL_CODE_TABLE0,
            models::SHELL_CODE_TABLE1,
            models::SHELL_CODE_TABLE2,
            models::SHELL_CODE_TABLE3,
            models::LTP_PER_INDEX_ICDF,
            models::LTP_GAIN_ICDF_0,
            models::LTP_GAIN_ICDF_1,
            models::LTP_GAIN_ICDF_2,
        );
    }
}

#[test]
fn pulse_rate_matches_independent_candidate_costs() {
    for signal in 0..=2 {
        for blocks in 1..=20 {
            for symbol in 0..=17 {
                let sums: [usize; 20] = core::array::from_fn(|i| (symbol + i * blocks) % 18);
                let shifts = sums.map(|s| u32::from(s == 17));
                let valid = sums.map(|s| s.min(16));
                let expected = (0..9)
                    .min_by_key(|&k| {
                        let mut cost = u32::from(RATE_LEVELS_BITS_Q5[(signal >> 1) * 9 + k]);
                        for &s in &sums[..blocks] {
                            cost += u32::from(PULSES_PER_BLOCK_BITS_Q5[18 * k + s]);
                        }
                        cost
                    })
                    .unwrap();
                assert_eq!(pulse_rate(signal, &valid[..blocks], &shifts[..blocks]), expected);
            }
        }
    }
}

#[test]
fn split_intervals_match_every_original_row() {
    let mut a = [0; 1024];
    let mut b = a;
    let mut packed = RangeEncoder::new(&mut a).unwrap();
    let mut original = RangeEncoder::new(&mut b).unwrap();
    for (depth, table) in [
        &models::SHELL_CODE_TABLE0,
        &models::SHELL_CODE_TABLE1,
        &models::SHELL_CODE_TABLE2,
        &models::SHELL_CODE_TABLE3,
    ]
    .iter()
    .enumerate()
    {
        for (sum, &offset) in SHELL_CODE_TABLE_OFFSETS.iter().enumerate().skip(1) {
            let model = table.model(usize::from(offset));
            for left in 0..=sum {
                encode_split(&mut packed, left, sum, &SPLITS[depth]).unwrap();
                original.icdf(left, &model).unwrap();
                assert_eq!(packed.snapshot(), original.snapshot());
            }
        }
    }
    packed.done().unwrap();
    original.done().unwrap();
    assert_eq!(a, b);
}

#[test]
fn binary_intervals_match_lsb_and_sign_models() {
    let mut a = [0; 128];
    let mut b = a;
    let mut packed = RangeEncoder::new(&mut a).unwrap();
    let mut original = RangeEncoder::new(&mut b).unwrap();
    for (&first, intervals) in SIGN_ICDF.iter().zip(&SIGNS).chain([(&LSB_ICDF[0], &LSB)]) {
        let row = [first, 0];
        let model = crate::range::Icdf8::new(&row, 8).unwrap();
        for (symbol, &interval) in intervals.iter().enumerate() {
            packed.interval_q8(interval).unwrap();
            original.icdf(symbol, &model).unwrap();
            assert_eq!(packed.snapshot(), original.snapshot());
        }
    }
    packed.done().unwrap();
    original.done().unwrap();
    assert_eq!(a, b);
}
