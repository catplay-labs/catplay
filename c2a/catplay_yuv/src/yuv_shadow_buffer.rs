use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::io;
use std::ptr::NonNull;

use catplay_raster::DirtyRect;
use catplay_tracing_macro::trace_time;

use crate::rgba_to_i420::{self, ConversionError, I420Mut};

const ALIGN: usize = 128;

fn align_offset(base: usize, offset: usize) -> usize {
    let addr = base + offset;
    offset + ((ALIGN - (addr % ALIGN)) % ALIGN)
}

/// YUV shadow of a reference RGB buffer.
#[derive(Clone, Copy, Debug)]
pub struct Yuv420Layout {
    pub width: usize,
    pub height: usize,
    pub chroma_width: usize,
    pub chroma_height: usize,
    pub y_len: usize,
    pub uv_len: usize,
    total_len: usize,
}

#[derive(Clone, Copy, Debug)]
struct Yuv420Offsets {
    y_off: usize,
    u_off: usize,
    v_off: usize,
}

/// Borrowed I420 planes, including externally owned memory with row padding.
pub struct Yuv420Buffer<'a> {
    layout: Yuv420Layout,
    planes: [&'a mut [u8]; 3],
    strides: [usize; 3],
}

/// Owned, aligned storage. The default layout describes an I420 shadow;
/// `YuvShadowBuffer<()>` owns raw codec storage without assigning YUV planes.
pub struct YuvShadowBuffer<L = Yuv420Layout> {
    pub layout: L,
    address: NonNull<u8>,
    allocation: Layout,
}

#[derive(Debug, thiserror::Error)]
pub enum YuvShadowBufferError {
    #[error("Invalid dirty rectangle provided")]
    InvalidDirtyRect,
    #[error("Invalid NV12 dimensions, stride or size")]
    InvalidNv12Layout,
    #[error("Source and destination YUV dimensions differ")]
    DimensionMismatch,
    #[error("Invalid I420 dimensions or plane strides")]
    InvalidPlaneLayout,
    #[error("Buffer too small for in-place conversion")]
    BufferToSmall,
}

// Like Box<[u8]>, access is governed by shared/exclusive borrows. DMA users
// must additionally prevent CPU access and keep the allocation alive while queued.
unsafe impl<L: Send> Send for YuvShadowBuffer<L> {}
unsafe impl<L: Sync> Sync for YuvShadowBuffer<L> {}

impl<L> YuvShadowBuffer<L> {
    /// Allocation metadata only; does not borrow the bytes (which may be in DMA use).
    pub fn size(&self) -> usize {
        self.allocation.size()
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.address.as_ptr()
    }

    fn allocate(layout: L, size: usize, alignment: usize) -> io::Result<Self> {
        if size == 0 || !alignment.is_power_of_two() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let length = size
            .checked_add(alignment - 1)
            .map(|size| size / alignment * alignment)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let allocation = Layout::from_size_align(length, alignment).map_err(|_| io::ErrorKind::InvalidInput)?;
        // Layout is nonzero and valid; the allocation is owned until Drop.
        let address = NonNull::new(unsafe { alloc_zeroed(allocation) }).ok_or(io::ErrorKind::OutOfMemory)?;
        Ok(Self {
            layout,
            address,
            allocation,
        })
    }
}

impl<L> AsRef<[u8]> for YuvShadowBuffer<L> {
    fn as_ref(&self) -> &[u8] {
        // All bytes are initialized and the allocation lives as long as self.
        unsafe { std::slice::from_raw_parts(self.address.as_ptr(), self.allocation.size()) }
    }
}

impl<L> AsMut<[u8]> for YuvShadowBuffer<L> {
    fn as_mut(&mut self) -> &mut [u8] {
        // The exclusive borrow prevents any concurrent access through this owner.
        unsafe { std::slice::from_raw_parts_mut(self.address.as_ptr(), self.allocation.size()) }
    }
}

impl<L> Drop for YuvShadowBuffer<L> {
    fn drop(&mut self) {
        // Release with the same layout passed to alloc_zeroed.
        unsafe { dealloc(self.address.as_ptr(), self.allocation) }
    }
}

impl YuvShadowBuffer<()> {
    /// Allocate raw codec storage, rounding both address and length alignment.
    pub fn new_zeroed(size: usize, alignment: usize) -> io::Result<Self> {
        Self::allocate((), size, alignment)
    }
}

impl YuvShadowBuffer {
    pub fn i420(width: usize, height: usize) -> Self {
        let layout = Yuv420Layout::i420(width, height);
        Self::allocate(layout, layout.total_len, ALIGN).expect("owned YUV allocation failed")
    }

    #[inline(always)]
    pub fn as_mut_buffer(&mut self) -> Yuv420Buffer<'_> {
        Yuv420Buffer::from_slice(self.layout, self.as_mut()).expect("owned YUV storage must match layout")
    }

    #[inline(always)]
    pub fn layout(&self) -> Yuv420Layout {
        self.layout
    }

    #[inline(always)]
    pub fn yuv_slices_mut(&mut self) -> [&mut [u8]; 3] {
        let layout = self.layout;
        let offsets = layout.offsets_for_base(self.as_ptr() as usize);
        layout.yuv_slices_mut_with_offsets(offsets, self.as_mut())
    }

    #[inline(always)]
    pub fn yuv_slices(&self) -> [&[u8]; 3] {
        let offsets = self.layout.offsets_for_base(self.as_ptr() as usize);
        self.layout.yuv_slices_with_offsets(offsets, self.as_ref())
    }

    /// Deinterleave a linear NV12 frame into this reusable I420 allocation.
    pub fn copy_from_nv12(&mut self, data: &[u8], stride: usize) -> Result<(), YuvShadowBufferError> {
        crate::Nv12Layout::new(self.layout.width, self.layout.height, stride)?.copy_to_i420(data, &mut self.as_mut_buffer())
    }

    pub fn update(&mut self, rgba: &[u8]) -> Result<(), YuvShadowBufferError> {
        self.as_mut_buffer().update(rgba)
    }

    #[trace_time]
    pub fn update_dirty(&mut self, rgba: &[u8], rect: DirtyRect) -> Result<(), YuvShadowBufferError> {
        self.as_mut_buffer().update_dirty(rgba, rect)
    }
}

impl Yuv420Layout {
    /// Validate read-only or mutable I420 planes, including independent row strides.
    pub fn validate_planes(&self, planes: [&[u8]; 3], strides: [usize; 3]) -> Result<(), YuvShadowBufferError> {
        let layout = *self;
        if layout.width == 0
            || layout.height == 0
            || layout.width > i32::MAX as usize / 4
            || layout.height > i32::MAX as usize
            || layout.chroma_width != layout.width.div_ceil(2)
            || layout.chroma_height != layout.height.div_ceil(2)
        {
            return Err(YuvShadowBufferError::InvalidPlaneLayout);
        }
        let widths = [layout.width, layout.chroma_width, layout.chroma_width];
        let heights = [layout.height, layout.chroma_height, layout.chroma_height];
        for index in 0..3 {
            let stride = strides[index];
            if stride < widths[index] || stride > i32::MAX as usize {
                return Err(YuvShadowBufferError::InvalidPlaneLayout);
            }
            let required = (heights[index] - 1)
                .checked_mul(stride)
                .and_then(|offset| offset.checked_add(widths[index]))
                .ok_or(YuvShadowBufferError::InvalidPlaneLayout)?;
            if planes[index].len() < required {
                return Err(YuvShadowBufferError::BufferToSmall);
            }
        }
        Ok(())
    }

    pub fn i420(width: usize, height: usize) -> Self {
        let chroma_width = width.div_ceil(2);
        let chroma_height = height.div_ceil(2);

        let y_len = width * height;
        let uv_len = chroma_width * chroma_height;

        let total_len = y_len + uv_len + uv_len;
        let total_len = total_len + (ALIGN - 1) * 3;

        Self {
            width,
            height,
            chroma_width,
            chroma_height,
            y_len,
            uv_len,
            total_len,
        }
    }

    #[inline(always)]
    pub fn storage_len(&self) -> usize {
        self.total_len
    }

    #[inline(always)]
    fn offsets_for_base(&self, base: usize) -> Yuv420Offsets {
        let y_off = align_offset(base, 0);
        let u_off = align_offset(base, y_off + self.y_len);
        let v_off = align_offset(base, u_off + self.uv_len);

        Yuv420Offsets { y_off, u_off, v_off }
    }

    #[inline(always)]
    fn yuv_slices_mut_with_offsets<'a>(&self, offsets: Yuv420Offsets, yuv: &'a mut [u8]) -> [&'a mut [u8]; 3] {
        let (_, after_y) = yuv.split_at_mut(offsets.y_off);
        let (y, after_y) = after_y.split_at_mut(self.y_len);

        let u_gap = offsets.u_off - (offsets.y_off + self.y_len);
        let (_, after_u_gap) = after_y.split_at_mut(u_gap);
        let (u, after_u) = after_u_gap.split_at_mut(self.uv_len);

        let v_gap = offsets.v_off - (offsets.u_off + self.uv_len);
        let (_, after_v_gap) = after_u.split_at_mut(v_gap);
        let (v, _) = after_v_gap.split_at_mut(self.uv_len);

        [y, u, v]
    }

    #[inline(always)]
    fn yuv_slices_with_offsets<'a>(&self, offsets: Yuv420Offsets, yuv: &'a [u8]) -> [&'a [u8]; 3] {
        let y = &yuv[offsets.y_off..offsets.y_off + self.y_len];
        let u = &yuv[offsets.u_off..offsets.u_off + self.uv_len];
        let v = &yuv[offsets.v_off..offsets.v_off + self.uv_len];
        [y, u, v]
    }
}

impl<'a> Yuv420Buffer<'a> {
    pub fn from_slice(layout: Yuv420Layout, yuv: &'a mut [u8]) -> Result<Self, YuvShadowBufferError> {
        if yuv.len() < layout.storage_len() {
            return Err(YuvShadowBufferError::BufferToSmall);
        }

        let offsets = layout.offsets_for_base(yuv.as_ptr() as usize);

        Self::from_planes(
            layout,
            layout.yuv_slices_mut_with_offsets(offsets, yuv),
            [layout.width, layout.chroma_width, layout.chroma_width],
        )
    }

    /// Wrap Y, U and V without allocating or copying. Each stride is in bytes.
    ///
    /// The caller selects plane offsets by passing subslices of its storage.
    /// Planes need only cover the active pixels of their final row; padding is
    /// left untouched. No address alignment is required by this view.
    pub fn from_planes(layout: Yuv420Layout, planes: [&'a mut [u8]; 3], strides: [usize; 3]) -> Result<Self, YuvShadowBufferError> {
        layout.validate_planes([&planes[0][..], &planes[1][..], &planes[2][..]], strides)?;
        Ok(Self { layout, planes, strides })
    }

    #[inline(always)]
    pub fn strides(&self) -> [usize; 3] {
        self.strides
    }

    #[inline(always)]
    pub fn layout(&self) -> Yuv420Layout {
        self.layout
    }

    #[inline(always)]
    pub fn yuv_slices_mut(&mut self) -> [&mut [u8]; 3] {
        let [y, u, v] = &mut self.planes;
        [y, u, v]
    }

    #[inline(always)]
    pub fn yuv_slices(&self) -> [&[u8]; 3] {
        let [y, u, v] = &self.planes;
        [y, u, v]
    }

    fn full_rect(&self) -> DirtyRect {
        DirtyRect {
            x: 0,
            y: 0,
            w: self.layout.width as _,
            h: self.layout.height as _,
        }
    }

    pub fn update(&mut self, rgba: &[u8]) -> Result<(), YuvShadowBufferError> {
        self.update_dirty(rgba, self.full_rect())
    }

    /// The kernel validates the visible bytes of the last row, excluding padding.
    pub(crate) fn update_strided(&mut self, rgba: &[u8], stride: usize) -> Result<(), YuvShadowBufferError> {
        self.convert_rect(rgba, stride, self.full_rect())
    }

    #[trace_time]
    pub fn update_dirty(&mut self, rgba: &[u8], rect: DirtyRect) -> Result<(), YuvShadowBufferError> {
        let full_w = self.layout.width as u32;
        let full_h = self.layout.height as u32;

        let rgba_stride = self
            .layout
            .width
            .checked_mul(4)
            .ok_or(YuvShadowBufferError::BufferToSmall)?;

        let DirtyRect { x, y, w, h } = rect;

        if (x | y | w | h) & 1 != 0 {
            return Err(YuvShadowBufferError::InvalidDirtyRect);
        }

        if x.checked_add(w).is_none_or(|right| right > full_w) || y.checked_add(h).is_none_or(|bottom| bottom > full_h) {
            return Err(YuvShadowBufferError::InvalidDirtyRect);
        }

        if w == 0 || h == 0 {
            return Ok(());
        }
        let rgba_len = rgba_stride
            .checked_mul(self.layout.height)
            .ok_or(YuvShadowBufferError::BufferToSmall)?;
        if rgba.len() < rgba_len {
            return Err(YuvShadowBufferError::BufferToSmall);
        }

        self.convert_rect(rgba, rgba_stride, rect)
    }

    // Only full frames or validated, chroma-aligned rectangles reach this point.
    fn convert_rect(&mut self, rgba: &[u8], rgba_stride: usize, rect: DirtyRect) -> Result<(), YuvShadowBufferError> {
        let [y_stride, u_stride, v_stride] = self.strides;
        let DirtyRect { x, y, w, h } = rect;
        let chroma_x = x / 2;
        let chroma_y = y / 2;

        let [y_plane, u_plane, v_plane] = self.yuv_slices_mut();

        let y_off = (y as usize * y_stride) + x as usize;
        let u_off = (chroma_y as usize * u_stride) + chroma_x as usize;
        let v_off = (chroma_y as usize * v_stride) + chroma_x as usize;
        let rgba_off = (y as usize * rgba_stride) + (x as usize * 4);

        let dst = I420Mut {
            width: w as usize,
            height: h as usize,
            y: &mut y_plane[y_off..],
            y_stride,
            u: &mut u_plane[u_off..],
            u_stride,
            v: &mut v_plane[v_off..],
            v_stride,
        };
        rgba_to_i420::convert(&rgba[rgba_off..], rgba_stride, dst).map_err(|error| match error {
            ConversionError::BufferTooSmall => YuvShadowBufferError::BufferToSmall,
            ConversionError::InvalidStride | ConversionError::SizeOverflow => YuvShadowBufferError::InvalidPlaneLayout,
        })
    }
}
