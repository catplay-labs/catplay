use crate::{Nv12Layout, Yuv420Layout, YuvShadowBuffer, YuvShadowBufferError};

#[derive(Clone, Copy, Debug)]
pub enum RgbFormat {
    /// Bytes in R, G, B order.
    Rgb24,
    /// Bytes in R, G, B, A order; alpha is ignored by YUV conversion.
    Rgba32,
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("encoder frames require positive, even, representable dimensions")]
    InvalidDimensions,
    #[error("invalid RGB row stride")]
    InvalidRgbStride,
    #[error("short RGB frame")]
    ShortRgbFrame,
    #[error(transparent)]
    Yuv(#[from] YuvShadowBufferError),
}

#[derive(Clone, Copy)]
enum Data<'a> {
    I420 {
        layout: Yuv420Layout,
        planes: [&'a [u8]; 3],
        strides: [usize; 3],
    },
    Nv12 {
        layout: Nv12Layout,
        bytes: &'a [u8],
    },
    Rgb {
        bytes: &'a [u8],
        stride: usize,
        format: RgbFormat,
    },
}

/// Validated, read-only view. Strides are in bytes; no ownership or DMA lifetime
/// is transferred. RGB/I420 slices need only cover active pixels in the final row.
#[derive(Clone, Copy)]
pub struct Frame<'a> {
    width: usize,
    height: usize,
    data: Data<'a>,
}

impl<'a> Frame<'a> {
    fn geometry(width: usize, height: usize) -> Result<(), FrameError> {
        if width == 0
            || height == 0
            || !width.is_multiple_of(2)
            || !height.is_multiple_of(2)
            || width > i32::MAX as usize / 4
            || height > i32::MAX as usize
            || width
                .checked_mul(height)
                .and_then(|size| size.checked_mul(4))
                .is_none()
        {
            return Err(FrameError::InvalidDimensions);
        }
        Ok(())
    }

    pub fn i420(width: usize, height: usize, planes: [&'a [u8]; 3], strides: [usize; 3]) -> Result<Self, FrameError> {
        Self::geometry(width, height)?;
        let layout = Yuv420Layout::i420(width, height);
        layout.validate_planes(planes, strides)?;
        Ok(Self {
            width,
            height,
            data: Data::I420 { layout, planes, strides },
        })
    }

    pub fn nv12(layout: Nv12Layout, bytes: &'a [u8]) -> Result<Self, FrameError> {
        let (width, height) = layout.dimensions();
        Self::geometry(width, height)?;
        layout.planes(bytes)?;
        Ok(Self {
            width,
            height,
            data: Data::Nv12 { layout, bytes },
        })
    }

    pub fn rgb(width: usize, height: usize, stride: usize, format: RgbFormat, bytes: &'a [u8]) -> Result<Self, FrameError> {
        Self::geometry(width, height)?;
        let channels = match format {
            RgbFormat::Rgb24 => 3,
            RgbFormat::Rgba32 => 4,
        };
        let row = width * channels;
        if stride < row {
            return Err(FrameError::InvalidRgbStride);
        }
        let required = (height - 1)
            .checked_mul(stride)
            .and_then(|offset| offset.checked_add(row))
            .ok_or(FrameError::InvalidRgbStride)?;
        if bytes.len() < required {
            return Err(FrameError::ShortRgbFrame);
        }
        Ok(Self {
            width,
            height,
            data: Data::Rgb { bytes, stride, format },
        })
    }

    pub fn dimensions(self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Direct planes for backends requiring packed I420; otherwise conversion is needed.
    pub fn packed_i420(self) -> Option<[&'a [u8]; 3]> {
        if let Data::I420 { layout, planes, strides } = self.data
            && strides == [self.width, self.width / 2, self.width / 2]
        {
            return Some([&planes[0][..layout.y_len], &planes[1][..layout.uv_len], &planes[2][..layout.uv_len]]);
        }
        None
    }

    /// Read RGBA32 directly at its original stride. Scratch is used for
    /// RGB24 expansion and for realigning rows on MIPS and RV32.
    pub fn copy_to_i420(self, dst: &mut YuvShadowBuffer, rgba_scratch: &mut Vec<u8>) -> Result<(), FrameError> {
        if (dst.layout().width, dst.layout().height) != self.dimensions() {
            return Err(YuvShadowBufferError::DimensionMismatch.into());
        }
        match self.data {
            Data::I420 { planes, strides, .. } => {
                for (index, (src, dst)) in planes.into_iter().zip(dst.yuv_slices_mut()).enumerate() {
                    let width = if index == 0 { self.width } else { self.width / 2 };
                    for (row, dst) in dst.chunks_exact_mut(width).enumerate() {
                        dst.copy_from_slice(&src[row * strides[index]..row * strides[index] + width]);
                    }
                }
            }
            Data::Nv12 { layout, bytes } => layout.copy_to_i420(bytes, &mut dst.as_mut_buffer())?,
            Data::Rgb { bytes, stride, format } => {
                // On MIPS and RV32, repacking misaligned RGBA is faster than
                // the byte fallback. The UI supplies aligned, full-width rows.
                if matches!(format, RgbFormat::Rgba32)
                    && (!cfg!(any(target_arch = "mips", target_arch = "riscv32"))
                        || (stride.is_multiple_of(4) && bytes.as_ptr().cast::<u32>().is_aligned()))
                {
                    dst.as_mut_buffer().update_strided(bytes, stride)?;
                    return Ok(());
                }
                let row = self.width * 4;
                rgba_scratch.resize(row * self.height, 0);
                for (src, dst) in bytes.chunks(stride).zip(rgba_scratch.chunks_exact_mut(row)) {
                    match format {
                        RgbFormat::Rgba32 => dst.copy_from_slice(&src[..row]),
                        RgbFormat::Rgb24 => {
                            for (rgb, rgba) in src
                                .as_chunks::<3>()
                                .0
                                .iter()
                                .zip(dst.as_chunks_mut::<4>().0)
                            {
                                rgba.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                            }
                        }
                    }
                }
                dst.update(rgba_scratch)?;
            }
        }
        Ok(())
    }

    /// Native YUV is copied directly. RGB uses I420 scratch via [Self::copy_to_i420].
    pub fn copy_to_nv12(
        self,
        dst_layout: Nv12Layout,
        dst: &mut [u8],
        yuv_scratch: &mut Option<YuvShadowBuffer>,
        rgba_scratch: &mut Vec<u8>,
    ) -> Result<(), FrameError> {
        if dst_layout.dimensions() != self.dimensions() {
            return Err(YuvShadowBufferError::DimensionMismatch.into());
        }
        match self.data {
            Data::I420 { layout, planes, strides } => dst_layout.copy_from_i420_planes(dst, layout, planes, strides)?,
            Data::Nv12 { layout, bytes } => dst_layout.copy_from_nv12(dst, layout, bytes)?,
            Data::Rgb { .. } => {
                dst_layout.planes(dst)?;
                if yuv_scratch
                    .as_ref()
                    .is_none_or(|frame| (frame.layout().width, frame.layout().height) != self.dimensions())
                {
                    *yuv_scratch = Some(YuvShadowBuffer::i420(self.width, self.height));
                }
                let shadow = yuv_scratch.as_mut().expect("initialized scratch");
                self.copy_to_i420(shadow, rgba_scratch)?;
                dst_layout.copy_from_i420(dst, &shadow.as_mut_buffer())?;
            }
        }
        Ok(())
    }
}
