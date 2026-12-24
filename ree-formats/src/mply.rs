//! Meshlet meshes ("MPLY"): small clusters with their own compressed vertices, merged here into one
//! submesh per part and material. Layout after REE-Lib's MplyMeshFile
//! (https://github.com/kagenocookie/RE-Engine-Lib, MIT License, Copyright (c) 2025 shadowcookie).
use crate::mesh::{MeshSerializerVersion, dequantize_normal, is_outline, read_color, read_half2, read_tangent};
use crate::{
    Detail,
    model::{PreviewBounds, PreviewMaterial, PreviewModel, PreviewSubmesh, Skin},
    read::{ParseError, ParseResult, Reader},
    skeleton::{Skeleton, bones_per_weight, read_weights},
};

pub const MPLY_MAGIC: u32 = 0x594c_504d;

// Bits shared by every version of a cluster's flags.
const UNIFORM_NORMAL: u32 = 1 << 0;
const UNIFORM_UV0: u32 = 1 << 1;
const UNIFORM_COLOR: u32 = 1 << 4;
const HAS_COLOR: u32 = 1 << 8;
/// The second and third UV sets: the bit that says a cluster has it, and that its vertices share one.
const MORE_UVS: [(u32, u32); 2] = [(1 << 9, 1 << 2), (1 << 10, 1 << 3)];
const POSITION_10_BIT: u32 = 1 << 12;
// Newer versions only.
const SMALL_NORMAL: u32 = 1 << 5;
const HAS_WEIGHTS: u32 = 1 << 6;
const UNIFORM_WEIGHTS: u32 = 1 << 7;
const POSITION_8_BIT: u32 = 1 << 13;
const TANGENT_SIGNS: u32 = 1 << 15;
// The 2024 layout only.
const UNIFORM_WEIGHTS_2024: u32 = 1 << 5;
const SMALL_NORMAL_2024: u32 = 1 << 6;
const HAS_WEIGHTS_2024: u32 = 1 << 11;

struct Header {
    version: MeshSerializerVersion,
    names: u64,
    bones: u64,
    /// Where each bone's name is among the names.
    bone_names: u64,
    name_count: u16,
    clusters: u64,
    layout: u64,
}
impl Header {
    fn read(file: &Reader<'_>, file_version: u32) -> ParseResult<Self> {
        let version = MeshSerializerVersion::resolve(file.fork_at(4)?.read_u32()?, file_version);
        let old = version == MeshSerializerVersion::Dd2;
        let [name_count, clusters, layout, bones, bone_names, names] = if old {
            [20, 160, 40, 128, 120, 136]
        } else {
            [20, 40, 56, 120, 136, 152]
        };
        let offset = |at| file.fork_at(at)?.read_u64();
        Ok(Self {
            version,
            bone_names: offset(bone_names)?,
            names: offset(names)?,
            bones: offset(bones)?,
            name_count: file.fork_at(name_count)?.read_u16()?,
            clusters: offset(clusters)?,
            layout: offset(layout)?,
        })
    }
    /// The name table holds the materials' names, then the bones'. Clusters index it directly: the file's list of
    /// material indices is not between them, unlike in other meshes.
    fn names(&self, file: &Reader<'_>) -> ParseResult<Vec<String>> {
        let mut names = file.fork_at(self.names)?;
        (0..self.name_count).map(|_| names.read_offset_ascii_string()).collect()
    }
    fn bone_count(&self, file: &Reader<'_>) -> ParseResult<usize> {
        match self.bones {
            0 => Ok(0),
            at => Ok(file.fork_at(at)?.read_u32()? as usize),
        }
    }
}

struct Cluster {
    part: u8,
    material: u8,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    faces: Vec<u8>,
    tangents: Vec<[f32; 4]>,
    more_uvs: [Vec<[f32; 2]>; 2],
    colors: Vec<[u8; 4]>,
    skin: Skin,
}
impl Cluster {
    /// `data` starts at the cluster's level of detail block; alignment counts from there.
    fn read(data: &Reader<'_>, at: u64, version: MeshSerializerVersion, detail: Detail) -> ParseResult<Self> {
        let old = version == MeshSerializerVersion::Dd2;
        let mut r = data.fork_at(at)?;
        let center = r.read_vec3()?;
        let [vertices, faces, material, part] = [r.read_u8()?, r.read_u8()?, r.read_u8()?, r.read_u8()?];
        let vertices = usize::from(vertices);
        // Per axis an offset and a size, of which only the offset moves vertices.
        let mut offset = [0.; 3];
        for axis in &mut offset {
            *axis = f32::from(r.read_u16()?) * (1. / 65535.) - 0.5;
            r.skip(2)?;
        }
        let flags = r.read_u32()?;
        let has = |bit| flags & bit != 0;

        let faces = r.read_bytes(usize::from(faces) * 3)?.to_vec();
        r.align(4)?;
        let (scale, offset) = scaling(flags, offset, old);
        let mut positions = Vec::with_capacity(vertices);
        for _ in 0..vertices {
            let local = if !old && has(POSITION_8_BIT) {
                [r.read_u8()?, r.read_u8()?, r.read_u8()?].map(|v| (f32::from(v) * (1. / 255.) - 0.5) / 256.)
            } else if has(POSITION_10_BIT) {
                let v = r.read_u32()?;
                [v, v >> 10, v >> 20].map(|v| ((v & 0x3ff) as f32 / 1023. - 0.5) / 64.)
            } else {
                [r.read_u16()?, r.read_u16()?, r.read_u16()?].map(|v| f32::from(v) / 65535. - 0.5)
            };
            positions.push(std::array::from_fn(|i| (local[i] + offset[i]) * scale + center[i]));
        }
        r.align(4)?;

        let small = has(if old { SMALL_NORMAL_2024 } else { SMALL_NORMAL });
        let normal = |r: &mut Reader<'_>| {
            let normal = dequantize_normal(r)?;
            Ok((normal, if small { None } else { Some(read_tangent(r)?) }))
        };
        let (normals, tangents): (Vec<_>, Vec<_>) =
            repeated(&mut r, vertices, has(UNIFORM_NORMAL), normal)?.into_iter().unzip();
        if !old && small && has(TANGENT_SIGNS) {
            r.skip(vertices.div_ceil(8))?;
            r.align(4)?;
        }
        let uvs = repeated(&mut r, vertices, has(UNIFORM_UV0), read_half2)?;
        let mut cluster = Self {
            part,
            material,
            positions,
            normals,
            uvs,
            faces,
            tangents: Vec::new(),
            more_uvs: Default::default(),
            colors: Vec::new(),
            skin: Skin::default(),
        };
        if detail == Detail::Full {
            cluster.tangents = tangents.into_iter().flatten().collect();
            for (uvs, (present, uniform)) in cluster.more_uvs.iter_mut().zip(MORE_UVS) {
                if has(present) {
                    *uvs = repeated(&mut r, vertices, has(uniform), read_half2)?;
                }
            }
            let [weights, uniform_weights] =
                if old { [HAS_WEIGHTS_2024, UNIFORM_WEIGHTS_2024] } else { [HAS_WEIGHTS, UNIFORM_WEIGHTS] };
            if has(weights) {
                let per_vertex = bones_per_weight(version);
                cluster.skin.per_vertex = per_vertex;
                for _ in 0..if has(uniform_weights) { 1 } else { vertices } {
                    read_weights(&mut r, per_vertex, &mut cluster.skin)?;
                }
                if has(uniform_weights) {
                    cluster.skin.bones = cluster.skin.bones.repeat(vertices);
                    cluster.skin.weights = cluster.skin.weights.repeat(vertices);
                }
            }
            if has(HAS_COLOR) {
                cluster.colors = repeated(&mut r, vertices, has(UNIFORM_COLOR), read_color)?;
            }
        }
        Ok(cluster)
    }
}
/// Reads one value for each vertex, or a single one they all share.
fn repeated<T: Copy>(
    r: &mut Reader<'_>,
    vertices: usize,
    uniform: bool,
    mut read: impl FnMut(&mut Reader<'_>) -> ParseResult<T>,
) -> ParseResult<Vec<T>> {
    if uniform {
        return Ok(vec![read(r)?; vertices]);
    }
    (0..vertices).map(|_| read(r)).collect()
}
/// The cluster's scale, and its offset in units of that scale.
fn scaling(flags: u32, offset: [f32; 3], old: bool) -> (f32, [f32; 3]) {
    if old {
        let mut scale = 4. * (1u32 << ((flags >> 16) & 0xf)) as f32;
        for (bit, divisor) in [(23, 2.), (20, 4.), (21, 64.), (22, 512.)] {
            if flags & (1 << bit) != 0 {
                scale /= divisor;
            }
        }
        return (scale, [0.; 3]);
    }
    // Two float exponents: the cluster's scale, and that of its offset.
    let [offset_exponent, exponent] = [(flags >> 16) & 0xff, flags >> 24].map(|v| v as i32);
    let ratio = 2f32.powi(offset_exponent - exponent);
    (2f32.powi(exponent - 127), offset.map(|v| v * ratio))
}

/// Reads the most detailed level.
pub fn read(data: &[u8], file_version: u32, detail: Detail) -> ParseResult<PreviewModel> {
    let file = Reader::new(data);
    let header = Header::read(&file, file_version)?;
    let mut names = header.names(&file)?;
    let skeleton = Skeleton::read(&file, header.bones, header.bone_names, &names);
    let skeleton = if detail == Detail::Full { skeleton? } else { skeleton.unwrap_or_default() };
    names.truncate(names.len().saturating_sub(header.bone_count(&file)?));

    // Behind a pointer, two corners with small fields and the level bits come the levels' offsets.
    let level = file.fork_at(header.layout.saturating_add(40))?.read_u32()?;
    let data = file.tail(header.clusters)?;
    let mut offsets = data.fork_at(level.into())?;
    let mut clusters = (0..offsets.read_u32()?)
        .map(|_| Cluster::read(&data, offsets.read_u32()?.into(), header.version, detail))
        .collect::<ParseResult<Vec<_>>>()?;
    if clusters.is_empty() {
        return Err(ParseError::Unsupported("meshlet mesh has no clusters"));
    }
    clusters.sort_by_key(|c| (c.part, c.material));

    let meshes: Vec<_> = clusters
        .chunk_by(|a, b| (a.part, a.material) == (b.part, b.material))
        .map(|clusters| {
            let (part, material) = (clusters[0].part, usize::from(clusters[0].material));
            let material_name = names.get(material).map_or("NO_MATERIAL", String::as_str);
            let mut mesh = PreviewSubmesh {
                name: format!("Group_{part}__{material_name}"),
                outline: is_outline(material_name),
                material_index: material,
                ..Default::default()
            };
            // A part's clusters can differ in what they have; the ones without get plain values.
            let has_tangents = clusters.iter().all(|c| !c.tangents.is_empty());
            let uv_sets = (0..2).filter(|&set| clusters.iter().any(|c| !c.more_uvs[set].is_empty())).last().map_or(0, |set| set + 1);
            mesh.more_uvs = vec![Vec::new(); uv_sets];
            let has_colors = clusters.iter().any(|c| !c.colors.is_empty());
            mesh.skin.per_vertex = clusters.iter().map(|c| c.skin.per_vertex).max().unwrap_or(0);
            for cluster in clusters {
                let count = cluster.positions.len();
                if has_tangents {
                    mesh.tangents.extend(&cluster.tangents);
                }
                for (set, uvs) in mesh.more_uvs.iter_mut().enumerate() {
                    uvs.extend(&cluster.more_uvs[set]);
                    uvs.resize(mesh.positions.len() + count, [0.; 2]);
                }
                if has_colors {
                    mesh.colors.extend(&cluster.colors);
                    mesh.colors.resize(mesh.positions.len() + count, [255; 4]);
                }
                mesh.skin.bones.extend(&cluster.skin.bones);
                mesh.skin.weights.extend(&cluster.skin.weights);
                let weights = (mesh.positions.len() + count) * mesh.skin.per_vertex;
                mesh.skin.bones.resize(weights, 0);
                mesh.skin.weights.resize(weights, 0);
                let base = mesh.positions.len() as u32;
                mesh.indices.extend(cluster.faces.iter().map(|&i| base + u32::from(i)));
                mesh.positions.extend(&cluster.positions);
                mesh.normals.extend(&cluster.normals);
                mesh.uvs.extend(&cluster.uvs);
            }
            skeleton.resolve(&mut mesh.skin)?;
            Ok(mesh)
        })
        .collect::<ParseResult<_>>()?;
    Ok(PreviewModel {
        bones: skeleton.bones,
        bounds: PreviewBounds::around(meshes.iter().flat_map(|m| &m.positions)),
        meshes,
        materials: names
            .into_iter()
            .map(|name| PreviewMaterial { name, ..Default::default() })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flags seen in game files, with the scale and offset ratio they stand for.
    #[test]
    fn cluster_scale_and_offset_are_float_exponents() {
        for (flags, scale, ratio) in [
            (0b10000011_10000011u32, 16., 1.),
            (0b10000010_10000011, 8., 2.),
            (0b01111100_01111101, 0.125, 2.),
            (0b01111111_10000010, 1., 8.),
        ] {
            assert_eq!(scaling(flags << 16, [0.5; 3], false), (scale, [0.5 * ratio; 3]), "{flags:b}");
        }
    }
}
