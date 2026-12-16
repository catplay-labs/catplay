//! Quantized coefficients passed from intra analysis to the I-slice writer.

#[derive(Clone, Debug, Default)]
pub(super) struct Macroblock {
    /// H.264 Intra16x16 prediction mode: vertical, horizontal, DC, plane.
    pub luma_mode: u8,
    /// H.264 chroma mode: DC, horizontal, vertical, plane.
    pub chroma_mode: u8,
    /// Exact prediction in all three planes guarantees zero coefficients.
    pub exact: bool,
    /// Luma DC after the additional Hadamard, in frame zigzag scan order.
    pub luma_dc: [i16; 16],
    /// Luma AC in H.264 4x4 block order; scan position zero is unused/zero.
    pub luma_ac: [[i16; 16]; 16],
    /// U/V DC, in 2x2 frame scan order.
    pub chroma_dc: [[i16; 4]; 2],
    /// U/V AC in raster block order; scan position zero is unused/zero.
    pub chroma_ac: [[[i16; 16]; 4]; 2],
}
