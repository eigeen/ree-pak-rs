//! What a file lists, with the files it names found in the archive.
use crate::{Archive, NodeId, tree::Tree};
use ree_formats::{
    mdf::Parameter,
    motion::MotionEntry,
    msg::MsgFile,
};
use ree_rsz::{Objects, Types};
use std::{
    io::{self, Read},
    sync::Arc,
};

pub enum Contents {
    Messages(MsgFile),
    Materials(Vec<Material>),
    Motions(Vec<MotionEntry>),
    /// The objects of a scene, a prefab or user data, `None` without the types to read them by, and the files it names.
    Objects(Option<Arc<Objects>>, Vec<Reference>),
    References(Vec<Reference>),
}

pub struct Material {
    pub name: String,
    pub shader: Reference,
    pub textures: Vec<(String, Reference)>,
    pub parameters: Vec<Parameter>,
}

/// A file named in another, by its path without the platform's folder and the version.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub path: String,
    /// Where it is in the archive, if it is.
    pub node: Option<NodeId>,
}

impl Archive {
    /// Whether file `id` has contents of its own to show by its name: more than the files it names.
    pub fn has_contents(&self, id: NodeId) -> bool {
        self.tree().node(id).is_some_and(|node| {
            let kind = crate::file_kind(&node.name).to_ascii_lowercase();
            !node.is_dir() && matches!(kind.as_str(), "user" | "pfb" | "scn" | "msg" | "mdf2" | "motlist" | "mot")
        })
    }

    /// Whether file `id` is a scene, a prefab or user data by its name.
    pub fn is_objects(&self, id: NodeId) -> bool {
        self.tree().node(id).is_some_and(|node| !node.is_dir() && is_objects_name(&node.name))
    }

    /// `types` is asked for the types of the game only when the file holds objects.
    pub fn contents(&self, id: NodeId, types: impl FnOnce() -> Option<Arc<Types>>) -> io::Result<Contents> {
        let mut data = Vec::new();
        self.reader(id).map_err(io::Error::other)?.read_to_end(&mut data)?;
        let own = self.path(id);
        let named = |path: String| self.named(&own, &path);
        Ok(match ree_formats::Contents::read(data, version(&own), types) {
            ree_formats::Contents::Messages(file) => Contents::Messages(file),
            ree_formats::Contents::Motions(motions) => Contents::Motions(motions),
            ree_formats::Contents::Objects(objects, paths) => {
                Contents::Objects(objects.map(Arc::new), paths.into_iter().map(named).collect())
            }
            ree_formats::Contents::References(paths) => Contents::References(paths.into_iter().map(named).collect()),
            ree_formats::Contents::Materials(materials) => {
                let materials = materials.into_iter().map(|material| Material {
                    name: material.name,
                    shader: named(material.shader),
                    textures: material.textures.into_iter().map(|(slot, path)| (slot, named(path))).collect(),
                    parameters: material.parameters,
                });
                Contents::Materials(materials.collect())
            }
        })
    }

    /// `path` as file `from` names it.
    pub fn named(&self, from: &str, path: &str) -> Reference {
        Reference { node: self.resource(from, path), path: path.trim_start_matches('@').to_owned() }
    }

    /// The file a path in file `from` means: under the same platform, with whatever version it has.
    fn resource(&self, from: &str, path: &str) -> Option<NodeId> {
        let platform = from.split('/').nth(1)?;
        let path = path.trim_start_matches('@').replace('\\', "/");
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
        let folder = self.resolve(&format!("natives/{platform}/{folder}"))?;
        let tree: &Tree = self.tree();
        tree.children(folder).iter().copied().find(|&child| {
            let child = &tree.get(child).name;
            child.get(..name.len()).is_some_and(|start| start.eq_ignore_ascii_case(name))
                && child[name.len()..].strip_prefix('.').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
    }
}

pub(crate) fn is_objects_name(name: &str) -> bool {
    ["user", "pfb", "scn"].iter().any(|kind| crate::file_kind(name).eq_ignore_ascii_case(kind))
}

/// The number after a file's kind.
pub(crate) fn version(path: &str) -> Option<u32> {
    path.rsplit('/').next()?.split('.').nth(2)?.parse().ok()
}
