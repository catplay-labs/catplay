//! RGBA8 to planar I420, BT.601 limited range. Alpha is ignored.
//! Validate the minimal footprint before writing any plane. Odd edges
//! repeat the last pixel or row when averaging each 2x2 chroma sample.
#[cfg(all(target_arch = "arm", target_feature = "v5te", not(target_feature = "neon")))]
mod dsp;
#[cfg(all(target_arch = "arm", target_feature = "neon"))]
mod neon;
#[cfg(not(all(target_arch = "arm", target_feature = "neon")))]
mod packed;
mod scalar;
#[cfg(target_arch = "x86_64")]
mod x86;

pub(super) fn convert(src: &[u8], stride: usize, dst: I420Mut<'_>) -> Result<(), ConversionError> {
    #[cfg(all(target_arch = "arm", target_feature = "neon"))]
    use neon as backend;
    #[cfg(not(any(target_arch = "x86_64", all(target_arch = "arm", target_feature = "neon"))))]
    use packed as backend;
    #[cfg(target_arch = "x86_64")]
    use x86 as backend;

    backend::convert(src, stride, dst)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConversionError {
    InvalidStride,
    SizeOverflow,
    BufferTooSmall,
}

/// Private view; passing offset slices allows an aligned chroma ROI without
/// copying. Padding and storage after the visible footprint are left intact.
pub(super) struct I420Mut<'a> {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) y: &'a mut [u8],
    pub(super) y_stride: usize,
    pub(super) u: &'a mut [u8],
    pub(super) u_stride: usize,
    pub(super) v: &'a mut [u8],
    pub(super) v_stride: usize,
}

fn footprint(width: usize, height: usize, stride: usize) -> Result<usize, ConversionError> {
    if stride < width {
        return Err(ConversionError::InvalidStride);
    }
    stride
        .checked_mul(height - 1)
        .and_then(|offset| offset.checked_add(width))
        .ok_or(ConversionError::SizeOverflow)
}

fn convert_pairs(
    src: &[u8],
    stride: usize,
    dst: I420Mut<'_>,
    pair: impl Fn(&[u8], &[u8], &mut [u8], &mut [u8], &mut [u8], &mut [u8]),
) -> Result<(), ConversionError> {
    convert_rows(src, src, stride, dst, pair)
}

// Process pairs in bytes or aligned u32 pixels. Keep the original byte view
// for footprint validation and the scalar odd row. Stride is in bytes.
fn convert_rows<T>(
    bytes: &[u8],
    src: &[T],
    stride: usize,
    dst: I420Mut<'_>,
    pair: impl Fn(&[T], &[T], &mut [u8], &mut [u8], &mut [u8], &mut [u8]),
) -> Result<(), ConversionError> {
    let I420Mut {
        width,
        height,
        y,
        y_stride,
        u,
        u_stride,
        v,
        v_stride,
    } = dst;
    if width == 0 || height == 0 {
        return Ok(());
    }
    let rgba_width = width.checked_mul(4).ok_or(ConversionError::SizeOverflow)?;
    let cw = width.div_ceil(2);
    let ch = height.div_ceil(2);
    let src_len = footprint(rgba_width, height, stride)?;
    let y_len = footprint(width, height, y_stride)?;
    let u_len = footprint(cw, ch, u_stride)?;
    let v_len = footprint(cw, ch, v_stride)?;
    if bytes.len() < src_len || y.len() < y_len || u.len() < u_len || v.len() < v_len {
        return Err(ConversionError::BufferTooSmall);
    }

    let step = stride / size_of::<T>();
    let span = rgba_width / size_of::<T>();
    for i in 0..height / 2 {
        let (top, bottom) = src[2 * i * step..].split_at(step);
        let (y0, y1) = y[2 * i * y_stride..].split_at_mut(y_stride);
        pair(
            &top[..span],
            &bottom[..span],
            &mut y0[..width],
            &mut y1[..width],
            &mut u[i * u_stride..][..cw],
            &mut v[i * v_stride..][..cw],
        );
    }
    if height % 2 != 0 {
        let last = height - 1;
        let row = &bytes[last * stride..][..rgba_width];
        scalar::y_row(row, &mut y[last * y_stride..][..width]);
        scalar::uv_row(
            row,
            row,
            &mut u[(last / 2) * u_stride..][..cw],
            &mut v[(last / 2) * v_stride..][..cw],
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
