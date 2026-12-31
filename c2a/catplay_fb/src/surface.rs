use std::mem;

use crate::{Canvas, DirtyRect, FontPixelSink, RasterCanvas, RasterError};
use catplay_cache::{ReclaimableVec, ReclaimableVecBuilder, ReclaimableVecError};
use catplay_raster::RasterLayout;

enum Backing {
    Owned(Vec<u32>),
    // Keep the original allocation layout for deallocation. Only aligned,
    // complete RGBA pixels may enter this variant via Surface::from_rgba.
    Rgba(Vec<u8>),
    Reclaimable(ReclaimableVecBuilder),
}

impl Backing {
    fn pixels(&self) -> &[u32] {
        let bytes = match self {
            Self::Owned(words) => return words,
            Self::Rgba(bytes) => bytes.as_slice(),
            Self::Reclaimable(builder) => builder.as_slice(),
        };
        // SAFETY: Both byte backings are aligned and initialized, with a
        // whole number of pixels. Builders cannot be discarded before build.
        unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast(), bytes.len() / 4) }
    }
    fn pixels_mut(&mut self) -> &mut [u32] {
        let (ptr, len) = match self {
            Self::Owned(words) => return words,
            Self::Rgba(bytes) => (bytes.as_mut_ptr(), bytes.len()),
            Self::Reclaimable(builder) => (builder.as_mut_ptr(), builder.len()),
        };
        // SAFETY: same invariants as pixels(), with exclusive access.
        unsafe { std::slice::from_raw_parts_mut(ptr.cast(), len / 4) }
    }
}

pub struct Surface {
    backing: Backing,
    stride: usize,
    pub img_bytes: usize,
    pub img_u32s: usize,
    pub width: i32,
    pub height: i32,
    pub pen_color: u32,
    pub dirty: DirtyRect,
}

pub struct ReclaimableSurface {
    backing: ReclaimableVec,
    layout: RasterLayout,
    pub img_bytes: usize,
    pub img_u32s: usize,
    pub width: i32,
    pub height: i32,
}

/// A source that can be copied without exposing discardable memory as a slice.
/// Use Surface::blit_checked to validate both before and after the copy.
pub trait SurfaceSource {
    fn copy_pixels_to(&self, destination: &mut RasterCanvas<'_>, x: u32, y: u32, w: u32, h: u32);
    fn width(&self) -> i32;
    fn height(&self) -> i32;
    fn validate_pixels(&self) -> Result<(), ReclaimableVecError> {
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SurfaceError {
    #[error("reclaimable backing error: {0}")]
    Reclaimable(#[from] ReclaimableVecError),
    #[error("invalid surface: {0}")]
    Raster(#[from] RasterError),
    #[error("surface is not backed by reclaimable storage")]
    NotReclaimable,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Self {
        let layout = RasterLayout::new(width, height, width.max(0) as usize).expect("invalid surface dimensions");
        Self::with_backing(width, height, layout, Backing::Owned(vec![0; layout.pixel_count()]))
    }

    pub fn new_reclaimable(width: i32, height: i32) -> Result<Self, SurfaceError> {
        let layout = RasterLayout::new(width, height, width.max(0) as usize)?;
        let mut builder = ReclaimableVecBuilder::with_capacity(layout.pixel_count() * 4)?;
        builder.set_len(layout.pixel_count() * 4)?;
        Ok(Self::with_backing(width, height, layout, Backing::Reclaimable(builder)))
    }

    fn with_backing(width: i32, height: i32, layout: RasterLayout, backing: Backing) -> Self {
        Self {
            backing,
            stride: layout.stride(),
            img_bytes: layout.pixel_count() * 4,
            img_u32s: layout.pixel_count(),
            width,
            height,
            pen_color: 0,
            dirty: DirtyRect::default(),
        }
    }

    pub(crate) fn from_rgba(width: i32, height: i32, rgba: Vec<u8>) -> Option<Self> {
        let layout = RasterLayout::new(width, height, width.max(0) as usize).ok()?;
        if rgba.len() != layout.pixel_count() * 4 {
            return None;
        }
        let backing = if rgba.as_ptr().cast::<u32>().is_aligned() {
            Backing::Rgba(rgba)
        } else {
            // A byte allocator need only guarantee byte alignment.
            Backing::Owned(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect(),
            )
        };
        Some(Self::with_backing(width, height, layout, backing))
    }

    pub fn resized(&self, w: u32, h: u32) -> Surface {
        let (width, height) = (w as i32, h as i32);
        if w == 0 || h == 0 || self.width == 0 || self.height == 0 {
            return Self::new(width, height);
        }
        let layout = RasterLayout::new(width, height, w as usize).expect("invalid surface dimensions");
        // Match image's nearest-neighbour pixel centers, including f32 rounding
        // at exact boundaries. Compute the horizontal indices only once.
        let indices = |src: i32, dst: u32| {
            let ratio = src as f32 / dst as f32;
            (0..dst).map(move |i| (((i as f32 + 0.5) * ratio) as usize).min(src as usize - 1))
        };
        let xs: Vec<_> = indices(self.width, w).collect();
        let pixels = self.backing.pixels();
        let mut out = Vec::with_capacity(layout.pixel_count());
        for y in indices(self.height, h) {
            let row = &pixels[y * self.stride..][..self.width as usize];
            out.extend(xs.iter().map(|&x| row[x]));
        }
        Self::with_backing(width, height, layout, Backing::Owned(out))
    }

    pub fn into_reclaimable(self) -> Result<ReclaimableSurface, SurfaceError> {
        let layout = RasterLayout::new(self.width, self.height, self.stride)?.check_buffer(self.backing.pixels().len())?;
        let Backing::Reclaimable(backing) = self.backing else {
            return Err(SurfaceError::NotReclaimable);
        };
        Ok(ReclaimableSurface {
            backing: backing.build()?,
            layout,
            img_bytes: layout.pixel_count() * 4,
            img_u32s: layout.pixel_count(),
            width: self.width,
            height: self.height,
        })
    }

    pub fn canvas(&mut self) -> RasterCanvas<'_> {
        RasterCanvas::new(self.backing.pixels_mut(), self.width, self.height, self.stride).expect("invalid surface layout")
    }

    /// CRC failure after copying leaves destination contents unspecified; callers
    /// must discard that draw. Validation does not pin reclaimable source pages.
    pub fn blit_checked<S: SurfaceSource>(&mut self, other: &S, x: u32, y: u32, w: u32, h: u32) -> Result<(), ReclaimableVecError> {
        other.validate_pixels()?;
        other.copy_pixels_to(&mut self.canvas(), x, y, w, h);
        other.validate_pixels()
    }

    /// Sets the text color from 0xRRGGBBAA. The alpha is not used, glyph coverage decides it per pixel.
    pub fn set_pen_color(&mut self, rgba: u32) {
        let [r, g, b, _] = rgba.to_be_bytes();
        // Same layout as the pixels, with the alpha byte left free for the coverage
        self.pen_color = u32::from_le_bytes([r, g, b, 0]);
    }
    pub fn add_dirty(&mut self, dirty: DirtyRect) {
        self.dirty.merge(dirty)
    }
    pub fn take_dirty(&mut self) -> DirtyRect {
        mem::take(&mut self.dirty)
    }
}

impl SurfaceSource for Surface {
    fn copy_pixels_to(&self, dst: &mut RasterCanvas<'_>, x: u32, y: u32, w: u32, h: u32) {
        dst.blit_region(self, 0, 0, x, y, w, h);
    }
    fn width(&self) -> i32 {
        self.width
    }
    fn height(&self) -> i32 {
        self.height
    }
}

impl SurfaceSource for ReclaimableSurface {
    fn copy_pixels_to(&self, dst: &mut RasterCanvas<'_>, x: u32, y: u32, w: u32, h: u32) {
        // No Rust reference to immutable, discardable storage is created. The
        // private layout remains valid even if public metadata is edited.
        unsafe {
            dst.copy_from_raw(self.backing.as_ptr().cast(), self.layout, 0, 0, x, y, w, h);
        }
    }
    fn width(&self) -> i32 {
        self.width
    }
    fn height(&self) -> i32 {
        self.height
    }
    fn validate_pixels(&self) -> Result<(), ReclaimableVecError> {
        self.validate()
    }
}

impl Canvas for Surface {
    fn width(&self) -> i32 {
        self.width
    }
    fn height(&self) -> i32 {
        self.height
    }
    fn stride(&self) -> usize {
        self.stride
    }
    fn img_bytes(&self) -> usize {
        self.backing.pixels().len() * 4
    }
    fn img_u32s(&self) -> usize {
        self.backing.pixels().len()
    }
    fn rgba(&self) -> &[u8] {
        let words = self.backing.pixels();
        unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
    }
    fn rgba_u32(&self) -> &[u32] {
        self.backing.pixels()
    }
    fn as_rgba(&mut self) -> &mut [u8] {
        self.canvas().into_rgba()
    }
    fn as_rgba_u32(&mut self) -> &mut [u32] {
        self.canvas().into_rgba_u32()
    }
    fn fill(&mut self, rgba: u32) {
        self.canvas().fill(rgba);
    }
    fn blit_region<C: Canvas>(&mut self, other: &C, sx: u32, sy: u32, dx: u32, dy: u32, w: u32, h: u32) {
        self.canvas().blit_region(other, sx, sy, dx, dy, w, h);
    }
}

impl ReclaimableSurface {
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.img_bytes
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.img_bytes == 0
    }

    pub fn copy_rgba_to_vec(&self) -> Result<Vec<u8>, ReclaimableVecError> {
        self.backing.copy_to_vec()
    }

    pub fn validate(&self) -> Result<(), ReclaimableVecError> {
        self.backing.validate()
    }
}

impl FontPixelSink for Surface {
    fn blend_pixel(&mut self, x: i32, y: i32, coverage: u8) -> bool {
        if x < 0 || y < 0 {
            return false;
        }

        let alpha: u8 = coverage;
        if alpha == 0 {
            return false;
        }

        let src = ((alpha as u32) << 24) | self.pen_color;
        if let Some(dst) = Canvas::get_pixel(self, x as _, y as _) {
            *dst = blend_argb(*dst, src);
            return true;
        }

        false
    }
}

#[inline(always)]
pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline(always)]
fn blend_argb(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }

    let inv = 255 - sa;

    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;

    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let da = (dst >> 24) & 0xFF;

    let r = (sr * sa + dr * inv) / 255;
    let g = (sg * sa + dg * inv) / 255;
    let b = (sb * sa + db * inv) / 255;
    let a = sa + (da * inv) / 255;

    (a << 24) | (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_bytes_keep_allocation_and_allow_word_writes() {
        let bytes = vec![1, 2, 3, 4, 5, 6, 7, 8];
        let ptr = bytes.as_ptr();
        let mut surface = Surface::from_rgba(2, 1, bytes).unwrap();
        if ptr.cast::<u32>().is_aligned() {
            assert_eq!(surface.rgba().as_ptr(), ptr);
        }
        assert_eq!(surface.rgba_u32()[0], u32::from_ne_bytes([1, 2, 3, 4]));
        surface.as_rgba_u32()[1] = u32::from_ne_bytes([9, 10, 11, 12]);
        assert_eq!(surface.rgba(), &[1, 2, 3, 4, 9, 10, 11, 12]);
        assert!(Surface::from_rgba(2, 1, vec![0; 7]).is_none());
        assert!(Surface::from_rgba(2, 1, vec![0; 9]).is_none());
    }

    #[test]
    fn reclaimable_surface_copies_pixels_out_with_crc_check() {
        let mut surface = Surface::new_reclaimable(2, 1).unwrap();
        Canvas::as_rgba(&mut surface).copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let surface = surface.into_reclaimable().unwrap();

        assert_eq!(surface.copy_rgba_to_vec().unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn reclaimable_surface_can_be_blitted_as_source() {
        let mut source = Surface::new_reclaimable(1, 1).unwrap();
        Canvas::as_rgba(&mut source).copy_from_slice(&[11, 22, 33, 44]);
        let source = source.into_reclaimable().unwrap();

        let mut dst = Surface::new(1, 1);
        dst.blit_checked(&source, 0, 0, 1, 1).unwrap();

        assert_eq!(Canvas::as_rgba(&mut dst), &[11, 22, 33, 44]);
    }
    #[test]
    fn corrupt_reclaimable_source_is_rejected_before_destination_changes() {
        let mut src = Surface::new_reclaimable(1, 1).unwrap();
        src.as_rgba_u32()[0] = 123;
        let src = src.into_reclaimable().unwrap();
        unsafe {
            src.backing.as_ptr().cast_mut().write(0);
        }
        let mut dst = Surface::new(1, 1);
        dst.as_rgba_u32()[0] = 456;
        assert!(matches!(dst.blit_checked(&src, 0, 0, 1, 1), Err(ReclaimableVecError::Gone)));
        assert_eq!(dst.rgba_u32(), &[456]);
    }

    #[test]
    fn source_corruption_after_copy_is_reported() {
        struct CorruptAfterCopy(ReclaimableSurface);
        impl SurfaceSource for CorruptAfterCopy {
            fn width(&self) -> i32 {
                self.0.width
            }
            fn height(&self) -> i32 {
                self.0.height
            }
            fn validate_pixels(&self) -> Result<(), ReclaimableVecError> {
                self.0.validate()
            }
            fn copy_pixels_to(&self, dst: &mut RasterCanvas<'_>, x: u32, y: u32, w: u32, h: u32) {
                self.0.copy_pixels_to(dst, x, y, w, h);
                unsafe {
                    self.0.backing.as_ptr().cast_mut().write(0);
                }
            }
        }
        let mut src = Surface::new_reclaimable(1, 1).unwrap();
        src.as_rgba_u32()[0] = 123;
        let src = CorruptAfterCopy(src.into_reclaimable().unwrap());
        let mut dst = Surface::new(1, 1);
        assert!(matches!(dst.blit_checked(&src, 0, 0, 1, 1), Err(ReclaimableVecError::Gone)));
        assert_eq!(dst.rgba_u32(), &[123]);
    }

    #[test]
    fn font_pixels_outside_right_edge_do_not_wrap() {
        let mut dst = Surface::new(2, 2);
        dst.set_pen_color(0xffffffff);
        assert!(!dst.blend_pixel(2, 0, 255));
        assert_eq!(dst.rgba_u32(), &[0; 4]);
        assert!(dst.blend_pixel(1, 1, 255));
        assert_eq!(dst.rgba_u32(), &[0, 0, 0, 0xffffffff]);
    }
    #[test]
    fn font_blend_preserves_existing_word_arithmetic() {
        let mut dst = Surface::new(1, 1);
        dst.as_rgba_u32()[0] = 0x80204060;
        dst.set_pen_color(0x102040ff);
        assert!(dst.blend_pixel(0, 0, 128));
        assert_eq!(dst.rgba_u32(), &[0xbf302f37]);
        assert_eq!(dst.rgba(), &0xbf302f37u32.to_ne_bytes());
    }
}
