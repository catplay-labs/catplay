//! Optional PNG snapshots of the framebuffer.
use std::{fs::File, io::BufWriter, path::Path};

use catplay_cache::ReclaimableVecError;
use png::{BitDepth, ColorType, Encoder, EncodingError};

use crate::{Canvas, ReclaimableSurface, Surface};

#[derive(Debug, thiserror::Error)]
pub enum SurfaceSaveError {
    #[error("reclaimable backing error: {0}")]
    Reclaimable(#[from] ReclaimableVecError),
    #[error("failed to export PNG: {0}")]
    Png(#[from] EncodingError),
    #[error("expected a .png filename")]
    Extension,
}

impl Surface {
    pub fn save_surface(&self, path: impl AsRef<Path>) -> Result<(), SurfaceSaveError> {
        save(path.as_ref(), self.width, self.height, self.rgba())
    }
}

impl ReclaimableSurface {
    pub fn save_surface(&self, path: impl AsRef<Path>) -> Result<(), SurfaceSaveError> {
        save(path.as_ref(), self.width, self.height, &self.copy_rgba_to_vec()?)
    }
}

fn save(path: &Path, width: i32, height: i32, rgba: &[u8]) -> Result<(), SurfaceSaveError> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err(SurfaceSaveError::Extension);
    }
    let file = File::create(path).map_err(EncodingError::from)?;
    let mut encoder = Encoder::new(BufWriter::new(file), width as u32, height as u32);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_roundtrip_preserves_alpha_and_both_backings() {
        let path = std::env::temp_dir().join(format!("catplay-fb-{}.png", std::process::id()));
        let pixels = [255, 0, 0, 123, 10, 20, 200, 0];
        let check = || {
            let frame = crate::png::decode(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(frame.rgba(), pixels);
            std::fs::remove_file(&path).unwrap();
        };
        let mut frame = Surface::new(1, 2);
        frame.as_rgba().copy_from_slice(&pixels);
        assert!(matches!(
            frame.save_surface(path.with_extension("jpg")),
            Err(SurfaceSaveError::Extension)
        ));
        frame.save_surface(&path).unwrap();
        check();
        let mut frame = Surface::new_reclaimable(1, 2).unwrap();
        frame.as_rgba().copy_from_slice(&pixels);
        frame
            .into_reclaimable()
            .unwrap()
            .save_surface(&path)
            .unwrap();
        check();
    }
}
