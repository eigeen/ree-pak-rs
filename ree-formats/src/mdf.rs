use crate::model::{AlbedoAlpha, NormalChannels, PreviewMaterial};
use crate::read::{ParseError, ParseResult, Reader};

pub const MDF_MAGIC: u32 = 0x0046_444d;
const ALBEDO_TEXTURE_TYPES: &[(&str, AlbedoAlpha)] = &[
    ("BaseDielectricMap", AlbedoAlpha::Dielectric),
    ("ALBD", AlbedoAlpha::Dielectric),
    ("ALBDmap", AlbedoAlpha::Dielectric),
    ("BackMap", AlbedoAlpha::Unknown),
    ("BaseMetalMap", AlbedoAlpha::Metal),
    ("BaseDielectricMapBase", AlbedoAlpha::Dielectric),
    ("BaseAlphaMap", AlbedoAlpha::Opacity),
    ("BaseShiftMap", AlbedoAlpha::Unknown),
    ("AlbedoMap", AlbedoAlpha::Unknown),
    ("BaseDielectricMapArray", AlbedoAlpha::Dielectric),
];
const NORMAL_TEXTURE_TYPES: &[(&str, NormalChannels)] = &[
    ("NormalRoughnessMap", NormalChannels::Xy),
    ("NormalRoughnessCavityMap", NormalChannels::Yx),
    ("NormalRoughnessOcclusionMap", NormalChannels::Yx),
    ("NormalRoughnessTranslucencyMap", NormalChannels::Yx),
    ("NormalRoughnessAlphaMap", NormalChannels::Yx),
    ("NormalRoughnessHeightMap", NormalChannels::Yx),
    ("base_NRRO_tex", NormalChannels::Yx),
];

/// What the alpha says in an albedo slot; `None` for other slots.
fn albedo_alpha(slot: &str) -> Option<AlbedoAlpha> {
    ALBEDO_TEXTURE_TYPES.iter().find(|(kind, _)| *kind == slot).map(|&(_, alpha)| alpha)
}

#[derive(Debug, Clone)]
pub struct MdfFile {
    pub version: u16,
    pub file_version: u32,
    pub material_flags: u64,
    pub materials: Vec<MaterialData>,
}

impl MdfFile {
    pub fn read_bytes(data: &[u8], file_version: u32) -> ParseResult<Self> {
        let mut reader = Reader::new(data);
        let magic = reader.read_u32()?;
        if magic != MDF_MAGIC {
            return Err(ParseError::InvalidMagic {
                expected: "MDF",
                actual: magic,
            });
        }

        let version = reader.read_u16()?;
        let material_count = usize::from(reader.read_u16()?);
        let material_flags = reader.read_u64()?;

        let mut materials = Vec::with_capacity(material_count);
        for _ in 0..material_count {
            materials.push(MaterialData {
                header: MaterialHeader::read(&mut reader, file_version)?,
                textures: Vec::new(),
            });
        }

        for material in &mut materials {
            if material.header.tex_header_offset == 0 {
                continue;
            }
            let mut tex_reader = reader.fork_at(material.header.tex_header_offset)?;
            for _ in 0..material.header.tex_count.max(0) {
                material
                    .textures
                    .push(TextureBinding::read(&mut tex_reader, file_version)?);
            }
        }

        Ok(Self {
            version,
            file_version,
            material_flags,
            materials,
        })
    }

    /// The textures to show a material with, or `None` for a name this file does not define.
    pub fn preview_material(&self, name: &str) -> Option<PreviewMaterial> {
        let material = self.materials.iter().find(|material| material.name() == name)?;
        let albedo = material.first_texture(albedo_alpha);
        let normal = NORMAL_TEXTURE_TYPES
            .iter()
            .find_map(|&(kind, channels)| Some((material.first_texture(|own| (own == kind).then_some(()))?.0, channels)));
        Some(PreviewMaterial {
            name: name.to_owned(),
            albedo_alpha: albedo.map(|(_, alpha)| alpha).unwrap_or_default(),
            albedo_texture_path: albedo
                .map(|(texture, _)| texture.texture_path.clone())
                .or_else(|| material.fallback_albedo_path())
                .or_else(|| material.plain_albedo_path()),
            normal_texture_path: normal.map(|(texture, _)| texture.texture_path.clone()),
            normal_channels: normal.map(|(_, channels)| channels).unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct MaterialData {
    pub header: MaterialHeader,
    pub textures: Vec<TextureBinding>,
}

impl MaterialData {
    pub fn name(&self) -> &str {
        &self.header.name
    }

    /// The first real texture in a slot that `wanted` knows, with what it says of the slot.
    fn first_texture<T>(&self, wanted: impl Fn(&str) -> Option<T>) -> Option<(&TextureBinding, T)> {
        self.textures
            .iter()
            .filter(|texture| !is_null_texture_path(&texture.texture_path))
            .find_map(|texture| Some((texture, wanted(&texture.texture_type)?)))
    }

    /// A material without a picture of its own names one of the engine's plain textures.
    fn plain_albedo_path(&self) -> Option<String> {
        self.textures
            .iter()
            .find(|texture| {
                albedo_alpha(&texture.texture_type).is_some() && !texture.texture_path.is_empty()
            })
            .map(|texture| texture.texture_path.clone())
    }

    fn fallback_albedo_path(&self) -> Option<String> {
        self.textures
            .iter()
            .find(|texture| {
                !is_null_texture_path(&texture.texture_path)
                    && texture.texture_path.to_ascii_lowercase().contains("_alb")
            })
            .map(|texture| texture.texture_path.clone())
    }
}

#[derive(Debug, Clone)]
pub struct MaterialHeader {
    pub name: String,
    pub name_hash: u32,
    pub params_size: i32,
    pub param_count: i32,
    pub tex_count: i32,
    pub shader_type: i32,
    pub alpha_flags: u32,
    pub param_header_offset: u64,
    pub tex_header_offset: u64,
    pub params_offset: u64,
    pub mmtr_path: String,
}

fn is_null_texture_path(path: &str) -> bool {
    path.is_empty() || path.to_ascii_lowercase().contains("/null")
}

impl MaterialHeader {
    fn read(reader: &mut Reader<'_>, file_version: u32) -> ParseResult<Self> {
        let name_offset = reader.read_u64()?;
        let name = reader.read_utf16_cstr_at(name_offset)?;
        let name_hash = reader.read_u32()?;
        if file_version == 6 {
            reader.skip(8)?;
        }
        let params_size = reader.read_i32()?;
        let param_count = reader.read_i32()?;
        let tex_count = reader.read_i32()?;
        if file_version >= 19 {
            let gpbf_name_count = reader.read_i32()?;
            let gpbf_data_count = reader.read_i32()?;
            if gpbf_name_count != gpbf_data_count {
                return Err(ParseError::Unsupported("MDF GPBF count mismatch"));
            }
        }
        let shader_type = reader.read_i32()?;
        if file_version >= 32 {
            reader.skip(4)?;
        }
        let alpha_flags = reader.read_u32()?;
        if file_version >= 32 {
            reader.skip(8)?;
        }
        if file_version >= 51 {
            reader.skip(8)?;
        }
        let param_header_offset = reader.read_u64()?;
        let tex_header_offset = reader.read_u64()?;
        if file_version >= 19 {
            reader.skip(8)?;
        }
        let params_offset = reader.read_u64()?;
        let mmtr_path = reader.read_offset_utf16_string()?;
        if file_version >= 32 {
            reader.skip(8)?;
        }

        Ok(Self {
            name,
            name_hash,
            params_size,
            param_count,
            tex_count,
            shader_type,
            alpha_flags,
            param_header_offset,
            tex_header_offset,
            params_offset,
            mmtr_path,
        })
    }
}

/// A number or a few that a material sets for its shader.
#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub name: String,
    pub values: Vec<f32>,
}

impl MaterialHeader {
    /// The material's parameters, out of the same file it was read from.
    pub fn parameters(&self, data: &[u8], file_version: u32) -> ParseResult<Vec<Parameter>> {
        let file = Reader::new(data);
        let mut r = file.fork_at(self.param_header_offset)?;
        (0..self.param_count)
            .map(|_| {
                let name = r.read_offset_utf16_string()?;
                r.skip(8)?; // hashes of the name
                let [first, second] = [r.read_u32()?, r.read_u32()?];
                let (offset, count) = if file_version >= 13 { (first, second & 0xffff) } else { (second, first) };
                let mut values = file.fork_at(self.params_offset.saturating_add(offset.into()))?;
                Ok(Parameter { name, values: (0..count).map(|_| values.read_f32()).collect::<ParseResult<_>>()? })
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct TextureBinding {
    pub texture_type: String,
    pub unicode_hash: u32,
    pub ascii_hash: u32,
    pub texture_path: String,
}

impl TextureBinding {
    fn read(reader: &mut Reader<'_>, file_version: u32) -> ParseResult<Self> {
        let texture_type = reader.read_offset_utf16_string()?;
        let unicode_hash = reader.read_u32()?;
        let ascii_hash = reader.read_u32()?;
        let texture_path = reader.read_offset_utf16_string()?;
        if file_version >= 13 {
            reader.skip(8)?;
        }
        Ok(Self {
            texture_type,
            unicode_hash,
            ascii_hash,
            texture_path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MDF: &str =
        "test_files/mhs3/natives/STM/Art/Model/character/ch00/000/0000/ch00_000_0000.mdf2.49";

    #[test]
    #[ignore = "requires local RE Engine MDF fixture files"]
    fn reads_mhs3_mdf_materials_and_textures() {
        let mdf = MdfFile::read_bytes(&std::fs::read(SAMPLE_MDF).expect("fixture"), 49).expect("mdf should parse");

        assert_eq!(mdf.version, 1);
        assert_eq!(mdf.file_version, 49);
        assert_eq!(mdf.materials.len(), 11);
        assert!(mdf.materials.iter().any(|mat| !mat.name().is_empty()));
        assert!(
            mdf.materials
                .iter()
                .flat_map(|mat| &mat.textures)
                .any(|tex| !tex.texture_path.is_empty())
        );

        assert!(
            mdf.materials
                .iter()
                .filter_map(|material| mdf.preview_material(material.name()))
                .any(|material| material.albedo_texture_path.is_some())
        );
    }
}
