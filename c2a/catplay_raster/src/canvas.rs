pub trait Canvas {
    fn width(&self) -> i32;
    fn height(&self) -> i32;
    /// Row stride in u32 pixels; packed by default.
    fn stride(&self) -> usize {
        self.width().max(0) as usize
    }
    fn img_bytes(&self) -> usize;
    fn img_u32s(&self) -> usize;
    fn rgba(&self) -> &[u8];
    fn rgba_u32(&self) -> &[u32];
    fn as_rgba(&mut self) -> &mut [u8];
    fn as_rgba_u32(&mut self) -> &mut [u32];
    fn fill(&mut self, rgba: u32);
    fn blit_region<C: Canvas>(&mut self, other: &C, src_x: u32, src_y: u32, dst_x: u32, dst_y: u32, w: u32, h: u32);

    /// Fills the part of the rectangle that lies on the canvas, replacing what was there.
    fn fill_rect(&mut self, rgba: u32, x: u32, y: u32, w: u32, h: u32) {
        let pixel = rgba8_to_pixel(rgba);
        let (width, height) = (self.width().max(0) as usize, self.height().max(0) as usize);
        let (left, top) = ((x as usize).min(width), (y as usize).min(height));
        let right = (x as usize).saturating_add(w as usize).min(width);
        let bottom = (y as usize).saturating_add(h as usize).min(height);
        if left == right {
            return;
        }

        let stride = self.stride();
        let rows = self.as_rgba_u32().chunks_exact_mut(stride);
        for row in rows.take(bottom).skip(top) {
            crate::pixel_ops::fill_pixels(&mut row[left..right], pixel);
        }
    }

    fn blit<C: Canvas>(&mut self, other: &C, x: u32, y: u32, w: u32, h: u32) {
        self.blit_region(other, 0, 0, x, y, w, h);
    }

    #[inline(always)]
    fn get_pixel(&mut self, x: usize, y: usize) -> Option<&mut u32> {
        if x >= self.width().max(0) as usize || y >= self.height().max(0) as usize {
            return None;
        }
        let i = y.checked_mul(self.stride())?.checked_add(x)?;
        self.as_rgba_u32().get_mut(i)
    }

    #[inline(always)]
    fn set_pixel(&mut self, x: usize, y: usize, argb: u32) {
        if let Some(pixel) = self.get_pixel(x, y) {
            *pixel = argb;
        }
    }
}

#[inline(always)]
pub(crate) fn rgba8_to_pixel(rgba: u32) -> u32 {
    let r = ((rgba >> 24) & 0xFF) as u8;
    let g = ((rgba >> 16) & 0xFF) as u8;
    let b = ((rgba >> 8) & 0xFF) as u8;
    let a = (rgba & 0xFF) as u8;

    let r = premultiply_channel(r, a);
    let g = premultiply_channel(g, a);
    let b = premultiply_channel(b, a);

    u32::from_le_bytes([r, g, b, a])
}

#[inline(always)]
fn premultiply_channel(channel: u8, alpha: u8) -> u8 {
    (((channel as u16) * (alpha as u16) + 127) / 255) as u8
}
