//! Finding motions for a model, and what playing them takes.
use super::{ModelFormat, Resources};
use crate::{
    Archive, ExportProgress, ExportReport, NodeId,
    output::Outputs,
};
use ree_formats::{
    Detail, Skin,
    motion::{MotionList, Rig},
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::{
    io::{self, Write},
    path::Path,
};

/// The motions to export with a model: one of a file's, or all of them.
#[derive(Debug, Clone, Copy)]
pub struct MotionPick {
    pub file: NodeId,
    pub index: Option<u32>,
}

/// A motion file read for one model.
pub struct Motions {
    pub list: MotionList,
    pub rig: Rig,
    /// The skin of each of the model's meshes, in their order.
    pub skins: Vec<Skin>,
}

/// A model with motions, to be written to a file.
pub struct MotionExport {
    pub model: NodeId,
    pub motions: MotionPick,
    pub format: ModelFormat,
}

impl Archive {
    /// The motion files, those that share the most of the model's ID first: `ch53_000` has its motions under names
    /// with `ch53_000`, or at least `ch53`.
    pub fn motion_files(&self, model: NodeId) -> Vec<NodeId> {
        let ids = ids(&self.path(model).to_ascii_lowercase());
        let mut files: Vec<_> = self
            .motion_files
            .get_or_init(|| self.find_motion_files())
            .iter()
            .map(|&id| {
                let path = self.path(id).to_ascii_lowercase();
                let shared = ids.iter().filter(|own| path.contains(own.as_str())).map(String::len).max();
                (std::cmp::Reverse(shared), path, id)
            })
            .collect();
        files.sort_unstable();
        files.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Every motion file but those without a motion, which are many: each is read to tell.
    fn find_motion_files(&self) -> Vec<NodeId> {
        let nodes = self.tree().nodes.par_iter().enumerate();
        let files = nodes.filter(|(_, node)| !node.is_dir() && is_motion_file(&node.name)).map(|(id, _)| id as NodeId);
        // One that cannot be read stays: opening it says so.
        files.filter(|&file| self.motion_list(file, &ExportProgress::default()).map_or(true, |list| !list.entries().is_empty())).collect()
    }

    pub fn motions(&self, model: NodeId, file: NodeId, p: &ExportProgress) -> io::Result<Motions> {
        let list = self.motion_list(file, p)?;
        let (geometry, _) = self.geometry(model, Detail::Full, p)?;
        Ok(Motions { list, rig: Rig::new(&geometry.bones), skins: geometry.meshes.into_iter().map(|mesh| mesh.skin).collect() })
    }

    pub(crate) fn motion_list(&self, file: NodeId, p: &ExportProgress) -> io::Result<MotionList> {
        let slot = self.tree().node(file).and_then(|node| node.slot()).ok_or_else(|| io::Error::other("Missing motion file"))?;
        let resources = Resources { a: self, p, preferred: slot.pak, dirs: FxHashMap::default() };
        MotionList::read(resources.bytes(super::Resource { node: file, slot, version: 0 })?).map_err(io::Error::other)
    }
}

impl MotionExport {
    /// The one file this writes into `dest`, called after the model and `motion`.
    pub fn outputs(&self, archive: &Archive, motion: &str, dest: &Path) -> io::Result<Outputs> {
        let node = archive.tree().node(self.model).ok_or_else(|| io::Error::other("Missing mesh"))?;
        let extension = match self.format {
            ModelFormat::Glb => "glb",
            ModelFormat::Fbx => "fbx",
        };
        let model = &node.name[..node.name.to_ascii_lowercase().find(".mesh.").unwrap_or(node.name.len())];
        // Most motions are named after their model already.
        let name = if motion.starts_with(model) { format!("{motion}.{extension}") } else { format!("{model}_{motion}.{extension}") };
        Outputs::new(dest, [(crate::export::paths::component(self.model, &name).into_owned(), node.size())], &[])
    }

    pub fn run(&self, archive: &Archive, outputs: &Outputs, p: &ExportProgress, report: &mut ExportReport) {
        let target = &outputs.files[0];
        if target.skip {
            return;
        }
        let write = || {
            let mut temp = tempfile::Builder::new().prefix(".ree-pak-").tempfile_in(&outputs.dest)?;
            let mut out = io::BufWriter::new(temp.as_file_mut());
            let missing = archive.write_model(self.model, self.format, Some(self.motions), &mut out, p)?;
            out.flush()?;
            drop(out);
            Ok((target.publish(temp, p)?, missing))
        };
        let result = write().map(|(bytes, missing)| {
            report.incomplete.extend(missing.into_iter().map(|error| crate::ExportFailure { path: target.name.clone(), error }));
            bytes
        });
        target.record(result, p, report);
    }
}

fn is_motion_file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".motlist.", ".mot."].iter().any(|kind| super::parts(&name, kind).is_some())
}

/// The IDs in a path like `ch53_000`, letters then groups of digits, each also without its last groups.
fn ids(path: &str) -> Vec<String> {
    let mut found = Vec::new();
    for word in path.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        let mut groups = word.split('_');
        let first = groups.next().unwrap_or_default();
        let letters = first.trim_end_matches(|c: char| c.is_ascii_digit());
        if letters.is_empty() || letters.len() == first.len() || !letters.bytes().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let mut id = first.to_owned();
        found.push(id.clone());
        for group in groups.take_while(|group| !group.is_empty() && group.bytes().all(|c| c.is_ascii_digit())) {
            id = format!("{id}_{group}");
            found.push(id.clone());
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_letters_and_groups_of_digits() {
        assert_eq!(ids("natives/stm/character/ch/ch53_000/ch53_000_01_body.mesh.26"), ["ch53", "ch53_000", "ch53_000_01"]);
        assert!(ids("natives/stm/character/_kit/tops/902/tops_902_bd_m.mesh.26").is_empty());
    }
}
