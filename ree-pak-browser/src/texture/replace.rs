//! A texture of the game with another picture in it.
use ddsfile::{DataFormat, DxgiFormat};
use image::{RgbaImage, imageops::FilterType};
use image_dds::{Mipmaps, Quality, SurfaceRgba8};
use num_traits::FromPrimitive;

use super::*;

/// A file to put in the game in place of its own.
pub struct ReplacedTexture {
    /// In the game, `natives/STM/...`.
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

impl Archive {
    /// Texture `id`, and its other part when it has one under `streaming/`, showing `picture` in the size, format and
    /// number of mips they have.
    pub fn replace_texture(&self, id: NodeId, picture: &RgbaImage) -> Result<Vec<ReplacedTexture>, TextureError> {
        [Some(id), self.other_part(id)]
            .into_iter()
            .flatten()
            .map(|id| {
                let tex = self.read_tex(id)?;
                Ok(ReplacedTexture {
                    path: self.path(id),
                    width: tex.header.width.into(),
                    height: tex.header.height.into(),
                    bytes: with_picture(&tex, picture)?,
                })
            })
            .collect()
    }
}

/// `tex` with every mip encoded from `picture`, stored uncompressed.
pub(super) fn with_picture(tex: &Tex, picture: &RgbaImage) -> Result<Vec<u8>, TextureError> {
    let header = &tex.header;
    if tex.image_count() != 1 || header.depth > 1 || header.swizzle_control == 1 {
        return Err(TextureError::Replace("only textures of one plain picture can be replaced".to_owned()));
    }
    let unwritable = || TextureError::Replace(format!("{} cannot be written", format_name(tex)));
    let stored = DxgiFormat::from_u32(header.format as u32).ok_or_else(unwritable)?;
    let format = image_dds::dds_image_format(&tex.to_dds(1)?).map_err(|_| unwritable())?;
    let tex = tex.decompressed()?;
    let mut bytes = tex.as_bytes().to_vec();
    for (level, entry) in tex.mips.iter().enumerate() {
        let (width, height) = header.mip_size(level);
        let mip = image::imageops::resize(picture, width, height, FilterType::Triangle);
        let encoded = SurfaceRgba8::from_image(&mip)
            .encode(format, Quality::Normal, Mipmaps::Disabled)
            .map_err(|error| TextureError::Replace(error.to_string()))?;
        // The rows of the file can have padding.
        let row = tex.mip(0, level)?.len() / height.div_ceil(stored.get_pitch_height()) as usize;
        let start = entry.offset as usize;
        for (index, line) in encoded.data.chunks_exact(row).enumerate() {
            let at = start + index * (entry.scanline_length as usize).max(row);
            bytes[at..at + row].copy_from_slice(line);
        }
    }
    Ok(bytes)
}
