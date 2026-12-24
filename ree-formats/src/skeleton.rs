//! The skeleton block, the same in classic and meshlet meshes, and packed vertex weights.
//! Layout after REE-Lib's MeshFile (https://github.com/kagenocookie/RE-Engine-Lib, MIT License,
//! Copyright (c) 2025 shadowcookie).
use crate::{
    mesh::MeshSerializerVersion,
    model::{Bone, Skin},
    read::{ParseError, ParseResult, Reader},
};

#[derive(Debug, Clone, Default)]
pub(crate) struct Skeleton {
    pub bones: Vec<Bone>,
    /// The bones that vertices are weighted to, by the number vertices use for them.
    weighted: Vec<u16>,
}

impl Skeleton {
    /// `names` holds an index into `strings` for each bone.
    pub fn read(file: &Reader<'_>, at: u64, names: u64, strings: &[String]) -> ParseResult<Self> {
        if at == 0 {
            return Ok(Self::default());
        }
        let mut r = file.fork_at(at)?;
        let (count, weighted) = (r.read_u32()?, r.read_u32()?);
        r.skip(8)?;
        let [hierarchy, _local, global, inverse] = [r.read_u64()?, r.read_u64()?, r.read_u64()?, r.read_u64()?];
        let weighted = (0..weighted).map(|_| r.read_u16()).collect::<ParseResult<Vec<_>>>()?;
        let [mut hierarchy, mut global, mut inverse, mut names] =
            [file.fork_at(hierarchy)?, file.fork_at(global)?, file.fork_at(inverse)?, file.fork_at(names)?];
        let mut bones = Vec::new();
        for index in 0..count as usize {
            hierarchy.skip(2)?;
            let parent = usize::try_from(hierarchy.read_i16()?).ok();
            hierarchy.skip(12)?;
            if parent.is_some_and(|parent| parent >= index) {
                return Err(ParseError::Unsupported("a bone comes before its parent"));
            }
            bones.push(Bone {
                name: strings.get(usize::from(names.read_u16()?)).cloned().unwrap_or_else(|| format!("bone_{index}")),
                parent,
                global: read_matrix(&mut global)?,
                inverse: read_matrix(&mut inverse)?,
            });
        }
        if weighted.iter().any(|&bone| usize::from(bone) >= bones.len()) {
            return Err(ParseError::Unsupported("vertices are weighted to a bone the mesh does not have"));
        }
        Ok(Self { bones, weighted })
    }

    /// Points the weights of vertices at bones, from the numbers the file uses for them.
    pub fn resolve(&self, skin: &mut Skin) -> ParseResult<()> {
        for (bone, &weight) in skin.bones.iter_mut().zip(&skin.weights) {
            *bone = match self.weighted.get(usize::from(*bone)) {
                Some(&found) => found,
                None if weight == 0 => 0,
                None => return Err(ParseError::Unsupported("a vertex is weighted to a missing bone")),
            };
        }
        Ok(())
    }
}

fn read_matrix(r: &mut Reader<'_>) -> ParseResult<[f32; 16]> {
    let mut matrix = [0.; 16];
    for value in &mut matrix {
        *value = r.read_f32()?;
    }
    Ok(matrix)
}

/// How many bones a vertex's 16 bytes of weights hold: some games number them with 10 bits instead of 8.
pub(crate) fn bones_per_weight(version: MeshSerializerVersion) -> usize {
    use MeshSerializerVersion::{MhWilds, Pragmata, Sf6};
    if matches!(version, Sf6 | MhWilds | Pragmata) { 6 } else { 8 }
}

/// Adds one vertex's bones and weights.
pub(crate) fn read_weights(r: &mut Reader<'_>, per_vertex: usize, skin: &mut Skin) -> ParseResult<()> {
    if per_vertex == 6 {
        for _ in 0..2 {
            let packed = r.read_u32()?;
            skin.bones.extend([packed, packed >> 10, packed >> 20].map(|v| (v & 0x3ff) as u16));
        }
    } else {
        skin.bones.extend(r.read_bytes(8)?.iter().map(|&bone| u16::from(bone)));
    }
    skin.weights.extend(&r.read_bytes(8)?[..per_vertex]);
    Ok(())
}
