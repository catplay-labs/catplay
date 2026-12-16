// Frame scan indices into a row-major 4x4 transform.
const SCAN: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const UNSCAN: [usize; 16] = {
    let mut unscan = [0; 16];
    let mut i = 0;
    while i < 16 {
        unscan[SCAN[i]] = i;
        i += 1;
    }
    unscan
};
const LUMA_BLOCK_RASTER: [usize; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];
const CHROMA_BLOCK_RASTER: [usize; 4] = [0, 1, 2, 3];

const QUANT: [[i32; 3]; 6] = [
    [13107, 8066, 5243],
    [11916, 7490, 4660],
    [10082, 6554, 4194],
    [9362, 5825, 3647],
    [8192, 5243, 3355],
    [7282, 4559, 2893],
];
const DEQUANT: [[i32; 3]; 6] = [[10, 13, 16], [11, 14, 18], [13, 16, 20], [14, 18, 23], [16, 20, 25], [18, 23, 29]];

pub(super) struct Quantizer {
    dc_multiplier: i32,
    dc_bias: i32,
    multiplier: [u16; 16],
    bias: [u16; 16],
    inverse_scale: [i32; 16],
}

impl Quantizer {
    pub(super) fn new(qp: u8) -> Self {
        let exponent = qp / 6;
        let multiplier = QUANT[(qp % 6) as usize].map(|scale| {
            if exponent == 0 {
                scale * 2
            } else {
                (scale + (1 << (exponent - 1)) / 2) >> (exponent - 1)
            }
        });
        // x264's default intra deadzone parameter is 11 for both luma and chroma.
        let bias = multiplier.map(|m| (((21 << 10) + m / 2) / m).min((1 << 15) / m));
        let inverse_scale = DEQUANT[(qp % 6) as usize].map(|scale| scale << exponent);
        let categories: [usize; 16] = std::array::from_fn(|i| (i & 1) + ((i >> 2) & 1));
        Self {
            dc_multiplier: multiplier[0] >> 1,
            dc_bias: bias[0] * 2,
            multiplier: categories.map(|c| multiplier[c] as u16),
            bias: categories.map(|c| bias[c] as u16),
            inverse_scale: categories.map(|c| inverse_scale[c]),
        }
    }

    fn dc(&self, value: i32) -> i32 {
        value.signum() * (((value.abs() + self.dc_bias) * self.dc_multiplier) >> 16)
    }

    #[inline(always)]
    fn ac(&self, coeff: [i16; 16]) -> [i16; 16] {
        // Quantize in raster order so all lanes can use the high half of a 16x16 multiply.
        let mut levels = [0; 16];
        for i in 0..16 {
            let value = coeff[i];
            let magnitude = value.unsigned_abs() + self.bias[i];
            let level = ((u32::from(magnitude) * u32::from(self.multiplier[i])) >> 16) as i16;
            levels[i] = if value < 0 { -level } else { level };
        }
        levels[0] = 0;
        SCAN.map(|i| levels[i])
    }
}

// Both the input and result use row-major layout. The inverse transform must do
// horizontal butterflies first, as its arithmetic right shifts round signed values.
#[inline]
fn separable4<T: Copy + Default>(block: [T; 16], butterfly: impl Fn([T; 4]) -> [T; 4]) -> [T; 16] {
    let mut intermediate = [T::default(); 16];
    for (row, input) in intermediate.chunks_exact_mut(4).zip(block.chunks_exact(4)) {
        row.copy_from_slice(&butterfly(input.try_into().unwrap()));
    }
    let mut result = [T::default(); 16];
    for x in 0..4 {
        let column = butterfly(std::array::from_fn(|y| intermediate[4 * y + x]));
        for y in 0..4 {
            result[4 * y + x] = column[y];
        }
    }
    result
}

// Each pass has maximum absolute row sum 6: 8-bit residuals yield at most 255 * 6 * 6.
fn transform([a, b, c, d]: [i16; 4]) -> [i16; 4] {
    [a + d + b + c, 2 * (a - d) + b - c, a + d - b - c, a - d - 2 * (b - c)]
}

fn inverse([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    let even_sum = a + c;
    let even_diff = a - c;
    let odd_sum = b + (d >> 1);
    let odd_diff = (b >> 1) - d;
    [even_sum + odd_sum, even_diff + odd_diff, even_diff - odd_diff, even_sum - odd_sum]
}

fn hadamard4([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    [a + b + c + d, a + b - c - d, a - b - c + d, a - b + c - d]
}

fn hadamard2x2([a, b, c, d]: [i32; 4]) -> [i32; 4] {
    [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d]
}

pub(super) fn encode_luma(
    source: &[[u8; 16]; 16],
    prediction: &mut [[u8; 16]; 16],
    q: &Quantizer,
    dc: &mut [i16; 16],
    ac: &mut [[i16; 16]; 16],
) {
    encode_blocks(source, prediction, q, ac, &LUMA_BLOCK_RASTER, |block_dc| {
        let levels = separable4(block_dc, hadamard4).map(|v| q.dc((v + 1) >> 1));
        *dc = SCAN.map(|i| levels[i] as i16);
        separable4(levels, hadamard4).map(|v| (v * q.inverse_scale[0] + 2) >> 2)
    });
}

pub(super) fn encode_chroma(
    source: &[[u8; 8]; 8],
    prediction: &mut [[u8; 8]; 8],
    q: &Quantizer,
    dc: &mut [i16; 4],
    ac: &mut [[i16; 16]; 4],
) {
    encode_blocks(source, prediction, q, ac, &CHROMA_BLOCK_RASTER, |block_dc| {
        let levels = hadamard2x2(block_dc).map(|v| q.dc(v));
        *dc = levels.map(|v| v as i16);
        hadamard2x2(levels).map(|v| (v * q.inverse_scale[0]) >> 1)
    });
}

#[inline]
fn inverse_last([a, b, c, d]: [i32; 4]) -> i32 {
    (a + c) - (b + (d >> 1))
}

#[inline]
fn reconstruct(pixel: &mut u8, value: i32) {
    *pixel = (i32::from(*pixel) + ((value + 32) >> 6)).clamp(0, 255) as u8;
}

fn encode_blocks<const N: usize, const COUNT: usize>(
    source: &[[u8; N]; N],
    prediction: &mut [[u8; N]; N],
    q: &Quantizer,
    ac: &mut [[i16; 16]; COUNT],
    block_order: &[usize; COUNT],
    code_dc: impl FnOnce([i32; COUNT]) -> [i32; COUNT],
) {
    let mut block_dc = [0; COUNT];
    for (index, &raster) in block_order.iter().enumerate() {
        let x = 4 * (raster % (N / 4));
        let y = 4 * (raster / (N / 4));
        let residual = std::array::from_fn(|i| i16::from(source[y + i / 4][x + i % 4]) - i16::from(prediction[y + i / 4][x + i % 4]));
        // A constant residual contributes only to the shared plane DC transform.
        if residual.iter().fold(0, |diff, &v| diff | (v ^ residual[0])) == 0 {
            block_dc[raster] = i32::from(16 * residual[0]);
            ac[index] = [0; 16];
            continue;
        }
        let coeff = separable4(residual, transform);
        block_dc[raster] = i32::from(coeff[0]);
        ac[index] = q.ac(coeff);
    }

    let dc = code_dc(block_dc);
    for (index, &raster) in block_order.iter().enumerate() {
        let x = 4 * (raster % (N / 4));
        let y = 4 * (raster / (N / 4));
        // Later macroblocks only read the bottom row and the right column.
        if x + 4 != N && y + 4 != N {
            continue;
        }
        let dc_value = dc[raster];
        let nonzero_ac = ac[index].iter().copied().fold(0, |acc, c| acc | c) != 0;
        if !nonzero_ac && (dc_value + 32) >> 6 == 0 {
            continue;
        }
        let block = || {
            let mut block: [[i32; 4]; 4] = std::array::from_fn(|r| {
                std::array::from_fn(|c| {
                    let i = r * 4 + c;
                    i32::from(ac[index][UNSCAN[i]]) * q.inverse_scale[i]
                })
            });
            block[0][0] = dc_value;
            block
        };
        // Preserve the horizontal-then-vertical rounding order. Only the
        // rightmost sample of each row feeds the right edge.
        if y + 4 != N {
            let right = if nonzero_ac {
                inverse(block().map(inverse_last))
            } else {
                [dc_value; 4]
            };
            for i in 0..4 {
                reconstruct(&mut prediction[y + i][N - 1], right[i]);
            }
        } else {
            // With zero AC every horizontal inverse has row 0 equal to
            // the shared DC value and all other rows equal to zero.
            let rows = if nonzero_ac {
                block().map(inverse)
            } else {
                [[dc_value; 4], [0; 4], [0; 4], [0; 4]]
            };
            for i in 0..4 {
                reconstruct(&mut prediction[N - 1][x + i], inverse_last(rows.map(|row| row[i])));
            }
            if x + 4 == N {
                let right = inverse(rows.map(|row| row[3]));
                // The bottom-right sample was already written above.
                for i in 0..3 {
                    reconstruct(&mut prediction[y + i][N - 1], right[i]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_prediction_clears_all_coefficients_from_previous_block() {
        let source = std::array::from_fn(|y| std::array::from_fn(|x| ((x + 9 * y) * 13) as u8));
        let mut prediction = source;
        let mut ac = [[29; 16]; 16];
        let mut dc = [17; 16];
        encode_luma(&source, &mut prediction, &Quantizer::new(0), &mut dc, &mut ac);
        assert_eq!(ac, [[0; 16]; 16]);
        assert_eq!(dc, [0; 16]);
        assert_eq!(prediction, source);
    }

    #[test]
    fn large_signed_residual_preserves_scan_order_and_quantization() {
        let signs = [1, 1, -1, -1];
        let mut residual = std::array::from_fn(|i| signs[i / 4] * signs[i % 4] * 255);
        residual[6] = 241;
        let coeff = separable4(residual, transform);
        // Golden levels from the original 32-bit forward transform and scalar quantizer.
        for (qp, expected) in [
            (
                0,
                [
                    0, -122, 122, -198, 1389, -198, 244, -122, 122, -244, -331, 198, -331, -244, 244, -154,
                ],
            ),
            (23, [0, -8, 8, -14, 96, -14, 17, -8, 8, -17, -23, 14, -23, -17, 17, -10]),
            (51, [0, 0, 0, 0, 4, 0, 1, 0, 0, -1, -1, 0, -1, -1, 1, 0]),
        ] {
            assert_eq!(Quantizer::new(qp).ac(coeff), expected);
        }
    }

    #[test]
    fn reconstructed_edges_match_full_inverse() {
        let source = std::array::from_fn(|y| std::array::from_fn(|x| (x * 37 + y * 67 + x * y * 19) as u8));
        let input = std::array::from_fn(|y| std::array::from_fn(|x| (x * 11 + y * 29) as u8));
        for qp in [0, 23, 36, 51] {
            let q = Quantizer::new(qp);
            let mut prediction = input;
            let mut ac = [[0; 16]; 16];
            let mut dc = [0; 16];
            encode_luma(&source, &mut prediction, &q, &mut dc, &mut ac);
            let levels = std::array::from_fn(|i| i32::from(dc[UNSCAN[i]]));
            let dc = separable4(levels, hadamard4).map(|v| (v * q.inverse_scale[0] + 2) >> 2);
            for (index, &raster) in LUMA_BLOCK_RASTER.iter().enumerate() {
                let mut block = std::array::from_fn(|i| i32::from(ac[index][UNSCAN[i]]) * q.inverse_scale[i]);
                block[0] = dc[raster];
                for (i, value) in separable4(block, inverse).into_iter().enumerate() {
                    let x = 4 * (raster % 4) + i % 4;
                    let y = 4 * (raster / 4) + i / 4;
                    if x == 15 || y == 15 {
                        let expected = (i32::from(input[y][x]) + ((value + 32) >> 6)).clamp(0, 255) as u8;
                        assert_eq!(prediction[y][x], expected, "QP {qp}, ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn zero_ac_reconstruction_includes_dc_shared_with_adjacent_blocks() {
        let source = std::array::from_fn(|y| {
            std::array::from_fn(|x| match (y / 4, x / 4) {
                (0, 0) => 110 + u8::from(x == 2 && y == 1),
                (0, 1) => 128,
                (1, 0) => 141,
                _ => 125,
            })
        });
        // Scalar encoder reference values. The upper right block has zero input
        // residual, but at QP 23 and 36 the shared DC transform changes its reconstruction.
        for (qp, expected_dc, pixels) in [
            (0, [-25, -6, -89, -108], [110, 128, 141, 125]),
            (23, [-2, 0, -6, -7], [111, 127, 140, 125]),
            (36, [0, 0, -1, -2], [113, 133, 143, 123]),
            (51, [0; 4], [128; 4]),
        ] {
            let mut prediction = [[128; 8]; 8];
            let mut ac = [[29; 16]; 4];
            let mut dc = [17; 4];
            encode_chroma(&source, &mut prediction, &Quantizer::new(qp), &mut dc, &mut ac);
            assert_eq!(dc, expected_dc);
            assert_eq!(ac, [[0; 16]; 4]);
            let expected: [[u8; 8]; 8] = std::array::from_fn(|y| std::array::from_fn(|x| pixels[(y / 4) * 2 + x / 4]));
            assert_eq!(prediction[7], expected[7]);
            for row in 0..8 {
                assert_eq!(prediction[row][7], expected[row][7]);
            }
        }
    }
}
