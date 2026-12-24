//! Readers of RE Engine files. They take bytes and give plain data: where files come from and how they are shown is up
//! to the caller.
mod contents;
pub mod math;
pub mod mdf;
pub mod mesh;
mod model;
mod mply;
pub mod motion;
pub mod msg;
mod read;
mod references;
mod skeleton;

pub use contents::{Contents, Material};
pub use mdf::MdfFile;
pub use mesh::MeshFile;
pub use model::{AlbedoAlpha, Bone, NormalChannels, PreviewBounds, PreviewMaterial, PreviewModel, PreviewSubmesh, Skin};
pub use read::ParseError;
pub use references::{is_path, references};

/// How much of a mesh to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// What a preview draws.
    Preview,
    /// Also the skeleton's weights, tangents, vertex colors and all UV sets.
    Full,
}

/// Reads the most detailed level of a mesh. Materials come with their names only; an [`MdfFile`] has the rest.
pub fn read_model(mesh: &[u8], version: u32, streaming: Option<&[u8]>, detail: Detail) -> Result<PreviewModel, ParseError> {
    if mesh.starts_with(&mply::MPLY_MAGIC.to_le_bytes()) {
        return mply::read(mesh, version, detail);
    }
    MeshFile::read_bytes_with_streaming(mesh, version, streaming, detail)?.to_preview_model()
}
