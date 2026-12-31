use core::fmt;
use std::{borrow::Cow, path::PathBuf, time::Instant};

use ab_glyph::InvalidFont;
use log::trace;

use crate::{Anchor, AssetCache, AssetCacheError, Canvas, DirtyRect, Surface, TextAlign, UiRect, resolve_rect};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetType {
    Image,
    Font,
}

#[derive(Clone, PartialEq)]
pub enum RenderOp {
    SetBackground {
        rgba: u32,
    },

    LoadAsset {
        id: String,
        path: PathBuf,
        asset_type: AssetType,
    },
    ReleaseAsset {
        id: String,
    },
    ReleaseFont {
        id: String,
    },

    LoadAssetConst {
        id: &'static str,
        buf: &'static [u8],
        asset_type: AssetType,
    },

    BlitAsset {
        id: String,
        rect: UiRect,
    },

    SetTextColor {
        rgba: u32,
    },

    FillRect {
        rect: UiRect,
        rgba: u32,
    },

    /// An image and a line of text beside it, centered together in the rect. The image is a square as tall as the rect.
    DrawBadge {
        asset_id: String,
        text: String,
        rect: UiRect,

        font_id: String,
        font_size_pt: f32,
        color: u32,
    },

    /// A line of text placed in the rect.
    ///
    /// With a baseline anchor the text line starts at the top of the rect and `align` places it around the anchor point.
    /// With any other anchor the text is centered vertically in the rect and placed by `align`. If it is wider than the
    /// rect, it is cut and ends in "...".
    DrawText {
        text: String,
        rect: UiRect,

        align: TextAlign,
        font_id: String,
        font_size_pt: f32,
        color: u32, // 0xRRGGBBAA
    },
}

impl fmt::Debug for RenderOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SetBackground { rgba } => f.debug_struct("SetBackground").field("rgba", rgba).finish(),
            Self::LoadAsset { id, path, asset_type } => f
                .debug_struct("LoadAsset")
                .field("id", id)
                .field("path", path)
                .field("asset_type", asset_type)
                .finish(),
            Self::FillRect { rect, rgba } => f
                .debug_struct("FillRect")
                .field("rect", rect)
                .field("rgba", rgba)
                .finish(),
            Self::LoadAssetConst { id, asset_type, .. } => f
                .debug_struct("LoadAssetConst")
                .field("id", id)
                .field("asset_type", asset_type)
                .finish(),
            Self::BlitAsset { id, rect } => f
                .debug_struct("BlitAsset")
                .field("id", id)
                .field("rect", rect)
                .finish(),
            Self::SetTextColor { rgba } => f.debug_struct("SetTextColor").field("rgba", rgba).finish(),
            Self::DrawText {
                text,
                rect,
                align,
                font_id,
                font_size_pt,
                color,
            } => f
                .debug_struct("DrawText")
                .field("text", text)
                .field("rect", rect)
                .field("align", align)
                .field("font_id", font_id)
                .field("font_size_pt", font_size_pt)
                .field("color", color)
                .finish(),
            Self::DrawBadge { asset_id, text, rect, .. } => f
                .debug_struct("DrawBadge")
                .field("asset_id", asset_id)
                .field("text", text)
                .field("rect", rect)
                .finish(),
            Self::ReleaseAsset { id } => f.debug_struct("ReleaseAsset").field("id", id).finish(),
            Self::ReleaseFont { id } => f.debug_struct("ReleaseFont").field("id", id).finish(),
        }
    }
}
pub struct Renderer {
    fb: Surface,
    dpi: f32,
    assets: AssetCache,

    current_text_rgb: u32,
}

#[derive(thiserror::Error, Debug)]
pub enum RenderError {
    #[error("Invalid font: {0}")]
    InvalidFont(#[from] InvalidFont),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
    #[error("Unknown font: {0}")]
    UnknownFont(String),
    #[error("Unknown asset: {0}")]
    UnknownAsset(String),
    #[error("Assets caching error: {0}")]
    AssetsCache(#[from] AssetCacheError),
    #[error("No font selected")]
    NoFontSelected,

    #[cfg(feature = "export")]
    #[error("Failed to export image: {0}")]
    ImageExportError(#[from] crate::SurfaceSaveError),
}

impl Renderer {
    pub fn new(width: i32, height: i32, dpi: f32) -> Self {
        Self {
            fb: Surface::new(width, height),
            dpi,
            assets: AssetCache::new(),
            current_text_rgb: 0,
        }
    }

    pub fn reset(&mut self, width: i32, height: i32, dpi: f32) {
        self.dpi = dpi;
        self.fb = Surface::new(width, height);
    }

    #[cfg(feature = "export")]
    pub fn export_to_disk(&self, path: PathBuf) -> Result<(), RenderError> {
        self.fb.save_surface(path)?;
        Ok(())
    }

    pub fn execute(&mut self, ops: &[RenderOp]) -> Result<(), RenderError> {
        for op in ops {
            let start = Instant::now();
            match op {
                RenderOp::SetBackground { rgba } => {
                    Canvas::fill(&mut self.fb, *rgba);

                    let dirty = DirtyRect {
                        x: 0,
                        y: 0,
                        w: self.fb.width as _,
                        h: self.fb.height as _,
                    };
                    trace!("Background dirty: {dirty:?}");
                    self.fb.add_dirty(dirty);
                }
                RenderOp::LoadAsset { id, path, asset_type } => match asset_type {
                    AssetType::Image => {
                        self.assets.load(id.clone(), path)?;
                    }
                    AssetType::Font => {
                        self.assets.load_font(id.clone(), std::fs::read(path)?)?;
                    }
                },
                RenderOp::LoadAssetConst { id, buf, asset_type } => match asset_type {
                    AssetType::Image => {
                        self.assets.load_buf((*id).into(), buf)?;
                    }
                    AssetType::Font => {
                        self.assets.load_font((*id).into(), (*buf).into())?;
                    }
                },
                RenderOp::BlitAsset { id, rect } => {
                    let rect = resolve_rect(*rect, self.fb.width, self.fb.height, self.dpi);
                    let asset = self.assets.get_scaled(id.clone(), rect.w, rect.h)?;
                    Canvas::blit(&mut self.fb, asset, rect.x, rect.y, rect.w, rect.h);

                    trace!("Blit asset dirty: {rect:?}");
                    self.fb.add_dirty(rect);
                }
                RenderOp::SetTextColor { rgba } => {
                    self.current_text_rgb = *rgba;
                    self.fb.set_pen_color(*rgba);
                }
                RenderOp::FillRect { rect, rgba } => {
                    let rect = resolve_rect(*rect, self.fb.width, self.fb.height, self.dpi);
                    Canvas::fill_rect(&mut self.fb, *rgba, rect.x, rect.y, rect.w, rect.h);
                    self.fb.add_dirty(rect);
                }
                RenderOp::DrawText {
                    text,
                    rect,
                    align,
                    font_id,
                    font_size_pt,
                    color,
                } => {
                    let r = resolve_rect(*rect, self.fb.width, self.fb.height, self.dpi);
                    let (rx, ry, rw, rh) = (r.x, r.y, r.w, r.h);
                    let px = font_size_pt * self.dpi / 72.0;

                    let font_renderer = self
                        .assets
                        .load_font_scale((*font_id).clone(), px.round() as _)?;

                    self.fb.set_pen_color(*color);

                    let text = match rect.anchor {
                        Anchor::BaselineLeft | Anchor::BaselineCenter | Anchor::BaselineRight => Cow::Borrowed(text.as_str()),
                        _ => font_renderer.fit_text(text, rw as f32),
                    };

                    let (mut pen_x, baseline_y) = match rect.anchor {
                        Anchor::BaselineLeft => (rx as f32, ry as f32),
                        Anchor::BaselineCenter => (rx as f32 + rw as f32 / 2.0, ry as f32),
                        Anchor::BaselineRight => (rx as f32 + rw as f32, ry as f32),
                        _ => {
                            let pen_x = match align {
                                TextAlign::Left => rx as f32,
                                TextAlign::Center => rx as f32 + rw as f32 / 2.0,
                                TextAlign::Right => rx as f32 + rw as f32,
                            };
                            (pen_x, ry as f32 + (rh as f32 - font_renderer.line_height()) / 2.0)
                        }
                    };

                    match align {
                        TextAlign::Left => {}
                        TextAlign::Center => {
                            let tw = font_renderer.measure_text_width(&text);
                            pen_x -= tw / 2.0;
                        }
                        TextAlign::Right => {
                            let tw = font_renderer.measure_text_width(&text);
                            pen_x -= tw;
                        }
                    }

                    let dirty = font_renderer.draw_text(&mut self.fb, pen_x, baseline_y, &text);
                    if let Some(dirty) = dirty {
                        trace!("Text dirty: {dirty:?}");
                        self.fb.add_dirty(dirty);
                    }
                }
                RenderOp::DrawBadge {
                    asset_id,
                    text,
                    rect,
                    font_id,
                    font_size_pt,
                    color,
                } => {
                    let r = resolve_rect(*rect, self.fb.width, self.fb.height, self.dpi);
                    let px = (font_size_pt * self.dpi / 72.0).round() as _;
                    let gap = r.h / 4;

                    let font_renderer = self.assets.load_font_scale((*font_id).clone(), px)?;
                    let text_width = font_renderer.measure_text_width(text);
                    let text_top = r.y as f32 + (r.h as f32 - font_renderer.line_height()) / 2.0;

                    // A badge wider than its rect starts at the rect's left edge and runs over on the right
                    let width = r.h + gap + text_width.ceil() as u32;
                    let left = r.x + r.w.saturating_sub(width) / 2;

                    let image = self.assets.get_scaled(asset_id.clone(), r.h, r.h)?;
                    Canvas::blit(&mut self.fb, image, left, r.y, r.h, r.h);
                    self.fb.add_dirty(crate::DirtyRect {
                        x: left,
                        y: r.y,
                        w: r.h,
                        h: r.h,
                    });

                    self.fb.set_pen_color(*color);
                    let font_renderer = self.assets.load_font_scale((*font_id).clone(), px)?;
                    if let Some(dirty) = font_renderer.draw_text(&mut self.fb, (left + r.h + gap) as f32, text_top, text) {
                        self.fb.add_dirty(dirty);
                    }
                }
                RenderOp::ReleaseAsset { id } => self.assets.release_img(id),
                RenderOp::ReleaseFont { id } => self.assets.release_font(id),
            }

            trace!("Finished OP {op:?} in {:?}", Instant::now() - start);
        }

        Ok(())
    }

    pub fn framebuffer(&mut self) -> &mut Surface {
        &mut self.fb
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Unit;

    /// Draws text in a rect 100 pixels wide and returns the first and last column it reached.
    fn draw_in_rect(text: &str, align: TextAlign) -> (usize, usize) {
        let mut renderer = Renderer::new(400, 100, 160.0);
        renderer
            .execute(&[
                RenderOp::LoadAssetConst {
                    id: "font",
                    buf: include_bytes!("../../catplay_c2a/assets/Exo2-Light.otf"),
                    asset_type: AssetType::Font,
                },
                RenderOp::DrawText {
                    text: text.into(),
                    rect: UiRect {
                        x: Unit::Px(150.0),
                        y: Unit::Px(20.0),
                        w: Unit::Px(100.0),
                        h: Unit::Px(40.0),
                        anchor: Anchor::TopLeft,
                    },
                    align,
                    font_id: "font".into(),
                    font_size_pt: 9.0,
                    color: 0xFFFFFFFF,
                },
            ])
            .unwrap();
        let drawn = renderer.framebuffer().rgba_u32().iter().enumerate();
        let columns = drawn
            .filter(|(_, pixel)| **pixel != 0)
            .map(|(index, _)| index % 400);
        (columns.clone().min().unwrap(), columns.max().unwrap())
    }

    #[test]
    fn text_wider_than_its_rect_is_cut_to_fit() {
        for align in [TextAlign::Left, TextAlign::Center, TextAlign::Right] {
            for text in ["W".repeat(60), "A phone with a very long name".into(), "\u{e9}".repeat(200)] {
                let (first, last) = draw_in_rect(&text, align);
                assert!(first >= 150 && last < 250, "{align:?} {text}: {first}..={last}");
                // Most of the rect is used
                assert!(last - first > 75, "{align:?} {text}: {first}..={last}");
            }
        }
    }
}
