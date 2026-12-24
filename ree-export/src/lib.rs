//! Models as files other programs open: glTF (`.glb`) and FBX, each a single file with its textures inside.
//! Both are right-handed with Y up and in meters, as the engine's meshes are.
mod fbx;
mod glb;

pub use fbx::write_fbx;
pub use glb::write_glb;

use ree_formats::{PreviewSubmesh, motion::Bound};

/// The pictures of a model's materials, made ready by the caller.
#[derive(Debug, Default)]
pub struct Textures {
    pub images: Vec<TextureImage>,
    /// For each of the model's materials, indices into `images`.
    pub materials: Vec<MaterialTextures>,
}
#[derive(Debug)]
pub struct TextureImage {
    pub name: String,
    pub png: Vec<u8>,
}
#[derive(Debug, Clone, Copy, Default)]
pub struct MaterialTextures {
    pub albedo: Option<usize>,
    /// X, Y and Z in red, green and blue.
    pub normal: Option<usize>,
    /// Roughness in green and metalness in blue, as glTF wants them.
    pub surface: Option<usize>,
    /// Metalness alone, for FBX.
    pub metal: Option<usize>,
    pub is_metallic: bool,
}

/// A motion to go with the model, matched to its bones. Times are in frames.
pub struct Animation {
    pub name: String,
    pub end: f32,
    pub fps: f32,
    pub motion: Bound,
}

/// The whole triangles of a mesh, or `None` when one names a vertex the mesh does not have.
fn triangles(mesh: &PreviewSubmesh) -> Option<&[u32]> {
    let whole = &mesh.indices[..mesh.indices.len() / 3 * 3];
    whole.iter().all(|&index| (index as usize) < mesh.positions.len()).then_some(whole)
}

fn unit([x, y, z]: [f32; 3]) -> [f32; 3] {
    let length = (x * x + y * y + z * z).sqrt();
    if length > 1e-6 { [x / length, y / length, z / length] } else { [0., 0., 1.] }
}
