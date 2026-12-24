//! Textures decoded for a preview: one mip, the largest that fits the size asked for.

use re_tex::tex::{Tex, TexHeader};

use crate::{Archive, ArchiveError, NodeId};
#[cfg(feature = "encode")]
pub use replace::ReplacedTexture;

mod dds;
#[cfg(feature = "encode")]
mod replace;

#[cfg(test)]
mod tests;

/// Bytes of a tex file's start that hold its header.
const HEADER_BYTES: u64 = 64;

/// A texture's mip as straight RGBA, with what the texture is.
#[derive(Debug)]
pub struct Texture {
    /// The full texture's size: its copy under `streaming/` when it has one.
    pub width: u32,
    pub height: u32,
    /// The DXGI format, as `BC7_UNORM_SRGB`.
    pub format: String,
    /// The mip decoded.
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum TextureError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("{0}")]
    Tex(#[from] re_tex::error::Error),
    #[cfg(feature = "encode")]
    #[error("{0}")]
    Replace(String),
}

impl Archive {
    /// Decodes texture `id` at the largest mip within `max` pixels a side. A texture whose full-size mips are in its
    /// copy under `streaming/` decodes from that copy when its own mips are smaller than asked for.
    pub fn texture(&self, id: NodeId, max: u32) -> Result<Texture, TextureError> {
        self.decode(id, max, true)
    }

    /// Decodes texture `id` from its own mips only, at the largest within `max` pixels a side: quick for a thumbnail,
    /// which never needs the full size.
    pub fn thumbnail(&self, id: NodeId, max: u32) -> Result<Texture, TextureError> {
        self.decode(id, max, false)
    }

    fn decode(&self, id: NodeId, max: u32, full_size: bool) -> Result<Texture, TextureError> {
        let tex = self.read_tex(id)?;
        let streamed = (full_size && tex.header.has_streaming()).then(|| self.streamed_copy(id)).flatten();
        let (full_width, full_height) = match streamed {
            Some(copy) => {
                let (header, _) = self.read_start(copy, HEADER_BYTES)?;
                let header = TexHeader::from_reader(&mut header.as_slice())?;
                (header.width as u32, header.height as u32)
            }
            None => (tex.header.width as u32, tex.header.height as u32),
        };
        let own_largest = tex.header.width.max(tex.header.height) as u32;
        let source = match streamed {
            Some(copy) if own_largest < max.min(full_width.max(full_height)) => self.read_tex(copy)?,
            _ => tex,
        };
        let level = source.level_within(max);
        let image = source.to_rgba_image(level)?;
        Ok(Texture {
            width: full_width,
            height: full_height,
            format: format_name(&source),
            pixel_width: image.width(),
            pixel_height: image.height(),
            rgba: image.into_raw(),
        })
    }

    /// Whether file `id` is a texture by its name.
    pub fn is_texture(&self, id: NodeId) -> bool {
        self.tree().node(id).is_some_and(|node| !node.is_dir() && is_texture_name(&node.name))
    }

    fn read_tex(&self, id: NodeId) -> Result<Tex, TextureError> {
        let (bytes, _) = self.read_start(id, u64::MAX)?;
        Ok(Tex::from_bytes(bytes)?)
    }

    /// The same texture under `natives/<platform>/streaming/`, which holds its full-size mips.
    fn streamed_copy(&self, id: NodeId) -> Option<NodeId> {
        self.streaming_folder(id).is_none().then(|| self.other_part(id))?
    }
}

pub(crate) fn is_texture_name(name: &str) -> bool {
    crate::file_kind(name).eq_ignore_ascii_case("tex")
}

/// `Bc7UnormSrgb` as DXGI spells it, `BC7_UNORM_SRGB`: a word starts at a capital that a lowercase letter follows.
fn format_name(tex: &Tex) -> String {
    let debug = format!("{:?}", tex.header.format);
    let chars: Vec<char> = debug.chars().collect();
    let mut name = String::with_capacity(debug.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() && chars.get(i + 1).is_some_and(char::is_ascii_lowercase) {
            name.push('_');
        }
        name.push(c.to_ascii_uppercase());
    }
    name
}
