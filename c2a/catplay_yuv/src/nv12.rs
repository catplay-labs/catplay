use crate::{Yuv420Buffer, Yuv420Layout, YuvShadowBufferError};

/// Linear, single-buffer NV12: Y followed by interleaved U/V, with equal pitch.
/// Unlike I420 plane alignment, the UV offset is exactly `stride * height`.
#[derive(Clone, Copy, Debug)]
pub struct Nv12Layout {
    width: usize,
    height: usize,
    stride: usize,
    y_len: usize,
    storage_len: usize,
}

impl Nv12Layout {
    pub fn new(width: usize, height: usize, stride: usize) -> Result<Self, YuvShadowBufferError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) || stride < width {
            return Err(YuvShadowBufferError::InvalidNv12Layout);
        }
        let y_len = stride
            .checked_mul(height)
            .ok_or(YuvShadowBufferError::InvalidNv12Layout)?;
        let storage_len = y_len
            .checked_add(y_len / 2)
            .ok_or(YuvShadowBufferError::InvalidNv12Layout)?;
        Ok(Self {
            width,
            height,
            stride,
            y_len,
            storage_len,
        })
    }

    pub fn dimensions(self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn storage_len(self) -> usize {
        self.storage_len
    }

    pub fn planes(self, data: &[u8]) -> Result<[&[u8]; 2], YuvShadowBufferError> {
        let data = data
            .get(..self.storage_len)
            .ok_or(YuvShadowBufferError::BufferToSmall)?;
        let (y, uv) = data.split_at(self.y_len);
        Ok([y, uv])
    }

    fn planes_mut(self, data: &mut [u8]) -> Result<[&mut [u8]; 2], YuvShadowBufferError> {
        let data = data
            .get_mut(..self.storage_len)
            .ok_or(YuvShadowBufferError::BufferToSmall)?;
        let (y, uv) = data.split_at_mut(self.y_len);
        Ok([y, uv])
    }

    fn check_dimensions(self, width: usize, height: usize) -> Result<(), YuvShadowBufferError> {
        if (self.width, self.height) != (width, height) {
            return Err(YuvShadowBufferError::DimensionMismatch);
        }
        Ok(())
    }

    /// Copy active pixels only; preserve destination row padding and trailing storage.
    pub fn copy_from_nv12(self, dst: &mut [u8], source: Self, src: &[u8]) -> Result<(), YuvShadowBufferError> {
        self.check_dimensions(source.width, source.height)?;
        let src = source.planes(src)?;
        let dst = self.planes_mut(dst)?;
        for (src, dst) in src.into_iter().zip(dst) {
            for (src, dst) in src
                .chunks_exact(source.stride)
                .zip(dst.chunks_exact_mut(self.stride))
            {
                dst[..self.width].copy_from_slice(&src[..self.width]);
            }
        }
        Ok(())
    }

    pub fn copy_from_i420(self, dst: &mut [u8], source: &Yuv420Buffer<'_>) -> Result<(), YuvShadowBufferError> {
        self.copy_from_i420_planes(dst, source.layout(), source.yuv_slices(), source.strides())
    }

    pub fn copy_from_i420_planes(
        self,
        dst: &mut [u8],
        layout: Yuv420Layout,
        planes: [&[u8]; 3],
        strides: [usize; 3],
    ) -> Result<(), YuvShadowBufferError> {
        self.check_dimensions(layout.width, layout.height)?;
        layout.validate_planes(planes, strides)?;
        let [y, u, v] = planes;
        let [ys, us, vs] = strides;
        let [dst_y, dst_uv] = self.planes_mut(dst)?;
        for row in 0..self.height {
            dst_y[row * self.stride..row * self.stride + self.width].copy_from_slice(&y[row * ys..row * ys + self.width]);
        }
        for row in 0..self.height / 2 {
            for col in 0..self.width / 2 {
                let offset = row * self.stride + col * 2;
                dst_uv[offset] = u[row * us + col];
                dst_uv[offset + 1] = v[row * vs + col];
            }
        }
        Ok(())
    }

    pub fn copy_to_i420(self, src: &[u8], dst: &mut Yuv420Buffer<'_>) -> Result<(), YuvShadowBufferError> {
        self.check_dimensions(dst.layout().width, dst.layout().height)?;
        let [y, uv] = self.planes(src)?;
        let [ys, us, vs] = dst.strides();
        let [dst_y, dst_u, dst_v] = dst.yuv_slices_mut();
        for row in 0..self.height {
            dst_y[row * ys..row * ys + self.width].copy_from_slice(&y[row * self.stride..row * self.stride + self.width]);
        }
        for row in 0..self.height / 2 {
            for col in 0..self.width / 2 {
                let offset = row * self.stride + col * 2;
                dst_u[row * us + col] = uv[offset];
                dst_v[row * vs + col] = uv[offset + 1];
            }
        }
        Ok(())
    }
}
