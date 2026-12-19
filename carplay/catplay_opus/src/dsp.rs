//! CELT correlation kernels with caller-owned slices and wrapping accumulators.
//!
//! MIPS32r2 and RV32 M share the portable four-lag kernel with scalar
//! targets. ARMv7 NEON retains its vector implementation.
//! The compiler target must describe the CPU on which this code will execute.
//! Dispatch is at compile time; this crate does not probe a running CPU.

/// A checked buffer contract failed. No output is modified on failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DspError {
    LengthMismatch,
    InputTooShort,
    EmptyPitchRange,
    LengthOverflow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    Scalar,
    ArmNeon,
    Mips32r2,
    Riscv32M,
}

/// Target profile, independent of whether the kernel uses inline assembly.
pub const fn backend() -> Backend {
    if cfg!(all(target_arch = "arm", target_feature = "neon")) {
        Backend::ArmNeon
    } else if cfg!(target_arch = "mips") {
        Backend::Mips32r2
    } else if cfg!(all(target_arch = "riscv32", target_feature = "m")) {
        Backend::Riscv32M
    } else {
        Backend::Scalar
    }
}

#[cfg(all(target_arch = "arm", target_feature = "neon"))]
#[path = "arch/arm.rs"]
mod arch;
#[inline]
fn equal_lengths(x: &[i16], y: &[i16]) -> Result<(), DspError> {
    if x.len() == y.len() {
        Ok(())
    } else {
        Err(DspError::LengthMismatch)
    }
}

#[inline]
fn correlation_lengths(x: &[i16], y: &[i16], count: usize) -> Result<(), DspError> {
    if count == 0 {
        return Err(DspError::EmptyPitchRange);
    }
    let need = x
        .len()
        .checked_add(count - 1)
        .ok_or(DspError::LengthOverflow)?;
    if y.len() < need { Err(DspError::InputTooShort) } else { Ok(()) }
}

#[inline]
fn inner_unchecked(x: &[i16], y: &[i16]) -> i32 {
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    {
        arch::inner_prod(x, y)
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
    {
        scalar::inner_unchecked(x, y)
    }
}

#[inline]
fn xcorr4_unchecked(x: &[i16], y: &[i16]) -> [i32; 4] {
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    {
        arch::xcorr4(x, y)
    }
    #[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
    {
        scalar::xcorr4_unchecked(x, y)
    }
}

/// Sum `x[i] * y[i]` modulo 2^32, interpreted as signed. Equal lengths required.
/// Empty slices give zero.
pub fn inner_prod(x: &[i16], y: &[i16]) -> Result<i32, DspError> {
    equal_lengths(x, y)?;
    Ok(inner_unchecked(x, y))
}

/// Two inner products sharing `x`. All three slices must have equal lengths.
pub fn dual_inner_prod(x: &[i16], y1: &[i16], y2: &[i16]) -> Result<[i32; 2], DspError> {
    equal_lengths(x, y1)?;
    equal_lengths(x, y2)?;
    Ok([inner_unchecked(x, y1), inner_unchecked(x, y2)])
}

/// Add correlations at lags 0..4 to `sum`. Requires `y.len() >= x.len() + 3`.
/// Unlike the C helper this also defines the lengths 0, 1, and 2 safely.
pub fn xcorr4(x: &[i16], y: &[i16], sum: &mut [i32; 4]) -> Result<(), DspError> {
    correlation_lengths(x, y, 4)?;
    let v = xcorr4_unchecked(x, y);
    for (s, v) in sum.iter_mut().zip(v) {
        *s = s.wrapping_add(v);
    }
    Ok(())
}

/// Write correlations for all lags in `out`, returning their maximum, at least 1.
///
/// `out` must be nonempty and `y.len() >= x.len() + out.len() - 1`.
/// The returned minimum of 1 is the fixed-point libopus pitch-search contract.
pub fn pitch_xcorr(x: &[i16], y: &[i16], out: &mut [i32]) -> Result<i32, DspError> {
    correlation_lengths(x, y, out.len())?;
    let mut maxcorr = 1;
    let mut lag = 0;
    while out.len() - lag >= 4 {
        let sum = xcorr4_unchecked(x, &y[lag..]);
        out[lag..lag + 4].copy_from_slice(&sum);
        for value in sum {
            maxcorr = maxcorr.max(value);
        }
        lag += 4;
    }
    while lag < out.len() {
        let sum = inner_unchecked(x, &y[lag..lag + x.len()]);
        out[lag] = sum;
        maxcorr = maxcorr.max(sum);
        lag += 1;
    }
    Ok(maxcorr)
}

/// Portable reference implementation, available even when assembly is enabled.
pub mod scalar {
    use super::{DspError, correlation_lengths, equal_lengths};

    #[inline]
    pub(super) fn inner_unchecked(x: &[i16], y: &[i16]) -> i32 {
        let mut acc = 0i32;
        for (&a, &b) in x.iter().zip(y) {
            acc = acc.wrapping_add(a as i32 * b as i32);
        }
        acc
    }

    #[inline]
    #[expect(
        clippy::chunks_exact_to_as_chunks,
        reason = "Paired slice iterators save a register move for every four input samples on ARMv5TE"
    )]
    pub(super) fn xcorr4_unchecked(x: &[i16], y: &[i16]) -> [i32; 4] {
        let mut sum = [0i32; 4];
        if x.is_empty() {
            return sum;
        }
        // Callers establish y.len() >= x.len()+3. Like xcorr_kernel_c,
        // retain three y samples and load only one new sample for each x.
        // Keep them sign-extended so the loop can reuse each value as i32.
        let mut y0 = i32::from(y[0]);
        let mut y1 = i32::from(y[1]);
        let mut y2 = i32::from(y[2]);
        let mut step = |a: i16, y3: i16| {
            let a = i32::from(a);
            sum[0] = sum[0].wrapping_add(a * y0);
            sum[1] = sum[1].wrapping_add(a * y1);
            sum[2] = sum[2].wrapping_add(a * y2);
            sum[3] = sum[3].wrapping_add(a * i32::from(y3));
            y0 = y1;
            y1 = y2;
            y2 = i32::from(y3);
        };
        // As in xcorr_kernel_c, advance four samples per branch so that
        // each loaded y can feed all four lag accumulators in registers.
        let xs = x.chunks_exact(4);
        let ys = y[3..x.len() + 3].chunks_exact(4);
        let tail = xs.remainder().iter().zip(ys.remainder());
        for (a, b) in xs.zip(ys) {
            step(a[0], b[0]);
            step(a[1], b[1]);
            step(a[2], b[2]);
            step(a[3], b[3]);
        }
        for (&a, &b) in tail {
            step(a, b);
        }
        sum
    }

    pub fn inner_prod(x: &[i16], y: &[i16]) -> Result<i32, DspError> {
        equal_lengths(x, y)?;
        Ok(inner_unchecked(x, y))
    }

    pub fn dual_inner_prod(x: &[i16], y1: &[i16], y2: &[i16]) -> Result<[i32; 2], DspError> {
        equal_lengths(x, y1)?;
        equal_lengths(x, y2)?;
        let mut sum = [0i32; 2];
        for i in 0..x.len() {
            sum[0] = sum[0].wrapping_add(x[i] as i32 * y1[i] as i32);
            sum[1] = sum[1].wrapping_add(x[i] as i32 * y2[i] as i32);
        }
        Ok(sum)
    }

    pub fn xcorr4(x: &[i16], y: &[i16], sum: &mut [i32; 4]) -> Result<(), DspError> {
        correlation_lengths(x, y, 4)?;
        for (s, v) in sum.iter_mut().zip(xcorr4_unchecked(x, y)) {
            *s = s.wrapping_add(v);
        }
        Ok(())
    }

    pub fn pitch_xcorr(x: &[i16], y: &[i16], out: &mut [i32]) -> Result<i32, DspError> {
        correlation_lengths(x, y, out.len())?;
        let mut maxcorr = 1;
        for (lag, dst) in out.iter_mut().enumerate() {
            *dst = inner_unchecked(x, &y[lag..lag + x.len()]);
            maxcorr = maxcorr.max(*dst);
        }
        Ok(maxcorr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_lengths_without_mutating_output() {
        assert_eq!(inner_prod(&[1], &[]), Err(DspError::LengthMismatch));
        let mut sums = [11, 12, 13, 14];
        assert_eq!(xcorr4(&[1, 2, 3], &[4, 5], &mut sums), Err(DspError::InputTooShort));
        assert_eq!(sums, [11, 12, 13, 14]);
        assert_eq!(pitch_xcorr(&[], &[], &mut []), Err(DspError::EmptyPitchRange));
    }

    #[test]
    fn four_lags_match_independent_dots_including_tails() {
        let x: [i16; 83] = core::array::from_fn(|i| (i * 19319 + 32768) as i16);
        let y: [i16; 89] = core::array::from_fn(|i| (i * 28703 + 32767) as i16);
        for n in 0..=x.len() {
            let mut actual = [0; 7];
            let mut expected = [0; 7];
            let peak = pitch_xcorr(&x[..n], &y[..n + 6], &mut actual).unwrap();
            let reference = scalar::pitch_xcorr(&x[..n], &y[..n + 6], &mut expected).unwrap();
            assert_eq!((actual, peak), (expected, reference));
        }
    }

    #[test]
    fn empty_inputs_and_wrap_are_defined() {
        assert_eq!(inner_prod(&[], &[]), Ok(0));
        assert_eq!(inner_prod(&[i16::MIN; 4], &[i16::MIN; 4]), Ok(0));
        let mut sums = [1, 2, 3, 4];
        xcorr4(&[], &[0; 3], &mut sums).unwrap();
        assert_eq!(sums, [1, 2, 3, 4]);
    }
}
