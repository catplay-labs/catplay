/// Failures while configuring or encoding an intra frame.
#[derive(Debug, thiserror::Error)]
pub enum IntraError {
    #[error(transparent)]
    Frame(#[from] catplay_encoder::FrameError),
    #[error("invalid encoder configuration: {0}")]
    InvalidConfiguration(&'static str),
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("QP range must satisfy initial <= maximum <= 51, got {initial}..={maximum}")]
    InvalidQpRange { initial: u8, maximum: u8 },
    #[error("encoded frame is too large: {actual} bytes, limit {limit}")]
    EncodedFrameTooLarge { actual: usize, limit: usize },
    #[error("encoded VCL NAL is too large: {actual} bytes, VUI limit {limit}")]
    VuiPictureTooLarge { actual: usize, limit: usize },
    #[error("macroblock {index} requires {bits} CABAC bits, VUI limit {limit}")]
    VuiMacroblockTooLarge { index: usize, bits: usize, limit: usize },
    #[error("YUV conversion: {0}")]
    Yuv(#[from] catplay_yuv::YuvShadowBufferError),
}
