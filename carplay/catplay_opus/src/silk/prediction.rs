//! Fixed-point SILK LPC and NLSF encoding.
use super::{math::*, nlsf};
mod lpc;
mod quantizer;
pub use lpc::{BurgEnergy, FindLpcConfig, a2nlsf, burg, find_lpc};
#[derive(Clone, Copy, Debug)]
pub enum PredictionOrder {
    NbMb,
    Wb,
}
impl PredictionOrder {
    /// Number of LPC coefficients for this prediction order.
    #[expect(clippy::len_without_is_empty, reason = "Both SILK orders have a fixed, nonzero coefficient count")]
    pub const fn len(self) -> usize {
        match self {
            Self::NbMb => 10,
            Self::Wb => 16,
        }
    }
    fn codebook(self) -> nlsf::Codebook {
        match self {
            Self::NbMb => nlsf::NB_MB,
            Self::Wb => nlsf::WB,
        }
    }
}
/// Caller-owned survivor storage; reusable across frames and sample rates.
pub struct PredictionScratch {
    errors: [i32; 32],
    candidates: [usize; 32],
    paths: [[i8; 16]; 32],
    rd: [i32; 32],
    pub(crate) residual: [i16; 192],
}
impl PredictionScratch {
    pub const fn new() -> Self {
        Self {
            errors: [0; 32],
            candidates: [0; 32],
            paths: [[0; 16]; 32],
            rd: [0; 32],
            residual: [0; 192],
        }
    }
}
impl Default for PredictionScratch {
    fn default() -> Self {
        Self::new()
    }
}
/// Laroia NLSF weights in Q2, including saturated weights for coincident roots.
pub fn laroia_weights(x: &[i16], w: &mut [i16]) {
    assert!(x.len() >= 2 && x.len() == w.len());
    let mut left = (1 << 17) / i32::from(x[0]).max(1);
    for i in 0..x.len() {
        let right = (1 << 17)
            / if i + 1 == x.len() {
                32768 - i32::from(x[i])
            } else {
                i32::from(x[i + 1]) - i32::from(x[i])
            }
            .max(1);
        w[i] = (left + right).min(32767) as i16;
        left = right;
    }
}
// silk_insertion_sort_increasing: only the requested prefix is sorted/written.
// Strict comparisons retain original codebook order when errors are equal.
fn sort_increasing(values: &mut [i32], indices: &mut [usize], survivors: usize) {
    assert!(survivors > 0 && survivors <= values.len() && indices.len() >= survivors);
    for (i, index) in indices[..survivors].iter_mut().enumerate() {
        *index = i;
    }
    for i in 1..survivors {
        let value = values[i];
        let mut j = i;
        while j > 0 && value < values[j - 1] {
            values[j] = values[j - 1];
            indices[j] = indices[j - 1];
            j -= 1;
        }
        values[j] = value;
        indices[j] = i;
    }
    for i in survivors..values.len() {
        let value = values[i];
        if value < values[survivors - 1] {
            let mut j = survivors - 1;
            while j > 0 && value < values[j - 1] {
                values[j] = values[j - 1];
                indices[j] = indices[j - 1];
                j -= 1;
            }
            values[j] = value;
            indices[j] = i;
        }
    }
}
/// Encode/decode NLSFs using the complete two-stage delayed-decision quantizer.
#[expect(
    clippy::too_many_arguments,
    reason = "Preserve the public NLSF interface and caller-owned survivor storage"
)]
pub fn encode_nlsf(
    x: &mut [i16; 16],
    w: &[i16; 16],
    order: PredictionOrder,
    mu: i32,
    survivors: usize,
    signal: u8,
    indices: &mut [i8; 17],
    scratch: &mut PredictionScratch,
) -> i32 {
    assert!((1..=32).contains(&survivors) && (0..=32767).contains(&mu) && signal <= 2);
    let cb = order.codebook();
    let d = cb.order;
    nlsf::stabilize(&mut x[..d], cb.min_delta_q15);
    for k in 0..32 {
        let mut sum = 0i32;
        let mut prev = 0;
        for i in (0..d).rev() {
            let diff = i32::from(x[i]) - (i32::from(cb.cb1_q8[k * d + i]) << 7);
            let weighted = diff * i32::from(cb.weights_q9[k * d + i]);
            sum = sum.wrapping_add((weighted - (prev >> 1)).abs());
            prev = weighted;
        }
        scratch.errors[k] = sum;
    }
    sort_increasing(&mut scratch.errors, &mut scratch.candidates, survivors);
    for s in 0..survivors {
        let k = scratch.candidates[s];
        let mut res = [0; 16];
        let mut adj = [0; 16];
        for i in 0..d {
            let weight = i32::from(cb.weights_q9[k * d + i]);
            res[i] = (((i32::from(x[i]) - (i32::from(cb.cb1_q8[k * d + i]) << 7)) * weight) >> 14) as i16;
            adj[i] = div32_var_q(i32::from(w[i]), weight * weight, 21) as i16;
        }
        let mut entropy = [0; 16];
        let mut pred = [0; 16];
        nlsf::unpack(cb, k, &mut entropy, &mut pred);
        let rd = quantizer::quantize(&mut scratch.paths[s], &res, &adj, &pred, &entropy, order, mu);
        let icdf = cb.cb1_icdf.model((usize::from(signal) >> 1) * 32).values();
        let offset = 0;
        let prob = if k == 0 {
            256 - i32::from(icdf[offset])
        } else {
            i32::from(icdf[offset + k - 1]) - i32::from(icdf[offset + k])
        };
        scratch.rd[s] = rd.wrapping_add(((8 << 7) - lin2log(prob)) * (mu >> 2));
    }
    let mut winner = [0];
    sort_increasing(&mut scratch.rd[..survivors], &mut winner, 1);
    let best = winner[0];
    indices[0] = scratch.candidates[best] as i8;
    indices[1..d + 1].copy_from_slice(&scratch.paths[best][..d]);
    nlsf::decode(indices, cb, x);
    scratch.rd[0]
}
#[derive(Clone, Copy, Debug)]
pub struct ProcessNlsfConfig {
    pub order: PredictionOrder,
    pub speech_activity_q8: i32,
    pub subframes: usize,
    pub interpolation_q2: u8,
    pub survivors: usize,
    pub signal_type: u8,
}
/// Quantize NLSFs and produce the two Q12 LPC sets. Previous quantized NLSFs are read-only.
pub fn process_nlsfs(
    x: &mut [i16; 16],
    previous: &[i16; 16],
    config: ProcessNlsfConfig,
    lpc: &mut [[i16; 16]; 2],
    indices: &mut [i8; 17],
    scratch: &mut PredictionScratch,
) -> i32 {
    let c = config;
    assert!((0..=256).contains(&c.speech_activity_q8) && (c.subframes == 2 || c.subframes == 4) && c.interpolation_q2 <= 4);
    let d = c.order.len();
    let mut mu = smlawb(3146, -268435, c.speech_activity_q8);
    if c.subframes == 2 {
        mu += mu >> 1;
    }
    let mut weights = [0; 16];
    laroia_weights(&x[..d], &mut weights[..d]);
    let mut temp = [0; 16];
    if c.interpolation_q2 < 4 {
        interpolate(previous, x, c.interpolation_q2, &mut temp, d);
        let mut first = [0; 16];
        laroia_weights(&temp[..d], &mut first[..d]);
        let square = i32::from(c.interpolation_q2).pow(2) << 11;
        for i in 0..d {
            weights[i] = ((i32::from(weights[i]) >> 1) + ((i32::from(first[i]) * square) >> 16)) as i16;
        }
    }
    let rd = encode_nlsf(x, &weights, c.order, mu, c.survivors, c.signal_type, indices, scratch);
    nlsf::to_lpc(&x[..d], &mut lpc[1][..d]);
    if c.interpolation_q2 < 4 {
        interpolate(previous, x, c.interpolation_q2, &mut temp, d);
        nlsf::to_lpc(&temp[..d], &mut lpc[0][..d]);
    } else {
        let second = lpc[1];
        lpc[0][..d].copy_from_slice(&second[..d]);
    }
    rd
}
fn interpolate(a: &[i16; 16], b: &[i16; 16], factor: u8, out: &mut [i16; 16], d: usize) {
    for i in 0..d {
        out[i] = (i32::from(a[i]) + (((i32::from(b[i]) - i32::from(a[i])) * i32::from(factor)) >> 2)) as i16;
    }
}

#[cfg(test)]
mod tests {
    use super::sort_increasing;
    #[test]
    fn partial_sort_preserves_ties_and_unrequested_tail() {
        // Pinned sort.c uses strict comparisons, so original index 1 wins
        // the three-way tie at value 2. Slots after K are never written.
        let original = [5, 2, 2, 7, 1, 2, 1, 6];
        let mut values = original;
        let mut indices = [99; 8];
        sort_increasing(&mut values, &mut indices, 3);
        assert_eq!(&values[..3], &[1, 1, 2]);
        assert_eq!(&indices[..3], &[4, 6, 1]);
        assert_eq!(&values[3..], &original[3..]);
        assert_eq!(&indices[3..], &[99; 5]);
        let mut equal = [4; 8];
        let mut indices = [99; 8];
        sort_increasing(&mut equal, &mut indices, 2);
        assert_eq!(equal, [4; 8]);
        assert_eq!(indices, [0, 1, 99, 99, 99, 99, 99, 99]);
    }
}
