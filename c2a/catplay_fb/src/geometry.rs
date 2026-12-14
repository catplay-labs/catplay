//! Antialiased framebuffer geometry in pixel coordinates. No image assets.
use crate::{FontPixelSink, Surface};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Geometry {
    Line {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
    },
    RoundedRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke: Option<f32>,
    },
    /// Angles in radians, clockwise from the positive x axis; end >= start.
    Arc {
        center: (f32, f32),
        radius: f32,
        start: f32,
        end: f32,
        width: f32,
    },
}
impl Geometry {
    pub(crate) fn draw(self, surface: &mut Surface, rgba: u32) {
        let (x0, y0, x1, y1) = match self {
            Self::Line {
                from: (x, y),
                to: (u, v),
                width,
            } => (x.min(u) - width, y.min(v) - width, x.max(u) + width, y.max(v) + width),
            Self::RoundedRect { x, y, w, h, .. } => (x - 2., y - 2., x + w + 2., y + h + 2.),
            Self::Arc {
                center: (x, y),
                radius,
                width,
                ..
            } => (x - radius - width, y - radius - width, x + radius + width, y + radius + width),
        };
        let [r, g, b, a] = rgba.to_be_bytes();
        surface.set_pen_color(u32::from_le_bytes([r, g, b, 0]));
        for y in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(surface.height) {
            for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(surface.width) {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let distance = match self {
                    Self::Line {
                        from: (ax, ay),
                        to: (bx, by),
                        width,
                    } => {
                        let (dx, dy) = (bx - ax, by - ay);
                        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
                        (px - ax - t * dx).hypot(py - ay - t * dy) - width / 2.
                    }
                    Self::RoundedRect {
                        x,
                        y,
                        w,
                        h,
                        radius,
                        stroke,
                    } => {
                        let qx = (px - x - w / 2.).abs() - w / 2. + radius;
                        let qy = (py - y - h / 2.).abs() - h / 2. + radius;
                        let d = qx.max(0.).hypot(qy.max(0.)) + qx.max(qy).min(0.) - radius;
                        match stroke {
                            Some(width) => (d + width / 2.).abs() - width / 2.,
                            None => d,
                        }
                    }
                    Self::Arc {
                        center: (cx, cy),
                        radius,
                        start,
                        end,
                        width,
                    } => {
                        let (dx, dy) = (px - cx, py - cy);
                        let angle = (dy.atan2(dx) - start).rem_euclid(std::f32::consts::TAU);
                        if angle <= end - start {
                            (dx.hypot(dy) - radius).abs() - width / 2.
                        } else {
                            let point = |a: f32| (px - cx - radius * a.cos()).hypot(py - cy - radius * a.sin());
                            point(start).min(point(end)) - width / 2.
                        }
                    }
                };
                let coverage = ((0.5 - distance).clamp(0., 1.) * a as f32).round() as u8;
                surface.blend_pixel(x, y, coverage);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/geometry.rs"]
mod tests;
