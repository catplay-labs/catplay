use crate::{Canvas, pixel_ops};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RasterError {
    #[error("invalid surface dimensions or stride")]
    InvalidLayout,
    #[error("surface size overflow")]
    SizeOverflow,
    #[error("pixel backing is shorter than its layout")]
    ShortBuffer,
}

/// Stride is measured in u32 pixels, including padding. Empty images are valid.
#[derive(Clone, Copy, Debug)]
pub struct RasterLayout {
    width: usize,
    height: usize,
    stride: usize,
    len: usize,
}

impl RasterLayout {
    /// Number of words required for the complete layout, including padding.
    pub fn pixel_count(self) -> usize {
        self.len
    }

    /// Row stride in u32 pixels.
    pub fn stride(self) -> usize {
        self.stride
    }

    pub fn new(width: i32, height: i32, stride: usize) -> Result<Self, RasterError> {
        if !(0..=65535).contains(&width) || !(0..=65535).contains(&height) || stride < width as usize {
            return Err(RasterError::InvalidLayout);
        }
        let len = stride
            .checked_mul(height as usize)
            .ok_or(RasterError::SizeOverflow)?;
        let bytes = len.checked_mul(4).ok_or(RasterError::SizeOverflow)?;
        if bytes > isize::MAX as usize {
            return Err(RasterError::SizeOverflow);
        }
        Ok(Self {
            width: width as usize,
            height: height as usize,
            stride,
            len,
        })
    }

    pub fn check_buffer(self, len: usize) -> Result<Self, RasterError> {
        if len < self.len { Err(RasterError::ShortBuffer) } else { Ok(self) }
    }
}

/// A validated, exclusive view of aligned pixels. Padding is visible in byte/word
/// accessors but is never painted by fill or blit. Safe borrows prohibit aliasing
/// a source with this destination; in-place overlapping blits are not supported.
pub struct RasterCanvas<'a> {
    pixels: &'a mut [u32],
    pub(crate) layout: RasterLayout,
}

impl<'a> RasterCanvas<'a> {
    pub fn new(pixels: &'a mut [u32], width: i32, height: i32, stride: usize) -> Result<Self, RasterError> {
        let layout = RasterLayout::new(width, height, stride)?.check_buffer(pixels.len())?;
        Ok(Self {
            pixels: &mut pixels[..layout.len],
            layout,
        })
    }

    pub fn into_rgba(self) -> &'a mut [u8] {
        // u32 storage is initialized; all u32 bit patterns and their bytes are valid.
        unsafe { core::slice::from_raw_parts_mut(self.pixels.as_mut_ptr().cast(), self.pixels.len() * 4) }
    }

    pub fn into_rgba_u32(self) -> &'a mut [u32] {
        self.pixels
    }

    pub fn into_pixel_mut(self, x: usize, y: usize) -> Option<&'a mut u32> {
        if x >= self.layout.width || y >= self.layout.height {
            return None;
        }
        self.pixels.get_mut(y * self.layout.stride + x)
    }

    pub fn set_pixel_at(self, x: usize, y: usize, pixel: u32) {
        if let Some(dst) = self.into_pixel_mut(x, y) {
            *dst = pixel;
        }
    }

    /// Copy from a raw source without forming a reference to its backing.
    ///
    /// # Safety
    /// `src` must be aligned, initialized and valid for `layout.pixel_count()`
    /// u32 words, and disjoint from this destination for the duration of the copy.
    /// External changes to discardable storage must be handled by the caller.
    pub unsafe fn copy_from_raw(
        &mut self,
        src: *const u32,
        layout: RasterLayout,
        src_x: u32,
        src_y: u32,
        dst_x: u32,
        dst_y: u32,
        w: u32,
        h: u32,
    ) {
        let (sx, sy, dx, dy) = (src_x as usize, src_y as usize, dst_x as usize, dst_y as usize);
        if dx >= self.layout.width || dy >= self.layout.height {
            return;
        }
        let width = (w as usize).min(self.layout.width - dx);
        let height = (h as usize).min(self.layout.height - dy);
        if width == 0 || height == 0 {
            return;
        }
        let copy_width = width.min(layout.width.saturating_sub(sx));
        let copy_height = height.min(layout.height.saturating_sub(sy));
        if copy_width == width && copy_height == height {
            // Bounds were checked once above. Repeating slice bounds checks and
            // clearing a zero-length suffix on every row costs measurable time
            // for small padded rectangles.
            for row in 0..height {
                unsafe {
                    pixel_ops::copy_pixels(
                        src.add((sy + row) * layout.stride + sx),
                        self.pixels
                            .as_mut_ptr()
                            .add((dy + row) * self.layout.stride + dx),
                        width,
                    );
                }
            }
            return;
        }
        for row in 0..height {
            let start = (dy + row) * self.layout.stride + dx;
            let dst = &mut self.pixels[start..start + width];
            if row < copy_height && copy_width > 0 {
                unsafe {
                    pixel_ops::copy_pixels(src.add((sy + row) * layout.stride + sx), dst.as_mut_ptr(), copy_width);
                }
                pixel_ops::fill_pixels(&mut dst[copy_width..], 0);
            } else {
                pixel_ops::fill_pixels(dst, 0);
            }
        }
    }
}

impl Canvas for RasterCanvas<'_> {
    fn width(&self) -> i32 {
        self.layout.width as i32
    }
    fn height(&self) -> i32 {
        self.layout.height as i32
    }
    fn stride(&self) -> usize {
        self.layout.stride
    }
    fn img_bytes(&self) -> usize {
        self.pixels.len() * 4
    }
    fn img_u32s(&self) -> usize {
        self.pixels.len()
    }
    fn rgba(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.pixels.as_ptr().cast(), self.pixels.len() * 4) }
    }
    fn rgba_u32(&self) -> &[u32] {
        self.pixels
    }
    fn as_rgba(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.pixels.as_mut_ptr().cast(), self.pixels.len() * 4) }
    }
    fn as_rgba_u32(&mut self) -> &mut [u32] {
        self.pixels
    }
    fn fill(&mut self, rgba: u32) {
        let pixel = crate::canvas::rgba8_to_pixel(rgba);
        if self.layout.width == self.layout.stride {
            pixel_ops::fill_pixels(self.pixels, pixel);
        } else if self.layout.width > 0 {
            for row in self.pixels.chunks_exact_mut(self.layout.stride) {
                pixel_ops::fill_pixels(&mut row[..self.layout.width], pixel);
            }
        }
    }
    fn blit_region<C: Canvas>(&mut self, other: &C, sx: u32, sy: u32, dx: u32, dy: u32, w: u32, h: u32) {
        let src = other.rgba_u32();
        let layout = RasterLayout::new(other.width(), other.height(), other.stride())
            .and_then(|layout| layout.check_buffer(src.len()))
            .expect("invalid source canvas");
        // Distinct safe source and destination borrows cannot overlap.
        unsafe {
            self.copy_from_raw(src.as_ptr(), layout, sx, sy, dx, dy, w, h);
        }
    }
}
