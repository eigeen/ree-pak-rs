//! Resolve resources against the same pak as the mesh, then the newest available overlay.
use crate::{Archive, ExportProgress, NodeId, output::check, tree::FileSlot};
use ree_formats::{Detail, MdfFile, PreviewMaterial, PreviewModel};
use rustc_hash::FxHashMap;
use std::io::{self, Read};

mod export;
mod motion;
pub use export::ModelFormat;
pub use motion::{MotionExport, MotionPick, Motions};

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub path: String,
    pub mip: u32,
}
pub struct Model {
    pub geometry: PreviewModel,
    pub textures: Vec<Image>,
    pub albedo: Vec<Option<usize>>,
    pub texture_errors: Vec<Option<String>>,
}
#[derive(Clone, Copy)]
struct Resource {
    node: NodeId,
    slot: FileSlot,
    version: u32,
}
fn parts<'a>(path: &'a str, kind: &str) -> Option<(&'a str, u32)> {
    let (base, ver) = path.rsplit_once(kind)?;
    Some((base, ver.split('.').next()?.parse().ok()?))
}
impl Archive {
    pub fn is_model(&self, id: NodeId) -> bool {
        self.tree()
            .node(id)
            .is_some_and(|n| !n.is_dir() && parts(&n.name.to_ascii_lowercase(), ".mesh.").is_some())
            && !self
                .path(id)
                .split('/')
                .any(|part| part.eq_ignore_ascii_case("streaming"))
    }
    pub fn model(&self, id: NodeId, high: bool, p: &ExportProgress) -> io::Result<Model> {
        let (geometry, mut resources) = self.geometry(id, Detail::Preview, p)?;
        let path = self.path(id).to_ascii_lowercase();
        let mut textures = vec![];
        let mut loaded = FxHashMap::default();
        let mut albedo = vec![];
        let mut texture_errors = vec![];
        for mat in &geometry.materials {
            check(p)?;
            let image = mat
                .albedo_texture_path
                .as_deref()
                .map(|name| {
                    let r = resources
                        .texture(&path, name, high)
                        .ok_or_else(|| format!("Texture not found: {name}"))?;
                    loaded
                        .entry(r.node)
                        .or_insert_with(|| {
                            let image = resources
                                .decode(r, high)
                                .map_err(|e| format!("{}: {e}", self.path(r.node)))?;
                            textures.push(image);
                            Ok::<usize, String>(textures.len() - 1)
                        })
                        .clone()
                })
                .transpose();
            match image {
                Ok(index) => {
                    albedo.push(index);
                    texture_errors.push(None);
                }
                Err(e) => {
                    albedo.push(None);
                    texture_errors.push(Some(e));
                }
            }
        }
        check(p)?;
        Ok(Model {
            geometry,
            textures,
            albedo,
            texture_errors,
        })
    }

    /// The mesh with its materials' names of textures, and where to look for those.
    fn geometry<'a>(&'a self, id: NodeId, detail: Detail, p: &'a ExportProgress) -> io::Result<(PreviewModel, Resources<'a>)> {
        let slot = self
            .tree()
            .node(id)
            .and_then(|n| n.slot())
            .ok_or_else(|| io::Error::other("Missing mesh"))?;
        let path = self.path(id).to_ascii_lowercase();
        let (base, version) = parts(&path, ".mesh.").ok_or_else(|| io::Error::other("Invalid mesh version"))?;
        let mut resources = Resources {
            a: self,
            p,
            preferred: slot.pak,
            dirs: FxHashMap::default(),
        };
        let mesh = resources.bytes(Resource {
            node: id,
            slot,
            version,
        })?;
        let stream = streamed(&path)
            .filter(|v| v != &path)
            .and_then(|v| self.resolve(&v))
            .map(|node| {
                let slot = self
                    .preferred_slot(node, slot.pak)
                    .ok_or_else(|| io::Error::other("Invalid streaming mesh"))?;
                resources.bytes(Resource { node, slot, version })
            })
            .transpose()?;
        check(p)?;
        let mut geometry = ree_formats::read_model(&mesh, version, stream.as_deref(), detail).map_err(io::Error::other)?;
        drop((mesh, stream));
        if geometry.meshes.is_empty() {
            return Err(io::Error::other("No preview geometry"));
        }
        resources.fill_materials(base, &mut geometry.materials)?;
        Ok((geometry, resources))
    }
}

fn streamed(path: &str) -> Option<String> {
    let rest = path.strip_prefix("natives/")?;
    let (platform, name) = rest.split_once('/')?;
    if name.starts_with("streaming/") {
        return Some(path.to_owned());
    }
    Some(format!("natives/{platform}/streaming/{name}"))
}
/// Orders material files for a mesh, nearest first: its own name, the engine's usual endings, then the longest
/// shared start.
fn nearness(mesh: &str, material: &str) -> (usize, usize) {
    let exact = ["", "_mat", "_00", "_a"]
        .iter()
        .position(|end| material.strip_prefix(mesh) == Some(end));
    let shared = mesh.bytes().zip(material.bytes()).take_while(|(a, b)| a == b).count();
    (exact.unwrap_or(4), usize::MAX - shared)
}
struct Resources<'a> {
    a: &'a Archive,
    p: &'a ExportProgress,
    preferred: u32,
    // Lazily index just the directories touched by this model.
    dirs: FxHashMap<String, FxHashMap<String, Vec<Resource>>>,
}
impl Resources<'_> {
    fn bytes(&self, r: Resource) -> io::Result<Vec<u8>> {
        check(self.p)?;
        let mut input = self.a.slot_reader(r.node, r.slot).map_err(io::Error::other)?;
        let entry = &self.a.paks()[r.slot.pak as usize].entries()[r.slot.entry as usize];
        let mut data = Vec::new();
        data.reserve_exact(crate::archive::payload_size(entry).min(crate::inspect::MAX_AHEAD) as usize);
        let mut buf = vec![0; 128 << 10];
        loop {
            check(self.p)?;
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
        }
        Ok(data)
    }
    /// Takes each material from the material file nearest to the mesh by name that defines it: variants of
    /// one item share a folder, and often their materials' names.
    fn fill_materials(&mut self, mesh: &str, materials: &mut [PreviewMaterial]) -> io::Result<()> {
        let (dir, stem) = mesh.rsplit_once('/').unwrap_or(("", mesh));
        let mut names: Vec<_> = self
            .folder(dir)
            .keys()
            .filter_map(|name| name.strip_suffix(".mdf2.").map(str::to_owned))
            .collect();
        names.sort_by_cached_key(|name| (nearness(stem, name), name.clone()));
        let mut missing: Vec<_> = materials.iter_mut().collect();
        for name in names {
            if missing.is_empty() {
                break;
            }
            let Some(file) = self.find(&format!("{dir}/{name}"), ".mdf2.") else {
                continue;
            };
            let Ok(mdf) = MdfFile::read_bytes(&self.bytes(file)?, file.version) else {
                continue;
            };
            missing.retain_mut(|material| match mdf.preview_material(&material.name) {
                Some(found) => {
                    **material = found;
                    false
                }
                None => true,
            });
        }
        Ok(())
    }
    fn find(&mut self, path: &str, kind: &str) -> Option<Resource> {
        let (dir, stem) = path.rsplit_once('/').unwrap_or(("", path));
        let preferred = self.preferred;
        self.folder(dir)
            .get(&format!("{stem}{kind}"))?
            .iter()
            .max_by_key(|r| (r.slot.pak == preferred, r.slot.pak, r.version, r.node))
            .copied()
    }
    /// The folder's textures and material files, by name up to the version.
    fn folder(&mut self, dir: &str) -> &FxHashMap<String, Vec<Resource>> {
        let a = self.a;
        let preferred = self.preferred;
        self.dirs.entry(dir.to_owned()).or_insert_with(|| {
            let mut map = FxHashMap::default();
            if let Some(folder) = a.resolve(dir) {
                for &node in a.tree().children(folder) {
                    if self.p.is_cancelled() {
                        break;
                    }
                    let name = a.tree().get(node).name.to_ascii_lowercase();
                    for suffix in [".tex.", ".mdf2."] {
                        if let Some((base, version)) = parts(&name, suffix)
                            && let Some(slot) = a.preferred_slot(node, preferred)
                        {
                            let group: &mut Vec<Resource> = map.entry(format!("{base}{suffix}")).or_default();
                            group.push(Resource { node, slot, version });
                            break;
                        }
                    }
                }
            }
            map
        })
    }
    fn texture(&mut self, mesh: &str, name: &str, high: bool) -> Option<Resource> {
        let name = name
            .trim()
            .trim_start_matches('@')
            .replace('\\', "/")
            .to_ascii_lowercase();
        let name = name.trim_start_matches('/');
        let name = name.strip_suffix(".tex").unwrap_or(name);
        let mut paths = vec![name.to_owned()];
        if let Some((platform, _)) = mesh.strip_prefix("natives/").and_then(|r| r.split_once('/')) {
            paths.push(format!("natives/{platform}/{name}"));
        }
        if let Some((parent, _)) = mesh.rsplit_once('/') {
            paths.push(format!("{parent}/{name}"))
        }
        let mut streaming: Vec<_> = paths.iter().filter_map(|p| streamed(p)).collect();
        if high {
            std::mem::swap(&mut paths, &mut streaming)
        }
        paths
            .iter()
            .chain(&streaming)
            .find_map(|p| self.find(p, ".tex."))
    }
    fn decode(&self, r: Resource, high: bool) -> io::Result<Image> {
        let path = self.a.path(r.node);
        let tex = re_tex::tex::Tex::from_bytes(self.bytes(r)?).map_err(io::Error::other)?;
        let mip = if !high && path.split('/').any(|s| s.eq_ignore_ascii_case("streaming")) {
            2.min(tex.mip_count().saturating_sub(1))
        } else {
            0
        };
        let image = tex.to_rgba_image(mip).map_err(io::Error::other)?;
        Ok(Image {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
            path,
            mip: mip as u32,
        })
    }
}

#[cfg(test)]
mod tests;
