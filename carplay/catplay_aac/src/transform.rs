//! Allocation-free, fixed-point FFT and AAC filter banks.

use crate::fixed::*;
use crate::transform_tables::*;
use core::num::Wrapping as W;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransformError {
    UnsupportedLength,
    BufferTooSmall,
    InvalidSequence,
}

#[cfg(any(target_arch = "arm", target_arch = "aarch64"))]
const SHIFT_A: usize = 0;
#[cfg(not(any(target_arch = "arm", target_arch = "aarch64")))]
const SHIFT_A: usize = 1;
const SHIFT_B: usize = 1 - SHIFT_A;
const C51: Coef = coef(0x79bc3854);
const C52: Coef = coef(0x9d839db0);
const C53: Coef = coef(0xd18053ce);
const C54: Coef = coef(0x478dde64);
const C55: Coef = coef(0xb0000001);
#[allow(non_upper_case_globals)]
const fft16_w16: [[Coef; 2]; 2] = [[coef(0x7641af3d), coef(0x30fbc54d)], [coef(0x30fbc54d), coef(0x7641af3d)]];
#[allow(non_upper_case_globals)]
const fft32_w32: [[Coef; 2]; 6] = [
    [coef(0x7641af3d), coef(0x30fbc54d)],
    [coef(0x30fbc54d), coef(0x7641af3d)],
    [coef(0x7d8a5f40), coef(0x18f8b83c)],
    [coef(0x6a6d98a4), coef(0x471cece7)],
    [coef(0x471cece7), coef(0x6a6d98a4)],
    [coef(0x18f8b83c), coef(0x7d8a5f40)],
];

#[inline]
fn mulw(a: W<i32>, b: Coef) -> W<i32> {
    W(mul_coef(a.0, b))
}
#[inline]
fn mulw_div2(a: W<i32>, b: Coef) -> W<i32> {
    W(mul_coef_div2(a.0, b))
}
#[inline]
fn cmulw_div2(a: W<i32>, b: W<i32>, w: [Coef; 2]) -> (W<i32>, W<i32>) {
    let (r, i) = complex_mul_div2(a.0, b.0, w);
    (W(r), W(i))
}
#[inline]
fn cmulw_q15_div2(a: W<i32>, b: W<i32>, w: [i16; 2]) -> (W<i32>, W<i32>) {
    (
        W(f_mult_div2_sgl(a.0, w[0])) - W(f_mult_div2_sgl(b.0, w[1])),
        W(f_mult_div2_sgl(a.0, w[1])) + W(f_mult_div2_sgl(b.0, w[0])),
    )
}
#[inline]
fn sumdiff(a: W<i32>, b: W<i32>) -> (W<i32>, W<i32>) {
    let wa = mulw_div2(a, coef(0x5a82799a));
    let wb = mulw_div2(b, coef(0x5a82799a));
    (wb - wa, wb + wa)
}

include!("transform_kernels.rs");

#[inline]
fn wrapping_slice(data: &mut [i32]) -> &mut [W<i32>] {
    // Wrapping<T> is repr(transparent), with the same validity and alignment as T.
    // The returned borrow has exactly the input lifetime and is the only mutable view.
    unsafe { core::slice::from_raw_parts_mut(data.as_mut_ptr().cast(), data.len()) }
}

/// Complex forward FFT. Real/imaginary components are interleaved. The exponent
/// records the accumulated power-of-two normalization, just as in FDK `fft`.
/// Input must have one bit of headroom; transform lengths through 512 are supported.
pub fn fft(data: &mut [i32], exponent: &mut i32) -> Result<(), TransformError> {
    if !data.len().is_multiple_of(2) {
        return Err(TransformError::UnsupportedLength);
    }
    let n = data.len() / 2;
    let scale = match n {
        2 => 1,
        4 | 5 => 1,
        8 => 2,
        15 | 16 => 3,
        32 => 4,
        60 => 6,
        64 => 5,
        120 => 7,
        128 => 6,
        240 => 8,
        256 => 7,
        480 => 9,
        512 => 8,
        _ => return Err(TransformError::UnsupportedLength),
    };
    let x = wrapping_slice(data);
    match n {
        2 => {
            let (a, b, c, d) = (x[0], x[1], x[2], x[3]);
            x[0] = (a + c) >> 1;
            x[1] = (b + d) >> 1;
            x[2] = (a - c) >> 1;
            x[3] = (b - d) >> 1;
        }
        4 => fft_4(x),
        5 => fft5(x),
        8 => fft_8(x),
        15 => fft15(x),
        16 => fft_16(x),
        32 => fft_32(x),
        60 => fft_mixed::<8>(x, &RotVectorReal60, &RotVectorImag60),
        120 => fft_mixed::<16>(x, &RotVectorReal120, &RotVectorImag120),
        240 => fft_mixed::<32>(x, &RotVectorReal240, &RotVectorImag240),
        480 => fft_mixed::<64>(x, &RotVectorReal480, &RotVectorImag480),
        _ => fft_radix2(x, n.trailing_zeros()),
    }
    *exponent += scale;
    Ok(())
}

fn fft15(x: &mut [W<i32>]) {
    let rows = x.as_chunks::<2>().0;
    let mut output = [[W(0); 2]; 15];
    fft15_column(rows.try_into().unwrap(), &mut output, 0);
    x.copy_from_slice(output.as_flattened());
}

// Gather directly in the order used by the three-point transforms.
// Each result lane feeds one contiguous five-point transform.
fn fft15_column<const WIDTH: usize>(input: &[[W<i32>; WIDTH]; 15], output: &mut [[W<i32>; WIDTH]; 15], col: usize) {
    let mut b = [[W(0); 10]; 3];
    for i in 0..5 {
        let mut a = [W(0); 6];
        for j in 0..3 {
            let row = &input[(3 * i + 5 * j) % 15];
            a[2 * j] = row[col];
            a[2 * j + 1] = row[col + 1];
        }
        let mut r1 = a[2] + a[4];
        let r2 = mulw(a[2] - a[4], coef(0x91261468));
        let mut s1 = a[0];
        a[0] = (s1 + r1) >> 2;
        r1 = s1 - (r1 >> 1);
        s1 = a[3] + a[5];
        let s2 = mulw(a[3] - a[5], coef(0x91261468));
        let r3 = a[1];
        a[1] = (r3 + s1) >> 2;
        s1 = r3 - (s1 >> 1);
        a[2] = (r1 - s2) >> 2;
        a[4] = (r1 + s2) >> 2;
        a[3] = (s1 + r2) >> 2;
        a[5] = (s1 - r2) >> 2;
        for j in 0..3 {
            b[j][2 * i] = a[2 * j];
            b[j][2 * i + 1] = a[2 * j + 1];
        }
    }
    for lane in &mut b {
        fft5(lane);
    }
    let b = b.as_flattened();
    for (row, j) in output
        .iter_mut()
        .zip([0, 6, 12, 3, 9, 10, 1, 7, 13, 4, 5, 11, 2, 8, 14])
    {
        row[col] = b[2 * j];
        row[col + 1] = b[2 * j + 1];
    }
}

fn fft_mixed<const WIDTH: usize>(x: &mut [W<i32>], re: &[Coef], im: &[Coef]) {
    let rows: &mut [[W<i32>; WIDTH]; 15] = x.as_chunks_mut::<WIDTH>().0.try_into().unwrap();
    let mut scratch = [[W(0); WIDTH]; 15];
    for (i, row) in scratch.iter_mut().enumerate() {
        for (pair, src) in row
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(rows.as_flattened().as_chunks::<30>().0)
        {
            pair[0] = src[2 * i];
            pair[1] = src[2 * i + 1];
        }
        match WIDTH {
            8 => fft_4(row),
            16 => fft_8(row),
            32 => fft_16(row),
            64 => fft_32(row),
            _ => unreachable!(),
        }
    }
    for v in &mut scratch[0] {
        *v >>= 2;
    }
    let mut rotations = re.iter().zip(im);
    for row in &mut scratch[1..] {
        row[0] >>= 2;
        row[1] >>= 2;
        for pair in row[2..].as_chunks_mut::<2>().0 {
            let (&r, &i) = rotations.next().unwrap();
            let (vi, vr) = cmulw_div2(pair[1] >> 1, pair[0] >> 1, [r, i]);
            pair[1] = vi;
            pair[0] = vr;
        }
    }
    for col in (0..WIDTH).step_by(2) {
        fft15_column(&scratch, rows, col);
    }
}

#[inline]
fn butterfly(lo: &mut [W<i32>; 2], hi: &mut [W<i32>; 2], vr: W<i32>, vi: W<i32>) {
    let ur = lo[0] >> 1;
    let ui = lo[1] >> 1;
    *lo = [ur + vr, ui + vi];
    *hi = [ur - vr, ui - vi];
}

// HALF complex numbers on each side. The two slices never overlap,
// and the twiddle offsets are bounded by the stage width.
fn radix_stage<const HALF: usize>(data: &mut [W<i32>]) {
    let pairs = data.as_chunks_mut::<2>().0;
    for block in pairs.chunks_exact_mut(2 * HALF) {
        let (lo, hi) = block.split_at_mut(HALF);
        let lo = lo.first_chunk_mut::<HALF>().unwrap();
        let hi = hi.first_chunk_mut::<HALF>().unwrap();
        let [r, i] = hi[0];
        butterfly(&mut lo[0], &mut hi[0], r >> 1, i >> 1);
        let mid = HALF / 2;
        let [r, i] = hi[mid];
        butterfly(&mut lo[mid], &mut hi[mid], i >> 1, -(r >> 1));
        for j in 1..HALF / 4 {
            let cs = SineTable512[j * (1024 / HALF)];
            let (i, r) = cmulw_div2(hi[j][1], hi[j][0], cs);
            butterfly(&mut lo[j], &mut hi[j], r, i);
            let k = j + mid;
            let (r, i) = cmulw_div2(hi[k][1], hi[k][0], cs);
            butterfly(&mut lo[k], &mut hi[k], r, -i);
            let k = mid - j;
            let (i, r) = cmulw_div2(hi[k][0], hi[k][1], cs);
            butterfly(&mut lo[k], &mut hi[k], r, -i);
            let k = HALF - j;
            let (r, i) = cmulw_div2(hi[k][0], hi[k][1], cs);
            butterfly(&mut lo[k], &mut hi[k], -r, -i);
        }
        let cs = [coef(0x5a82799a); 2];
        let j = HALF / 4;
        let (i, r) = cmulw_div2(hi[j][1], hi[j][0], cs);
        butterfly(&mut lo[j], &mut hi[j], r, i);
        let k = j + mid;
        let (r, i) = cmulw_div2(hi[k][1], hi[k][0], cs);
        butterfly(&mut lo[k], &mut hi[k], r, -i);
    }
}

fn fft_radix2(x: &mut [W<i32>], ldn: u32) {
    let pairs = x.as_chunks_mut::<2>().0;
    for i in 0..pairs.len() {
        let j = (i as u32).reverse_bits() >> (32 - ldn);
        if i < j as usize {
            pairs.swap(i, j as usize);
        }
    }
    for a in x.as_chunks_mut::<8>().0 {
        let mut a00 = (a[0] + a[2]) >> 1;
        let mut a10 = (a[4] + a[6]) >> 1;
        let mut a20 = (a[1] + a[3]) >> 1;
        let mut a30 = (a[5] + a[7]) >> 1;
        a[0] = a00 + a10;
        a[4] = a00 - a10;
        a[1] = a20 + a30;
        a[5] = a20 - a30;
        a00 -= a[2];
        a10 -= a[6];
        a20 -= a[3];
        a30 -= a[7];
        a[2] = a00 + a30;
        a[6] = a00 - a30;
        a[3] = a20 - a10;
        a[7] = a20 + a10;
    }
    radix_stage::<4>(x);
    radix_stage::<8>(x);
    radix_stage::<16>(x);
    radix_stage::<32>(x);
    if ldn >= 7 {
        radix_stage::<64>(x);
    }
    if ldn >= 8 {
        radix_stage::<128>(x);
    }
    if ldn >= 9 {
        radix_stage::<256>(x);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowShape {
    Sine,
    Kbd,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowSequence {
    Long,
    Start,
    Short,
    Stop,
}

fn window(length: usize, shape: WindowShape) -> Result<&'static [[Coef; 2]], TransformError> {
    Ok(match (length, shape) {
        (8, _) => &SineWindow8,
        (16, _) => &SineWindow16,
        (32, _) => &SineWindow32,
        (64, _) => &SineWindow64,
        (120, WindowShape::Kbd) => &KBDWindow120,
        (128, WindowShape::Kbd) => &KBDWindow128,
        (960, WindowShape::Kbd) => &KBDWindow960,
        (1024, WindowShape::Kbd) => &KBDWindow1024,
        (120, _) => &SineWindow120,
        (128, _) => &SineWindow128,
        (240, _) => &SineWindow240,
        (256, _) => &SineWindow256,
        (480, _) => &SineWindow480,
        (512, _) => &SineWindow512,
        (960, _) => &SineWindow960,
        (1024, _) => &SineWindow1024,
        _ => return Err(TransformError::UnsupportedLength),
    })
}

/// In-place type-IV DCT, with the original FDK integer scaling and rounding.
pub fn dct_iv(data: &mut [i32], exponent: &mut i32) -> Result<(), TransformError> {
    let n = data.len();
    let m = n / 2;
    let twiddle = window(n, WindowShape::Sine)?;
    let (sine, step): (&[[Coef; 2]], usize) = match n {
        8 | 16 | 32 | 64 | 128 | 256 | 512 | 1024 => (&SineTable1024, 2048 / n),
        120 | 240 | 480 | 960 => (&SineTable480, 960 / n),
        _ => return Err(TransformError::UnsupportedLength),
    };
    // All supported lengths are divisible by four. Each twiddle pair
    // consumes one complex value from each end of the buffer.
    let (front, back) = data.as_chunks_mut::<2>().0.split_at_mut(m / 2);
    front
        .iter_mut()
        .zip(back.iter_mut().rev())
        .zip(twiddle.as_chunks::<2>().0)
        .for_each(|((lo, hi), w)| {
            let (a, b) = complex_mul_div2(hi[1], lo[0], w[0]);
            let (c, d) = complex_mul_div2(hi[0], lo[1], w[1]);
            *lo = [b >> 1, a >> 1];
            *hi = [d >> 1, (c >> 1).wrapping_neg()];
        });
    fft(data, exponent)?;
    let (front, back) = data.as_chunks_mut::<2>().0.split_at_mut(m / 2);
    let mut pairs = front.iter_mut().zip(back.iter_mut().rev());
    let (mut lo, mut hi) = pairs.next().unwrap();
    let [mut a, mut b] = *hi;
    hi[1] = lo[1].wrapping_neg();
    let mut pos = step;
    for (next_lo, next_hi) in pairs {
        let w = sine[pos];
        pos += step;
        let (c, d) = complex_mul(a, b, w);
        lo[1] = c;
        hi[0] = d;
        lo = next_lo;
        hi = next_hi;
        let (c, d) = complex_mul(lo[1], lo[0], w);
        [a, b] = *hi;
        hi[1] = c.wrapping_neg();
        lo[0] = d;
    }
    a = mul_coef(a, coef(0x5a82799a));
    b = mul_coef(b, coef(0x5a82799a));
    hi[0] = a.wrapping_add(b);
    lo[1] = a.wrapping_sub(b);
    *exponent += 2;
    Ok(())
}

fn imdct_gain(n: usize) -> (i32, i32) {
    let log2 = 31 - (n as u32).leading_zeros() as i32;
    // MDCT_OUTPUT_GAIN=16, MDCT_OUT_HEADROOM=2; original 10-ms gain is f32.
    (if n.is_power_of_two() { 0 } else { 0x44444480 }, -17 - log2)
}

fn scale_spectrum(data: &mut [i32], shift: i32) {
    if shift != 0 {
        let shift = shift.clamp(-31, 31);
        for x in data {
            *x = scale_value_saturating(*x, shift);
        }
    }
}

#[inline]
fn saturating_left(value: i32, shift: u32) -> i32 {
    ((value as i64) << shift).clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// LC forward filter bank. The state owns the previous PCM frame; callers pass
/// one new frame and receive one long spectrum or eight consecutive short spectra.
#[derive(Clone)]
pub struct LcAnalysis {
    n: usize,
    time: [i16; 2048],
    previous_slope: usize,
    previous_shape: WindowShape,
}
impl LcAnalysis {
    pub fn new(frame_len: usize) -> Result<Self, TransformError> {
        if !matches!(frame_len, 960 | 1024) {
            return Err(TransformError::UnsupportedLength);
        }
        Ok(Self {
            n: frame_len,
            time: [0; 2048],
            previous_slope: 0,
            previous_shape: WindowShape::Sine,
        })
    }
    pub fn reset(&mut self) {
        self.time.fill(0);
        self.previous_slope = 0;
        self.previous_shape = WindowShape::Sine;
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    /// Returns the common exponent of all spectra, as FDK's encoder transform.
    pub fn analyze(
        &mut self,
        pcm: &[i16],
        sequence: WindowSequence,
        shape: WindowShape,
        spectrum: &mut [i32],
    ) -> Result<i32, TransformError> {
        let n = self.n;
        let short = sequence == WindowSequence::Short;
        let tl = if short { n / 8 } else { n };
        let fr = if matches!(sequence, WindowSequence::Start | WindowSequence::Short) {
            n / 8
        } else {
            n
        };
        if pcm.len() != n || spectrum.len() < n {
            return Err(TransformError::BufferTooSmall);
        }
        if self.previous_slope > tl {
            return Err(TransformError::InvalidSequence);
        }
        let wr = window(fr, shape)?;
        if self.previous_slope == 0 {
            self.previous_slope = fr;
            self.previous_shape = shape;
        }
        // A long block has one frame on each side. Read the new
        // samples directly and retain just one copy for the next call.
        if short {
            self.time[n..2 * n].copy_from_slice(pcm);
        }
        let mut exponent = 0;
        for w in 0..if short { 8 } else { 1 } {
            let fl = self.previous_slope;
            let nl = (tl - fl) / 2;
            let nr = (tl - fr) / 2;
            let wl = window(fl, self.previous_shape)?;
            let (left, right) = if short {
                let start = (n - tl) / 2 + w * tl;
                self.time[start..start + 2 * tl].split_at(tl)
            } else {
                (&self.time[..n], pcm)
            };
            let output = &mut spectrum[w * tl..(w + 1) * tl];
            let (front, back) = output.split_at_mut(tl / 2);
            for (dst, &x) in back[..nl].iter_mut().zip(left.iter().rev()) {
                *dst = (-i32::from(x)).wrapping_shl(15);
            }
            let (a, b) = left[nl..tl - nl].split_at(fl / 2);
            // Bound both halves and the window once, before the mirrored reads.
            let len = fl / 2;
            let back = &mut back[nl..][..len];
            let b = &b[..len];
            let wl = &wl[..len];
            for i in 0..len {
                back[i] = mul_pcm_coef_div2(a[i], wl[i][1]).wrapping_sub(mul_pcm_coef_div2(b[len - 1 - i], wl[i][0]));
            }
            for (dst, &x) in front[fr / 2..].iter_mut().rev().zip(right) {
                *dst = (-i32::from(x)).wrapping_shl(15);
            }
            let (a, b) = right[nr..tl - nr].split_at(fr / 2);
            let len = fr / 2;
            let front = &mut front[..len];
            let b = &b[..len];
            let wr = &wr[..len];
            for i in 0..len {
                front[len - 1 - i] = mul_pcm_coef_div2(a[i], wr[i][0])
                    .wrapping_add(mul_pcm_coef_div2(b[len - 1 - i], wr[i][1]))
                    .wrapping_neg();
            }
            exponent = 2;
            dct_iv(output, &mut exponent)?;
            self.previous_slope = fr;
            self.previous_shape = shape;
        }
        self.time[..n].copy_from_slice(pcm);
        Ok(exponent)
    }
}

/// AAC-ELD analysis filter bank for a 480- or 512-sample frame.
#[derive(Clone)]
pub struct EldAnalysis {
    n: usize,
    overlap: [i32; 768],
}
impl EldAnalysis {
    pub fn new(frame_len: usize) -> Result<Self, TransformError> {
        if !matches!(frame_len, 480 | 512) {
            return Err(TransformError::UnsupportedLength);
        }
        Ok(Self {
            n: frame_len,
            overlap: [0; 768],
        })
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    pub fn reset(&mut self) {
        self.overlap.fill(0);
    }
    pub fn analyze(&mut self, pcm: &[i16], spectrum: &mut [i32]) -> Result<i32, TransformError> {
        let n = self.n;
        if pcm.len() != n || spectrum.len() < n {
            return Err(TransformError::BufferTooSmall);
        }
        if n == 512 {
            self.window::<512>(pcm, spectrum, &ELDAnalysis512);
        } else {
            self.window::<480>(pcm, spectrum, &ELDAnalysis480);
        }
        let mut exponent = 2;
        dct_iv(&mut spectrum[..n], &mut exponent)?;
        Ok(exponent)
    }

    fn window<const N: usize>(&mut self, pcm: &[i16], spectrum: &mut [i32], window: &[Coef]) {
        let n = N;
        let pcm = pcm.first_chunk::<N>().unwrap();
        let spectrum = spectrum.first_chunk_mut::<N>().unwrap();
        let window = &window[..3 * N];
        let z = &mut self.overlap;
        for i in 0..n / 2 {
            let a = pcm[3 * n / 4 - 1 - i];
            let mut z0 = mul_pcm_coef_div2(a, window[n / 2 - 1 - i]).wrapping_shl(1);
            let mut out = mul_pcm_coef_div2(a, window[n + n / 2 - 1 - i]);
            if i < n / 4 {
                let b = pcm[3 * n / 4 + i];
                z0 = z0.wrapping_add(mul_pcm_coef_div2(b, window[n / 2 + i]).wrapping_shl(1));
                out = out.wrapping_add(mul_pcm_coef_div2(b, window[n + n / 2 + i]));
            }
            out = out.wrapping_add(mul_coef_div2(z[n / 2 + i], window[2 * n + i]) >> 1);
            z[n / 2 + i] = z[i];
            if i >= n / 4 {
                z[n / 2 + i] = z[n / 2 + i].wrapping_add(mul_pcm_coef_div2(pcm[i - n / 4], window[n / 2 + i]).wrapping_shl(1));
            }
            z[i] = z0;
            spectrum[i] = z[n / 2 + i].wrapping_add(mul_coef_div2(z[n + n / 2 - 1 - i], window[2 * n + n / 2 + i]) >> 1);
            spectrum[n - 1 - i] = out;
            z[n + n / 2 - 1 - i] = out;
        }
    }
}

/// AAC-ELD synthesis. Output is the same signed PCM32 and headroom convention
/// as FDK `InvMdctTransformLowDelay_fdk`, before the decoder's final PCM scaling.
#[derive(Clone)]
pub struct EldSynthesis {
    n: usize,
    overlap: [i32; 768],
}
impl EldSynthesis {
    pub fn new(frame_len: usize) -> Result<Self, TransformError> {
        if !matches!(frame_len, 480 | 512) {
            return Err(TransformError::UnsupportedLength);
        }
        Ok(Self {
            n: frame_len,
            overlap: [0; 768],
        })
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    pub fn reset(&mut self) {
        self.overlap.fill(0);
    }
    pub fn synthesize(&mut self, spectrum: &mut [i32], exponent: i32, output: &mut [i32]) -> Result<usize, TransformError> {
        let n = self.n;
        if spectrum.len() < n || output.len() < n {
            return Err(TransformError::BufferTooSmall);
        }
        let spec = &mut spectrum[..n];
        let (gain, e) = imdct_gain(n);
        let mut scale = exponent + e;
        dct_iv(spec, &mut scale)?;
        if gain != 0 {
            multiply_gain(spec, gain);
        }
        scale_spectrum(spec, scale);
        if n == 512 {
            self.overlap_add::<512>(spec, output, &LowDelaySynthesis512);
        } else {
            self.overlap_add::<480>(spec, output, &LowDelaySynthesis480);
        }
        Ok(n)
    }

    fn overlap_add<const N: usize>(&mut self, spec: &[i32], output: &mut [i32], window: &[Coef]) {
        let n = N;
        let spec = spec.first_chunk::<N>().unwrap();
        let output = output.first_chunk_mut::<N>().unwrap();
        let z = &mut self.overlap;
        assert_eq!(window.len(), 3 * n);
        for i in 0..n / 2 {
            let z2 = spec[n / 2 + i];
            let z0 = add_saturating(z2, mul_coef_div2(z[n / 2 + i], window[2 * n + i]) >> 1);
            z[n / 2 + i] = add_saturating(spec[n / 2 - 1 - i], mul_coef_div2(z[n + i], window[2 * n + n / 2 + i]) >> 1);
            let t1 = mul_coef_div2(z[n / 2 + i], window[n + n / 2 - 1 - i]).wrapping_add(mul_coef_div2(z[i], window[n + n / 2 + i]));
            output[3 * n / 4 - 1 - i] = t1;
            if i >= n / 4 {
                let t0 = mul_coef_div2(z[n / 2 + i], window[n / 2 - 1 - i]).wrapping_add(mul_coef_div2(z[i], window[n / 2 + i]));
                output[i - n / 4] = saturating_left(t0, 1);
            }
            z[i] = z0;
            z[n + i] = z2;
        }
        for i in 0..n / 4 {
            output[3 * n / 4 + i] = saturating_left(mul_coef_div2(z[i], window[n / 2 + i]), 1);
        }
    }
}

/// LC inverse filter bank with exact long/start/eight-short/stop overlap handling.
/// Spectrum exponents must match FDK `specScale`, one exponent per window.
#[derive(Clone)]
pub struct LcSynthesis {
    n: usize,
    overlap: [i32; 1024],
    previous_length: usize,
    previous_slope: usize,
    previous_offset: usize,
    previous_shape: WindowShape,
    buffered: usize,
}
impl LcSynthesis {
    pub fn new(frame_len: usize) -> Result<Self, TransformError> {
        if !matches!(frame_len, 960 | 1024) {
            return Err(TransformError::UnsupportedLength);
        }
        Ok(Self {
            n: frame_len,
            overlap: [0; 1024],
            previous_length: 0,
            previous_slope: 0,
            previous_offset: 0,
            previous_shape: WindowShape::Sine,
            buffered: 0,
        })
    }
    pub fn reset(&mut self) {
        self.overlap.fill(0);
        self.previous_length = 0;
        self.previous_slope = 0;
        self.previous_offset = 0;
        self.buffered = 0;
        self.previous_shape = WindowShape::Sine;
    }
    pub fn frame_len(&self) -> usize {
        self.n
    }
    fn adapt(&mut self, fl: &mut usize, nl: &mut usize, shape: WindowShape) {
        let mut current = false;
        if self.previous_length == 0 {
            self.previous_slope = *fl;
            self.previous_shape = shape;
            self.previous_offset = (self.n - *fl) / 2;
            self.previous_length = self.n;
            self.buffered = 0;
            current = true;
        }
        let diff = (self.previous_slope as i32 - *fl as i32) / 2;
        current |= self.previous_offset as i32 + diff > 0;
        let previous = *nl as i32 - diff > 0;
        if current && previous && *fl < self.previous_slope {
            current = false;
        }
        if current {
            self.previous_offset = (self.previous_offset as i32 + diff) as usize;
            self.previous_slope = *fl;
            self.previous_shape = shape;
        } else {
            *nl = (*nl as i32 - diff) as usize;
            *fl = self.previous_slope;
        }
    }
    pub fn synthesize(
        &mut self,
        spectrum: &mut [i32],
        exponents: &[i32],
        sequence: WindowSequence,
        shape: WindowShape,
        output: &mut [i32],
    ) -> Result<usize, TransformError> {
        let n = self.n;
        let short = sequence == WindowSequence::Short;
        let count = if short { 8 } else { 1 };
        let tl = if short { n / 8 } else { n };
        if spectrum.len() < n || output.len() < n || exponents.len() < count {
            return Err(TransformError::BufferTooSmall);
        }
        let mut fl = if matches!(sequence, WindowSequence::Short | WindowSequence::Stop) {
            n / 8
        } else {
            n
        };
        let fr = if matches!(sequence, WindowSequence::Start | WindowSequence::Short) {
            n / 8
        } else {
            n
        };
        let nr = (tl - fr) / 2;
        let mut nl = (tl - fl) / 2;
        if self.previous_slope != fl {
            self.adapt(&mut fl, &mut nl, shape);
        }
        let mut produced = self.buffered;
        output[..produced].copy_from_slice(&self.overlap[..produced]);
        self.buffered = 0;
        let (gain, gain_e) = imdct_gain(tl);
        for w in 0..count {
            if self.previous_slope != fl {
                self.adapt(&mut fl, &mut nl, shape);
            }
            let window = window(fl, self.previous_shape)?;
            let spec = &mut spectrum[w * tl..(w + 1) * tl];
            let mut scale = gain_e;
            dct_iv(spec, &mut scale)?;
            if gain != 0 {
                multiply_gain(spec, gain);
            }
            scale_spectrum(spec, exponents[w].saturating_add(scale).min(31));
            let first_pending = produced >= n;
            let first = if first_pending {
                let p = self.buffered;
                self.buffered += self.previous_offset + fl / 2;
                p
            } else {
                let p = produced;
                produced += self.previous_offset + fl / 2;
                p
            };
            let second_pending = produced >= n;
            let second = if second_pending {
                let p = self.buffered;
                self.buffered += fl / 2 + nl;
                p
            } else {
                let p = produced;
                produced += fl / 2 + nl;
                p
            };
            let mut ov = 1023;
            for i in 0..self.previous_offset {
                let x = self.overlap[ov].wrapping_neg();
                ov -= 1;
                if first_pending {
                    self.overlap[first + i] = x
                } else {
                    output[first + i] = x
                }
            }
            for i in 0..fl / 2 {
                let (a, b) = complex_mul_div2(spec[tl - fl / 2 + i], self.overlap[ov].wrapping_neg(), window[i]);
                ov -= 1;
                let x = scale_value_saturating(b, 1);
                let y = scale_value_saturating(a.wrapping_neg(), 1);
                if first_pending {
                    self.overlap[first + self.previous_offset + i] = x
                } else {
                    output[first + self.previous_offset + i] = x
                }
                if second_pending {
                    self.overlap[second + fl / 2 - 1 - i] = y
                } else {
                    output[second + fl / 2 - 1 - i] = y
                }
            }
            for i in 0..nl {
                let x = spec[tl - fl / 2 - 1 - i].wrapping_neg();
                if second_pending {
                    self.overlap[second + fl / 2 + i] = x
                } else {
                    output[second + fl / 2 + i] = x
                }
            }
            self.overlap[1024 - tl / 2..].copy_from_slice(&spec[..tl / 2]);
            self.previous_offset = nr;
            self.previous_slope = fr;
            self.previous_length = tl;
            self.previous_shape = shape;
        }
        Ok(produced)
    }
}
