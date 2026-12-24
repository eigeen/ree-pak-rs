#[derive(Debug, Clone, Default)]
pub struct PreviewModel {
    pub meshes: Vec<PreviewSubmesh>,
    pub materials: Vec<PreviewMaterial>,
    /// The skeleton, parents before children. A preview goes without one that cannot be read.
    pub bones: Vec<Bone>,
    pub bounds: PreviewBounds,
}

#[derive(Debug, Clone, Default)]
pub struct PreviewSubmesh {
    pub name: String,
    pub material_index: usize,
    pub outline: bool,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// Only with [`Detail::Full`](crate::Detail), from here on. The last component is the bitangent's sign.
    pub tangents: Vec<[f32; 4]>,
    /// The second and third UV sets, those the mesh has.
    pub more_uvs: Vec<Vec<[f32; 2]>>,
    pub colors: Vec<[u8; 4]>,
    pub skin: Skin,
}

/// Which bones move each vertex. Empty for a mesh that does not bend.
#[derive(Debug, Clone, Default)]
pub struct Skin {
    /// How many bones each vertex has room for; unused ones weigh 0.
    pub per_vertex: usize,
    /// Indices into the model's bones, `per_vertex` for each vertex.
    pub bones: Vec<u16>,
    pub weights: Vec<u8>,
}

impl Skin {
    /// The bones that move one vertex, heaviest first, their weights adding up to 1. A vertex without weights goes with
    /// the first bone.
    pub fn influences(&self, vertex: usize) -> Vec<(u16, f32)> {
        let own = vertex * self.per_vertex..(vertex + 1) * self.per_vertex;
        let mut found: Vec<(u16, u32)> = Vec::with_capacity(self.per_vertex);
        for (&bone, &weight) in self.bones[own.clone()].iter().zip(&self.weights[own]).filter(|(_, weight)| **weight > 0) {
            match found.iter_mut().find(|(other, _)| *other == bone) {
                Some((_, sum)) => *sum += u32::from(weight),
                None => found.push((bone, weight.into())),
            }
        }
        if found.is_empty() {
            return vec![(0, 1.)];
        }
        found.sort_by_key(|&(_, weight)| std::cmp::Reverse(weight));
        let sum: u32 = found.iter().map(|(_, weight)| weight).sum();
        found.into_iter().map(|(bone, weight)| (bone, weight as f32 / sum as f32)).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    /// From the bone to the model at rest, column by column; `inverse` is the other way.
    pub global: [f32; 16],
    pub inverse: [f32; 16],
}

#[derive(Debug, Clone, Default)]
pub struct PreviewMaterial {
    pub name: String,
    pub albedo_texture_path: Option<String>,
    pub albedo_alpha: AlbedoAlpha,
    pub normal_texture_path: Option<String>,
    pub normal_channels: NormalChannels,
}

/// What the alpha of an albedo texture says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AlbedoAlpha {
    #[default]
    Unknown,
    Opacity,
    /// How much of a metal the surface is.
    Metal,
    /// The opposite.
    Dielectric,
}

/// Where a normal texture keeps its values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum NormalChannels {
    /// X, Y, nothing, roughness.
    #[default]
    Xy,
    /// Roughness, Y, a value of its own (cavity, occlusion, translucency), X.
    Yx,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewBounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub sphere_center: [f32; 3],
    pub sphere_radius: f32,
}

impl PreviewBounds {
    /// The box around the points, and the sphere around that box.
    pub fn around<'a>(points: impl IntoIterator<Item = &'a [f32; 3]>) -> Self {
        let (mut min, mut max) = ([f32::MAX; 3], [f32::MIN; 3]);
        for point in points {
            for axis in 0..3 {
                min[axis] = min[axis].min(point[axis]);
                max[axis] = max[axis].max(point[axis]);
            }
        }
        let half: [f32; 3] = std::array::from_fn(|i| (max[i] - min[i]) / 2.);
        Self {
            min,
            max,
            sphere_center: std::array::from_fn(|i| min[i] + half[i]),
            sphere_radius: half.iter().map(|v| v * v).sum::<f32>().sqrt(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_of_one_bone_join_and_add_up_to_one() {
        let skin = Skin { per_vertex: 4, bones: vec![7, 3, 7, 9, 0, 0, 0, 0], weights: vec![50, 100, 100, 0, 0, 0, 0, 0] };
        assert_eq!(skin.influences(0), [(7, 0.6), (3, 0.4)]);
        assert_eq!(skin.influences(1), [(0, 1.)]);
    }
}
