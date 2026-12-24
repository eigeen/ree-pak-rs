use super::*;

impl Archive {
    /// Stream native-format mip data, without expanding block-compressed pixels to RGBA.
    pub(crate) fn write_dds(
        &self,
        id: NodeId,
        out: &mut impl std::io::Write,
        progress: &crate::ExportProgress,
    ) -> std::io::Result<()> {
        use ddsfile::{AlphaMode, Caps2, D3D10ResourceDimension, DxgiFormat, Header, Header10};
        use num_traits::FromPrimitive;
        use std::io::Error;

        let base = self.read_tex(id).map_err(Error::other)?;
        let stream = if base.header.has_streaming() {
            self.streamed_copy(id)
                .map(|n| self.read_tex(n))
                .transpose()
                .map_err(Error::other)?
        } else {
            None
        };
        let top = stream
            .as_ref()
            .filter(|t| t.header.width > base.header.width || t.header.height > base.header.height)
            .unwrap_or(&base);
        let h = &top.header;
        let images = top.image_count();
        let format = DxgiFormat::from_u32(h.format as u32).ok_or_else(|| Error::other("Unknown DXGI format"))?;
        if images == 0 || top.mip_count() == 0 || h.width == 0 || h.height == 0 {
            return Err(Error::other("Empty texture"));
        }
        if top.mip_count() > h.width.max(h.height).ilog2() as usize + 1 || base.mip_count() > 16 {
            return Err(Error::other("Invalid mip count"));
        }
        // Streamed parts can hold just the highest levels, or the whole chain.
        let mut levels: Vec<_> = (0..top.mip_count()).map(|level| (top, level)).collect();
        if (h.width > base.header.width || h.height > base.header.height)
            && top.image_count() == base.image_count()
            && h.format as u32 == base.header.format as u32
        {
            let last = h.mip_size(top.mip_count() - 1);
            if last != (1, 1) {
                let next = (1.max(last.0 / 2), 1.max(last.1 / 2));
                if let Some(first) = (0..base.mip_count()).find(|&level| base.header.mip_size(level) == next) {
                    levels.extend((first..base.mip_count()).map(|level| (&base, level)));
                }
            }
        }
        let cube = h.cubemap_marker != 0 && images % 6 == 0;
        let caps = cube.then_some(Caps2::CUBEMAP | Caps2::CUBEMAP_ALLFACES);
        let header = Header::new_dxgi(
            h.height.into(),
            h.width.into(),
            None,
            format,
            Some(levels.len() as u32),
            Some(images as u32),
            caps,
        )
        .map_err(Error::other)?;
        let dx10 = Header10::new(
            format,
            cube,
            D3D10ResourceDimension::Texture2D,
            if cube { images as u32 / 6 } else { images as u32 },
            AlphaMode::Unknown,
        );
        out.write_all(b"DDS ")?;
        header.write(out).map_err(Error::other)?;
        dx10.write(out).map_err(Error::other)?;
        for image in 0..images {
            for &(tex, level) in &levels {
                if progress.is_cancelled() {
                    return Ok(());
                }
                out.write_all(&tex.mip(image, level).map_err(Error::other)?)?;
            }
        }
        Ok(())
    }
}
