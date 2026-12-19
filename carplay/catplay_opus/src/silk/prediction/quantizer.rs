// SILK delayed-decision NLSF residual quantizer.
use super::PredictionOrder;
use crate::silk::tables::{NLSF_CB2_BITS_NB_MB_Q5, NLSF_CB2_BITS_WB_Q5};

pub(super) fn quantize(
    indices: &mut [i8; 16],
    x: &[i16; 16],
    w: &[i16; 16],
    pred: &[u8; 16],
    entropy: &[usize; 16],
    prediction_order: PredictionOrder,
    mu: i32,
) -> i32 {
    let (rates, inverse) = match prediction_order {
        PredictionOrder::NbMb => (&NLSF_CB2_BITS_NB_MB_Q5, 356),
        PredictionOrder::Wb => (&NLSF_CB2_BITS_WB_Q5, 427),
    };
    let step = prediction_order.codebook().step_q16;
    let order = prediction_order.len();
    let mut low = [0i32; 20];
    let mut high = [0i32; 20];
    for k in -10i32..10 {
        let mut a = k << 10;
        let mut b = a + 1024;
        if k > 0 {
            a -= 102;
            b -= 102;
        } else if k == 0 {
            b -= 102;
        } else if k == -1 {
            a += 102;
        } else {
            a += 102;
            b += 102;
        }
        low[(k + 10) as usize] = (a * step) >> 16;
        high[(k + 10) as usize] = (b * step) >> 16;
    }
    let mut ind = [[0i8; 16]; 4];
    let mut prev = [0i16; 8];
    let mut rd = [0i32; 8];
    let mut n = 1;
    for i in (0..order).rev() {
        let rate = &rates[entropy[i]..];
        for j in 0..n {
            let prediction = (i32::from(pred[i]) * i32::from(prev[j])) >> 8;
            let residual = i32::from(x[i]) - prediction;
            let k = ((inverse * (residual as i16 as i32)) >> 16).clamp(-10, 9);
            ind[j][i] = k as i8;
            let a = (low[(k + 10) as usize] + prediction) as i16;
            let b = (high[(k + 10) as usize] + prediction) as i16;
            prev[j] = a;
            prev[j + n] = b;
            let (r0, r1) = if k + 1 >= 4 {
                if k + 1 == 4 {
                    (i32::from(rate[(k + 4) as usize]), 280)
                } else {
                    (108 + 43 * k, 151 + 43 * k)
                }
            } else if k <= -4 {
                if k == -4 {
                    (280, i32::from(rate[(k + 5) as usize]))
                } else {
                    (108 - 43 * k, 65 - 43 * k)
                }
            } else {
                (i32::from(rate[(k + 4) as usize]), i32::from(rate[(k + 5) as usize]))
            };
            let base = rd[j];
            let da = (i32::from(x[i]) - i32::from(a)) as i16 as i32;
            let db = (i32::from(x[i]) - i32::from(b)) as i16 as i32;
            rd[j] = base
                .wrapping_add((da * da).wrapping_mul(i32::from(w[i])))
                .wrapping_add(mu * r0);
            rd[j + n] = base
                .wrapping_add((db * db).wrapping_mul(i32::from(w[i])))
                .wrapping_add(mu * r1);
        }
        if n <= 2 {
            for j in 0..n {
                ind[j + n][i] = ind[j][i] + 1;
            }
            n *= 2;
            for j in n..4 {
                ind[j][i] = ind[j - n][i];
            }
        } else {
            let mut sort = [0; 4];
            let mut min = [0; 4];
            let mut max = [0; 4];
            for j in 0..4 {
                if rd[j] > rd[j + 4] {
                    rd.swap(j, j + 4);
                    prev.swap(j, j + 4);
                    sort[j] = j + 4;
                } else {
                    sort[j] = j;
                }
                min[j] = rd[j];
                max[j] = rd[j + 4];
            }
            loop {
                let mut small = i32::MAX;
                let mut large = 0;
                let mut si = 0;
                let mut li = 0;
                for j in 0..4 {
                    if small > max[j] {
                        small = max[j];
                        si = j;
                    }
                    if large < min[j] {
                        large = min[j];
                        li = j;
                    }
                }
                if small >= large {
                    break;
                }
                sort[li] = sort[si] ^ 4;
                rd[li] = rd[si + 4];
                prev[li] = prev[si + 4];
                min[li] = 0;
                max[si] = i32::MAX;
                ind[li] = ind[si];
            }
            for j in 0..4 {
                ind[j][i] += (sort[j] >> 2) as i8;
            }
        }
    }
    let mut best = 0;
    for j in 1..8 {
        if rd[j] < rd[best] {
            best = j;
        }
    }
    indices[..order].copy_from_slice(&ind[best & 3][..order]);
    indices[0] += (best >> 2) as i8;
    rd[best]
}
