use super::{
    cabac::{Cabac, EncodedSlice},
    types::Macroblock,
};

// H.264 numbers 4x4 blocks inside each 8x8 quadrant before the next quadrant.
const LUMA_RASTER: [usize; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];

#[derive(Clone, Copy, Default)]
struct Flags {
    luma_dc: bool,
    chroma_dc: [bool; 2],
    luma_ac: u16,
    chroma_ac: [u16; 2],
    chroma_mode: u8,
}

impl Flags {
    // At an unavailable neighbor, an intra MB infers coded_block_flag = 1.
    // The unavailable chroma prediction mode contributes zero to its context.
    const UNAVAILABLE: Self = Self {
        luma_dc: true,
        chroma_dc: [true; 2],
        luma_ac: u16::MAX,
        chroma_ac: [u16::MAX; 2],
        chroma_mode: 0,
    };

    fn from_mb(mb: &Macroblock) -> Self {
        if mb.exact {
            return Self {
                chroma_mode: mb.chroma_mode,
                ..Self::default()
            };
        }
        // Avoid byte-wise libc comparisons while keeping this reduction vectorizable.
        fn nonzero(coeffs: &[i16]) -> bool {
            coeffs.iter().copied().fold(0, |acc, c| acc | c) != 0
        }
        let mut flags = Self {
            luma_dc: nonzero(&mb.luma_dc),
            chroma_dc: [nonzero(&mb.chroma_dc[0]), nonzero(&mb.chroma_dc[1])],
            luma_ac: 0,
            chroma_ac: [0; 2],
            chroma_mode: mb.chroma_mode,
        };
        for (c, raster) in mb.luma_ac.iter().zip(LUMA_RASTER) {
            flags.luma_ac |= u16::from(nonzero(&c[1..])) << raster;
        }
        for (mask, blocks) in flags.chroma_ac.iter_mut().zip(&mb.chroma_ac) {
            for (raster, c) in blocks.iter().enumerate() {
                *mask |= u16::from(nonzero(&c[1..])) << raster;
            }
        }
        flags
    }
}

struct BlockContexts {
    coded: usize,
    significant: usize,
    last: usize,
    level: usize,
}

const LUMA_DC: BlockContexts = BlockContexts {
    coded: 85,
    significant: 105,
    last: 166,
    level: 227,
};
const LUMA_AC: BlockContexts = BlockContexts {
    coded: 89,
    significant: 120,
    last: 181,
    level: 237,
};
const CHROMA_DC: BlockContexts = BlockContexts {
    coded: 97,
    significant: 149,
    last: 210,
    level: 257,
};
const CHROMA_AC: BlockContexts = BlockContexts {
    coded: 101,
    significant: 152,
    last: 213,
    level: 266,
};

fn write_block(cabac: &mut Cabac, ctx: &BlockContexts, neighbors: usize, coded: bool, coeffs: &[i16]) {
    cabac.decision(ctx.coded + neighbors, coded);
    if !coded {
        return;
    }
    let last = coeffs.iter().rposition(|&v| v != 0).unwrap();
    // The very last scan position is significant by inference if reached.
    for (i, &coeff) in coeffs[..(last + 1).min(coeffs.len() - 1)]
        .iter()
        .enumerate()
    {
        cabac.decision(ctx.significant + i, coeff != 0);
        if coeff != 0 {
            cabac.decision(ctx.last + i, i == last);
        }
    }

    let mut ones: usize = 0;
    let mut larger: usize = 0;
    for &coeff in coeffs[..=last].iter().rev().filter(|&&c| c != 0) {
        let magnitude = coeff.unsigned_abs();
        let greater_one_ctx = if larger == 0 { 1 + ones.min(3) } else { 0 };
        cabac.decision(ctx.level + greater_one_ctx, magnitude > 1);
        if magnitude > 1 {
            let suffix_ctx = ctx.level + 5 + larger.min(4);
            for _ in 2..magnitude.min(15) {
                cabac.decision(suffix_ctx, true);
            }
            if magnitude < 15 {
                cabac.decision(suffix_ctx, false);
            } else {
                cabac.exp_golomb_bypass(magnitude - 15);
            }
            larger += 1;
        } else {
            ones += 1;
        }
        cabac.bypass(coeff < 0);
    }
}

// Read the neighboring coded flags in raster order within/across macroblocks.
fn ac_neighbors(current: u16, left: u16, top: u16, raster: usize, side: usize) -> usize {
    let a = if raster % side == 0 {
        left >> (raster + side - 1)
    } else {
        current >> (raster - 1)
    };
    let b = if raster < side {
        top >> (raster + side * (side - 1))
    } else {
        current >> (raster - side)
    };
    usize::from((a & 1) + 2 * (b & 1))
}

// E-80 for the signalled VUI and 8-bit 4:2:0: (128 + RawMbBits) / 1.
pub(super) const MAX_MB_BITS: usize = 3200;

#[derive(Debug)]
pub(super) struct MacroblockLimit {
    pub index: usize,
    pub bits: usize,
}

pub(super) struct SliceWriter {
    cabac: Cabac,
    above: Vec<Flags>,
    left: Flags,
    index: usize,
    column: usize,
}

impl SliceWriter {
    pub(super) fn new(mb_width: usize, qp: u8, header: Vec<u8>) -> Self {
        Self {
            cabac: Cabac::new(qp, header),
            above: vec![Flags::UNAVAILABLE; mb_width],
            left: Flags::UNAVAILABLE,
            index: 0,
            column: 0,
        }
    }

    pub(super) fn write(&mut self, mb: &Macroblock) -> Result<(), MacroblockLimit> {
        let cabac = &mut self.cabac;
        let mb_width = self.above.len();
        let index = self.index;
        let x = self.column;
        let left = if x == 0 { Flags::UNAVAILABLE } else { self.left };
        if index != 0 {
            cabac.terminate_zero(); // end_of_slice_flag for the preceding MB
        }
        // E-80 counts read_bits(1) during macroblock_layer(), excluding the
        // preceding end_of_slice_flag and CABAC initialization.
        let before = cabac.decoder_reads();
        let top = self.above[x];
        let flags = Flags::from_mb(mb);
        let any_chroma_ac = flags.chroma_ac != [0; 2];
        let any_chroma = any_chroma_ac || flags.chroma_dc != [false; 2];

        cabac.decision(3 + usize::from(x != 0) + usize::from(index >= mb_width), true);
        cabac.terminate_zero(); // I16x16, excluding I_PCM
        cabac.decision(6, flags.luma_ac != 0);
        cabac.decision(7, any_chroma);
        if any_chroma {
            cabac.decision(8, any_chroma_ac);
        }
        cabac.decision(9, mb.luma_mode & 2 != 0);
        cabac.decision(10, mb.luma_mode & 1 != 0);

        let chroma_context = 64 + usize::from(left.chroma_mode != 0) + usize::from(top.chroma_mode != 0);
        cabac.decision(chroma_context, mb.chroma_mode != 0);
        if mb.chroma_mode > 0 {
            cabac.decision(67, mb.chroma_mode > 1);
            if mb.chroma_mode > 1 {
                cabac.decision(67, mb.chroma_mode > 2);
            }
        }
        cabac.decision(60, false); // mb_qp_delta is zero throughout the slice

        write_block(
            cabac,
            &LUMA_DC,
            usize::from(left.luma_dc) + 2 * usize::from(top.luma_dc),
            flags.luma_dc,
            &mb.luma_dc,
        );
        if flags.luma_ac != 0 {
            for (coeffs, raster) in mb.luma_ac.iter().zip(LUMA_RASTER) {
                let neighbors = ac_neighbors(flags.luma_ac, left.luma_ac, top.luma_ac, raster, 4);
                write_block(cabac, &LUMA_AC, neighbors, flags.luma_ac & (1 << raster) != 0, &coeffs[1..]);
            }
        }
        if any_chroma {
            for (plane, coeffs) in mb.chroma_dc.iter().enumerate() {
                let neighbors = usize::from(left.chroma_dc[plane]) + 2 * usize::from(top.chroma_dc[plane]);
                write_block(cabac, &CHROMA_DC, neighbors, flags.chroma_dc[plane], coeffs);
            }
        }
        if any_chroma_ac {
            for (plane, blocks) in mb.chroma_ac.iter().enumerate() {
                let mask = flags.chroma_ac[plane];
                for (raster, coeffs) in blocks.iter().enumerate() {
                    let neighbors = ac_neighbors(mask, left.chroma_ac[plane], top.chroma_ac[plane], raster, 2);
                    write_block(cabac, &CHROMA_AC, neighbors, mask & (1 << raster) != 0, &coeffs[1..]);
                }
            }
        }
        let bits = cabac.decoder_reads() - before;
        if bits > MAX_MB_BITS {
            return Err(MacroblockLimit { index, bits });
        }
        self.left = flags;
        self.above[x] = flags;
        self.index += 1;
        self.column = if x + 1 == mb_width { 0 } else { x + 1 };
        Ok(())
    }

    pub(super) fn finish(self) -> EncodedSlice {
        self.cabac.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_slice(mbs: &[Macroblock], mb_width: usize, qp: u8, header: Vec<u8>) -> Result<EncodedSlice, MacroblockLimit> {
        let mut writer = SliceWriter::new(mb_width, qp, header);
        for mb in mbs {
            writer.write(mb)?;
        }
        Ok(writer.finish())
    }

    // libx264 QP 23, 8-bit 4:2:0, Y/U/V=128, partitions=none, ipratio=1.
    // The second row chooses vertical luma prediction. These vectors include
    // slice termination and exercise first, left, top and interior MB contexts.
    #[test]
    fn flat_slices_match_x264() {
        let header = [0x88, 0x84, 0xff];
        let dc = Macroblock {
            luma_mode: 2,
            ..Macroblock::default()
        };
        assert_eq!(
            encode_slice(std::slice::from_ref(&dc), 1, 23, header.to_vec())
                .unwrap()
                .rbsp,
            [0x88, 0x84, 0xff, 0xfe, 0xda, 0xcf, 0x81]
        );

        let vertical = Macroblock::default();
        let mbs = [dc.clone(), dc, vertical.clone(), vertical];
        assert_eq!(
            encode_slice(&mbs, 2, 23, header.to_vec()).unwrap().rbsp,
            [0x88, 0x84, 0xff, 0xfe, 0xda, 0xce, 0x1c, 0x8a, 0xa7, 0x23, 0xc1]
        );
    }

    // Quantized coefficients traced from x264 on a 16x16 frame containing a
    // luma step in X, flat U and a chroma step in Y in V. Magnitudes
    // 17, 27 and 71 exercise the bypass-coded level suffix.
    #[test]
    fn sparse_chroma_and_luma_match_x264() {
        let mut mb = Macroblock {
            luma_mode: 2,
            ..Macroblock::default()
        };
        mb.luma_ac[0][1] = 27;
        mb.luma_ac[0][6] = -9;
        mb.chroma_dc[0][0] = 71;
        mb.chroma_ac[1][3][2] = 17;
        mb.chroma_ac[1][3][9] = -6;
        // DC slots in AC arrays are reserved and must not affect coded flags.
        mb.luma_ac[1][0] = i16::MIN;
        mb.chroma_ac[0][0][0] = i16::MAX;
        assert_eq!(
            encode_slice(&[mb], 1, 23, vec![0x88, 0x84, 0xff])
                .unwrap()
                .rbsp,
            [
                0x88, 0x84, 0xff, 0xfa, 0xa7, 0x01, 0x71, 0xff, 0xea, 0xd3, 0x40, 0x05, 0x60, 0x62, 0x53, 0xa5, 0xbb, 0x85, 0x62, 0xef,
                0xc6, 0x44, 0x14, 0xc1,
            ]
        );
    }
}
