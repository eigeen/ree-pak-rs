//! What a file lists, by what its first bytes say it is.
use std::sync::Arc;

use crate::{
    MdfFile, ParseError,
    mdf::{MDF_MAGIC, Parameter},
    motion::{MotionEntry, MotionList},
    msg::{MSG_MAGIC, MsgFile},
    references,
};
use ree_rsz::{Objects, Types};

/// Paths in it are as the engine writes them: without the platform's folder and the version.
pub enum Contents {
    Messages(MsgFile),
    Materials(Vec<Material>),
    Motions(Vec<MotionEntry>),
    /// The objects of a scene, a prefab or user data, `None` without the types to read them by, and the files it names.
    Objects(Option<Objects>, Vec<String>),
    /// The files named in one of any other kind.
    References(Vec<String>),
}

pub struct Material {
    pub name: String,
    pub shader: String,
    /// What the shader uses each for, and its path.
    pub textures: Vec<(String, String)>,
    pub parameters: Vec<Parameter>,
}

impl Contents {
    /// `version` is the number after the file's kind. Without a reader for the file, or when that fails, the files named
    /// in it are what there is. `types` is asked for only when the file holds objects.
    pub fn read(data: Vec<u8>, version: Option<u32>, types: impl FnOnce() -> Option<Arc<Types>>) -> Self {
        if ree_rsz::holds_objects(&data) {
            let references = references(&data);
            let Some(types) = types() else { return Self::Objects(None, references) };
            return match Objects::read(&data, version.unwrap_or(u32::MAX), types) {
                Ok(objects) => Self::Objects(Some(objects), references),
                Err(_) => Self::References(references),
            };
        }
        let known = if data.starts_with(&MDF_MAGIC.to_le_bytes()) {
            version.and_then(|version| materials(&data, version).ok()).map(Self::Materials)
        } else {
            match data.get(4..8) {
                Some(MSG_MAGIC) => MsgFile::read(data.clone()).ok().map(Self::Messages),
                Some(b"mlst" | b"mot ") => {
                    let list = MotionList::read(data.clone()).ok().filter(|list| !list.entries().is_empty());
                    list.map(|list| Self::Motions(list.entries().to_vec()))
                }
                _ => None,
            }
        };
        known.unwrap_or_else(|| Self::References(references(&data)))
    }
}

fn materials(data: &[u8], version: u32) -> Result<Vec<Material>, ParseError> {
    let file = MdfFile::read_bytes(data, version)?;
    let materials = file.materials.into_iter().map(|material| {
        Ok(Material {
            parameters: material.header.parameters(data, version)?,
            name: material.header.name,
            shader: material.header.mmtr_path,
            textures: material.textures.into_iter().map(|texture| (texture.texture_type, texture.texture_path)).collect(),
        })
    });
    materials.collect()
}
