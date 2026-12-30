//! A texture of the game with another picture in it.
use ddsfile::{DataFormat, DxgiFormat};
use gdeflate::{CompressionLevel, Compressor};
use image::{RgbaImage, imageops::FilterType};
use image_dds::{Mipmaps, Quality, SurfaceRgba8};
use num_traits::FromPrimitive;
use re_tex::tex::Layout;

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

/// Replace the pixels without changing how this file stores its mip levels.
pub(super) fn with_picture(tex: &Tex, picture: &RgbaImage) -> Result<Vec<u8>, TextureError> {
    let header = &tex.header;
    if tex.image_count() != 1 || header.depth > 1 || header.swizzle_control == 1 {
        return Err(TextureError::Replace(
            "only textures of one plain picture can be replaced".to_owned(),
        ));
    }
    let unwritable = || TextureError::Replace(format!("{} cannot be written", format_name(tex)));
    let stored = DxgiFormat::from_u32(header.format as u32).ok_or_else(unwritable)?;
    let format = image_dds::dds_image_format(&tex.to_dds(1)?).map_err(|_| unwritable())?;
    let indexed = matches!(tex.layout, Layout::GDeflate(_));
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
    if !indexed {
        return Ok(bytes);
    }

    // Mip offsets in the main table refer to unpacked data. The storage table
    // records each level's byte count and offset relative to the end of that table.
    let mut compressor = Compressor::new(CompressionLevel::Level9).map_err(|e| TextureError::Replace(e.to_string()))?;
    let table = tex.mips[0].offset as usize;
    let payload = table + tex.mips.len() * 8;
    let mut output = bytes[..table].to_vec();
    output.resize(payload, 0);
    for (level, entry) in tex.mips.iter().enumerate() {
        let start = entry.offset as usize;
        let raw = &bytes[start..start + entry.uncompressed_size as usize];
        let offset =
            u32::try_from(output.len() - payload).map_err(|_| TextureError::Replace("TEX too large".into()))?;
        let size = append_level(&mut output, &mut compressor, raw)?;
        let at = table + level * 8;
        output[at..at + 4].copy_from_slice(&size.to_le_bytes());
        output[at + 4..at + 8].copy_from_slice(&offset.to_le_bytes());
    }
    Ok(output)
}

/// GDeflate supplies the compressed pages. DirectStorage also needs a tile stream header
/// and a directory whose first word is the final tile's size, not an offset.
fn append_level(output: &mut Vec<u8>, compressor: &mut Compressor, raw: &[u8]) -> Result<u32, TextureError> {
    const TILE: usize = 65536;
    let packed = compressor
        .compress(raw, TILE)
        .map_err(|e| TextureError::Replace(e.to_string()))?;
    let size = 8 + 4 * packed.tiles.len() + packed.bytes.len();
    if size >= raw.len() && !raw.starts_with(&[4, 251]) {
        output.extend_from_slice(raw);
        return Ok(raw.len() as u32);
    }
    let count =
        u16::try_from(packed.tiles.len()).map_err(|_| TextureError::Replace("too many GDeflate tiles".into()))?;
    output.extend([4, 251]);
    output.extend(count.to_le_bytes());
    output.extend((1 | ((raw.len() % TILE) as u32) << 2).to_le_bytes());
    let mut offset = 0u32;
    for (i, tile) in packed.tiles.iter().enumerate() {
        let word = if i == 0 {
            packed.tiles.last().unwrap().compressed_size
        } else {
            offset
        };
        output.extend(word.to_le_bytes());
        offset += tile.compressed_size;
    }
    output.extend_from_slice(&packed.bytes);
    Ok(size as u32)
}
