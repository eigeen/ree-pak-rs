//! One manifest traversal. A conflict belongs to an output, not the whole session.
use crate::{
    ExportProgress, ExportReport,
    output::{Outputs, check, copy_range},
};
use ree_pak_core::{
    PakFile,
    utf16_hash::Utf16HashExt,
    write::{FileOptions, PakWriter},
};
use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

pub struct Source {
    pub root: PathBuf,
    pub name: String,
    pub count: usize,
    pak: Option<PakFile>,
}
pub struct Item {
    pub source: usize,
    pub hash: u64,
    pub path: Option<String>,
    pub modified: Option<SystemTime>,
    pub size: u64,
    file: Option<PathBuf>,
    entry: usize,
}
pub struct Conflict {
    pub output: usize,
    pub candidates: Vec<usize>,
}
pub struct Plan {
    pub sources: Vec<Source>,
    pub items: Vec<Item>,
    pub conflicts: Vec<Conflict>,
    merged: bool,
}

fn folder(root: &Path, p: &ExportProgress) -> io::Result<(PathBuf, Vec<walkdir::DirEntry>)> {
    // Selecting a subfolder below natives/STM means its whole natives root.
    let start = root
        .ancestors()
        .find(|d| d.file_name().is_some_and(|s| s.eq_ignore_ascii_case("natives")) && d.join("STM").is_dir())
        .unwrap_or(root);
    let mut natives = None;
    let mut files = vec![];
    for entry in walkdir::WalkDir::new(start).sort_by_file_name() {
        check(p)?;
        let entry = entry?;
        let path = entry.path();
        if entry.file_type().is_file() {
            files.push(entry)
        } else if entry.file_type().is_dir()
            && entry.file_name().eq_ignore_ascii_case("STM")
            && let Some(parent) = path.parent()
            && parent.file_name().is_some_and(|s| s.eq_ignore_ascii_case("natives"))
        {
            if natives.is_some() {
                return Err(io::Error::other("Multiple natives/STM roots: select them separately"));
            }
            natives = Some(parent.to_owned());
        }
    }
    // Without a game root retain the selected folder's own name.
    let root = natives.unwrap_or_else(|| root.to_owned());
    files.retain(|f| f.path().starts_with(&root));
    Ok((root, files))
}
fn name(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::other("Missing or invalid source name"))
}
impl Plan {
    pub fn build(paths: &[PathBuf], merged: bool, file_name_hash: bool, p: &ExportProgress) -> io::Result<Self> {
        let mut plan = Self {
            sources: vec![],
            items: vec![],
            conflicts: vec![],
            merged,
        };
        let mut seen = std::collections::HashSet::new();
        for path in paths {
            check(p)?;
            let path = path.canonicalize()?;
            if !seen.insert(path.clone()) {
                continue;
            }
            let source = plan.sources.len();
            let before = plan.items.len();
            let (root, output, pak) = if path.is_file() {
                let pak = PakFile::from_file(File::open(&path)?).map_err(io::Error::other)?;
                for (entry, row) in pak.metadata().entries().iter().enumerate() {
                    check(p)?;
                    plan.items.push(Item {
                        source,
                        hash: row.hash(),
                        path: None,
                        modified: None,
                        size: crate::archive::payload_size(row),
                        file: None,
                        entry,
                    });
                }
                let output = name(&path)?.to_owned();
                if !output.to_ascii_lowercase().ends_with(".pak") {
                    return Err(io::Error::other("Expected a .pak source"));
                }
                (path, output, Some(pak))
            } else {
                let (root, files) = folder(&path, p)?;
                let parent = root
                    .parent()
                    .ok_or_else(|| io::Error::other("Select a folder below the drive root"))?;
                let base = if name(&root)?.eq_ignore_ascii_case("natives") {
                    parent
                } else {
                    &root
                };
                let output = format!("{}.pak", name(base)?);
                for entry in files {
                    let file = entry.path();
                    check(p)?;
                    let rel = file
                        .strip_prefix(parent)
                        .map_err(io::Error::other)?
                        .to_str()
                        .ok_or_else(|| io::Error::other("Invalid path"))?
                        .replace('\\', "/");
                    let stem = name(&file)?.split('.').next().unwrap_or("").trim();
                    let hash = if file_name_hash && stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit()) {
                        u64::from_str_radix(stem, 16).map_err(io::Error::other)?
                    } else {
                        rel.as_str().hash_mixed()
                    };
                    let m = entry.metadata()?;
                    plan.items.push(Item {
                        source,
                        hash,
                        path: Some(rel),
                        modified: m.modified().ok(),
                        size: m.len(),
                        file: Some(entry.into_path()),
                        entry: 0,
                    });
                }
                (root, output, None)
            };
            plan.sources.push(Source {
                root,
                name: output,
                count: plan.items.len() - before,
                pak,
            });
        }
        let mut groups = rustc_hash::FxHashMap::default();
        for (id, item) in plan.items.iter().enumerate() {
            check(p)?;
            let output = if merged { 0 } else { item.source };
            let (first, group) = groups.entry((output, item.hash)).or_insert((id, None));
            if *first == id {
                continue;
            }
            let group = group.get_or_insert_with(|| {
                plan.conflicts.push(Conflict {
                    output,
                    candidates: vec![*first],
                });
                plan.conflicts.len() - 1
            });
            plan.conflicts[*group].candidates.push(id);
        }
        Ok(plan)
    }

    pub fn choices(&self) -> Vec<Option<usize>> {
        self.conflicts.iter().map(|c| c.candidates.last().copied()).collect()
    }

    /// Empty groups produce no file. A fully dropped selection is an error.
    pub fn freeze(&self, dest: &Path, chosen: &[Option<usize>]) -> io::Result<(Outputs, Vec<Vec<usize>>)> {
        let mut keep = vec![true; self.items.len()];
        if chosen.len() != self.conflicts.len() {
            return Err(io::Error::other("Missing conflict decisions"));
        }
        for (c, choice) in self.conflicts.iter().zip(chosen) {
            for &id in &c.candidates {
                keep[id] = Some(id) == *choice
            }
        }
        let mut groups = vec![Vec::new(); if self.merged { 1 } else { self.sources.len() }];
        let inputs: Vec<&Path> = self
            .sources
            .iter()
            .filter(|s| s.pak.is_some())
            .map(|s| s.root.as_path())
            .collect();
        for (id, item) in self.items.iter().enumerate() {
            if keep[id] {
                groups[if self.merged { 0 } else { item.source }].push(id)
            }
        }
        let names = groups.iter().filter(|g| !g.is_empty()).map(|g| {
            let name = if self.merged {
                let first = &self.sources[0];
                if first.pak.is_none()
                    && first
                        .root
                        .file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("natives"))
                {
                    first.name.clone()
                } else {
                    let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
                    format!("merged-{}.pak", now.format("%Y-%m-%dT%H-%M-%S"))
                }
            } else {
                self.sources[self.items[g[0]].source].name.clone()
            };
            (name, g.iter().map(|&i| self.items[i].size).sum())
        });
        let outputs = Outputs::new(dest, names, &inputs)?;
        // Directory entries are already rooted at canonical paths. Only pak
        // inputs need identity checks (including aliased open file handles).
        let mut existing = std::collections::HashSet::new();
        for target in &outputs.files {
            if target.path.try_exists()? {
                existing.insert(target.path.canonicalize()?);
            }
        }
        if !existing.is_empty()
            && self
                .items
                .iter()
                .filter_map(|i| i.file.as_ref())
                .any(|f| existing.contains(f))
        {
            return Err(io::Error::other("Output would replace input"));
        }
        groups.retain(|g| !g.is_empty());
        Ok((outputs, groups))
    }
}
pub struct Pack {
    pub plan: Arc<Plan>,
    pub groups: Vec<Vec<usize>>,
}
impl Pack {
    pub fn run(&self, outputs: &Outputs, p: &ExportProgress, report: &mut ExportReport) {
        let mut buf = vec![0; 1 << 20];
        for (group, target) in self.groups.iter().zip(&outputs.files) {
            if p.is_cancelled() {
                break;
            }
            if target.skip {
                continue;
            }
            let result = (|| {
                let mut temp = tempfile::NamedTempFile::new_in(&outputs.dest)?;
                {
                    let mut out = BufWriter::new(temp.as_file_mut());
                    let mut writer = PakWriter::try_new(&mut out, group.len() as u64).map_err(io::Error::other)?;
                    // Drop panics on unfinished entries. Finalize even on read failure or cancellation.
                    let result = group.iter().try_for_each(|&id| -> io::Result<()> {
                        check(p)?;
                        let item = &self.plan.items[id];
                        let mut input: Box<dyn Read + '_> = match &item.file {
                            Some(path) => Box::new(File::open(path)?),
                            None => {
                                let pak = self.plan.sources[item.source].pak.as_ref().unwrap();
                                Box::new(
                                    pak.open_entry(&pak.metadata().entries()[item.entry])
                                        .map_err(io::Error::other)?,
                                )
                            }
                        };
                        writer
                            .start_file_hash(item.hash, FileOptions::default())
                            .map_err(io::Error::other)?;
                        copy_range(&mut input, &mut writer, item.size, &mut buf, p, true)?;
                        if input.read(&mut [0])? != 0 {
                            return Err(io::Error::other("Input grew during packing"));
                        }
                        Ok(())
                    });
                    let finished = writer.finish();
                    result?;
                    if finished.map_err(io::Error::other)? != group.len() as u64 {
                        return Err(io::Error::other("Incorrect pak entry count"));
                    }
                    out.flush()?;
                }
                target.publish(temp, p)
            })();
            target.record(result, p, report);
        }
    }
}

#[cfg(test)]
mod tests;
