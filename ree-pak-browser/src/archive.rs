use std::fs::File;
use std::borrow::Cow;
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ree_pak_core::filename::FileNameTable;
use ree_pak_core::pak::PakEntry;
use ree_pak_core::pakfile::{CloneableFile, PakFile};
use ree_pak_core::utf16_hash::{Utf16HashExt, Utf16LeString};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::query::{PathIndex, TextCache};
use crate::tree::{FileSlot, NodeId, NodeKind, ROOT, Tree, TreeBuilder};
use crate::PakSummary;

/// The core returns stored bytes for plain contiguous entries. Embedded texture
/// compression can make the logical asset larger than this payload.
pub(crate) fn payload_size(entry: &PakEntry) -> u64 {
    if Archive::direct_offset(entry).is_some() {
        entry.compressed_size()
    } else {
        entry.uncompressed_size()
    }
}

impl Archive {
    /// Only a contiguous entry without a codec maps directly to a file range.
    pub(crate) fn direct_offset(entry: &PakEntry) -> Option<u64> {
        use ree_pak_core::pak::{CompressionType, EncryptionType};
        entry.file_offset().filter(|_| {
            entry.compression_type() == CompressionType::None
                && entry.encryption_type() == EncryptionType::None
        })
    }
}

/// Directory that holds files whose path is not in the name table, named by hash.
pub const UNKNOWN_DIR: &str = "_Unknown";

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("Invalid or duplicate pak index")]
    InvalidOrder,
    #[error("failed to open {path}: {source}")]
    Open { path: PathBuf, source: ree_pak_core::PakError },
    #[error("failed to read {path}: {source}")]
    Read { path: String, source: std::io::Error },
    #[error("no file at node {0}")]
    NotAFile(NodeId),
    #[error("failed to read file list: {0}")]
    FileList(#[source] io::Error),
}

pub struct LoadedPak {
    pub path: PathBuf,
    bytes: u64,
    file: PakFile<CloneableFile>,
    legacy_file: Option<CloneableFile>,
}

impl LoadedPak {
    pub fn entry_count(&self) -> usize {
        self.entries().len()
    }

    pub(crate) fn entries(&self) -> &[PakEntry] {
        self.file.metadata().entries()
    }

    pub(crate) fn is_legacy(&self) -> bool {
        self.legacy_file.is_some()
    }

    // V1 stores the length once; this core revision uses a zero compressed length in its reader.
    pub(crate) fn legacy_reader(&self, offset: u64) -> io::Result<Option<CloneableFile>> {
        self.legacy_file.as_ref().map(|file| {
            let mut reader = file.clone();
            reader.seek(SeekFrom::Start(offset))?;
            Ok(reader)
        }).transpose()
    }
}

/// What a listing row or an inspector shows about one node.
#[derive(Debug, Clone, PartialEq)]
pub struct FileInfo {
    pub name: String,
    pub is_dir: bool,
    /// Uncompressed size; for a directory, of every file under it.
    pub size: u64,
    /// For a directory, the files under it; for a file, 1.
    pub file_count: u64,
    /// For a directory, the files and folders directly in it.
    pub child_count: usize,
    /// The pak providing the file (index into [`Archive::paks`]).
    pub pak: Option<u32>,
    pub hash: Option<u64>,
}

/// A set of paks seen as one read-only tree, where a file in a later pak replaces the same file in an earlier one.
pub struct Archive {
    source: Arc<PakSet>,
    tree: Tree,
    by_hash: FxHashMap<u64, NodeId>,
    named_files: usize,
    pub(crate) text_cache: TextCache,
    pub(crate) path_index: OnceLock<PathIndex>,
    pub(crate) motion_files: OnceLock<Vec<NodeId>>,
    pub(crate) searched_files: OnceLock<Vec<NodeId>>,
}

struct PakSet {
    paks: Vec<Arc<LoadedPak>>,
    winners: FxHashMap<u64, FileSlot>,
    summaries: Vec<PakSummary>,
    overridden_entries: Vec<Vec<(u64, u32)>>,
}

impl Archive {
    /// Opens `paths` in load order (see [`crate::discover`]) and names files from `names` when given.
    pub fn open(paths: &[PathBuf], names: Option<&FileNameTable>) -> Result<Self, ArchiveError> {
        let source = Arc::new(PakSet::open(paths)?);
        Ok(Self::build(source, |hash| Some(names?.get_file_name(hash)?.to_string().ok()?.into())))
    }

    /// Opens the paks with an optional streamed file list.
    pub fn open_with_list(paths: &[PathBuf], list: Option<&mut dyn BufRead>) -> Result<Self, ArchiveError> {
        let source = Arc::new(PakSet::open(paths)?);
        match list {
            Some(list) => Self::with_names(source, list),
            None => Ok(Self::build(source, |_| None)),
        }
    }

    /// Reuse open files and names. A subset cannot introduce a new hash.
    pub fn reordered(&self, order: &[u32]) -> Result<Self, ArchiveError> {
        let mut seen = vec![false; self.paks().len()];
        let mut paks = Vec::with_capacity(order.len());
        for &index in order {
            let i = index as usize;
            let pak = self.paks().get(i).ok_or(ArchiveError::InvalidOrder)?;
            if std::mem::replace(&mut seen[i], true) {
                return Err(ArchiveError::InvalidOrder);
            }
            paks.push(pak.clone());
        }
        Ok(Self::build(Arc::new(PakSet::index(paks)), |hash| {
            let id = self.node_of_hash(hash)?;
            matches!(self.tree.get(id).kind, NodeKind::File { named: true, .. }).then(|| self.path(id).into())
        }))
    }

    /// Builds another tree over the same pak handles and winning entries.
    pub fn with_file_list(&self, list: &mut dyn BufRead) -> Result<Self, ArchiveError> {
        Self::with_names(Arc::clone(&self.source), list)
    }

    fn with_names(source: Arc<PakSet>, list: &mut dyn BufRead) -> Result<Self, ArchiveError> {
        let mut text = String::new();
        list.read_to_string(&mut text).map_err(ArchiveError::FileList)?;
        let mut names = read_names(&text, &source.winners);
        Ok(Self::build(source, |hash| names.remove(&hash)))
    }

    fn build<'a>(source: Arc<PakSet>, mut name: impl FnMut(u64) -> Option<Cow<'a, str>>) -> Self {
        let mut builder = TreeBuilder::with_capacity(source.winners.len());
        let mut by_hash = FxHashMap::with_capacity_and_hasher(source.winners.len(), Default::default());
        let mut named_files = 0;
        for (&hash, &slot) in &source.winners {
            let entry = &source.paks[slot.pak as usize].file.metadata().entries()[slot.entry as usize];
            let (path, named) = match name(hash) {
                Some(path) => {
                    named_files += 1;
                    (path, true)
                }
                None => (format!("{UNKNOWN_DIR}/{hash:016X}").into(), false),
            };
            let node = builder.insert_file(&path, slot, payload_size(entry), named);
            by_hash.insert(hash, node);
        }

        Self { source, tree: builder.finish(), by_hash, named_files, text_cache: TextCache::default(), path_index: OnceLock::new(), motion_files: OnceLock::new(), searched_files: OnceLock::new() }
    }

    /// Named and total winning files, independent of how many pak entries were overridden.
    pub fn naming_coverage(&self) -> (usize, usize) {
        (self.named_files, self.source.winners.len())
    }

    pub fn paks(&self) -> &[Arc<LoadedPak>] {
        &self.source.paks
    }

    pub fn root(&self) -> NodeId {
        ROOT
    }

    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        (node != ROOT).then(|| self.tree.node(node).map(|n| n.parent)).flatten()
    }

    pub fn is_dir(&self, node: NodeId) -> bool {
        self.tree.node(node).is_some_and(|n| n.is_dir())
    }

    /// The node's path inside the game (`natives/STM/...`); empty for the root.
    pub fn path(&self, node: NodeId) -> String {
        self.tree.path(node)
    }

    pub fn resolve(&self, path: &str) -> Option<NodeId> {
        self.tree.resolve(path)
    }

    pub fn node_of_hash(&self, hash: u64) -> Option<NodeId> {
        self.by_hash.get(&hash).copied()
    }

    /// Package counts in load order, computed once for the shared pak set.
    pub fn pak_summaries(&self) -> &[PakSummary] {
        &self.source.summaries
    }

    /// Finds earlier providing paks for one hash, newest first.
    pub(crate) fn earlier_entries(&self, pak: u32, hash: u64) -> impl Iterator<Item = (u32, &PakEntry)> {
        self.source.overridden_entries[..pak as usize].iter().enumerate().rev().filter_map(move |(index, entries)| {
            let position = entries.binary_search_by_key(&hash, |&(hash, _)| hash).ok()?;
            Some((index as u32, &self.paks()[index].entries()[entries[position].1 as usize]))
        })
    }

    /// The folders directly under `dir`, by name.
    pub fn folders(&self, dir: NodeId) -> Vec<NodeId> {
        self.tree.folders(dir)
    }

    pub fn info(&self, node: NodeId) -> Option<FileInfo> {
        let n = self.tree.node(node)?;
        Some(match n.kind {
            NodeKind::Dir { file_count, size, ref children } => FileInfo {
                name: n.name.to_string(),
                is_dir: true,
                size,
                file_count,
                child_count: children.len(),
                pak: None,
                hash: None,
            },
            NodeKind::File { slot, size, .. } => FileInfo {
                name: n.name.to_string(),
                is_dir: false,
                size,
                file_count: 1,
                child_count: 0,
                pak: Some(slot.pak),
                hash: Some(self.source.paks[slot.pak as usize].file.metadata().entries()[slot.entry as usize].hash()),
            },
        })
    }

    /// A reader of the file's decompressed contents, decompressing as it is read: a caller streams it to its
    /// destination instead of holding the whole file.
    pub fn reader(&self, node: NodeId) -> Result<impl Read + Send + '_, ArchiveError> {
        let slot = self.tree.node(node).and_then(|n| n.slot()).ok_or(ArchiveError::NotAFile(node))?;
        self.slot_reader(node, slot)
    }

    /// A material may refer to the version beside its mesh even if a patch overrides it.
    pub(crate) fn preferred_slot(&self, node: NodeId, preferred: u32) -> Option<FileSlot> {
        let slot = self.tree.node(node)?.slot()?;
        if slot.pak <= preferred {
            return Some(slot);
        }
        let hash = self.paks()[slot.pak as usize].entries()[slot.entry as usize].hash();
        let entries = &self.source.overridden_entries[preferred as usize];
        Some(match entries.binary_search_by_key(&hash, |e| e.0) {
            Ok(i) => FileSlot { pak: preferred, entry: entries[i].1 },
            Err(_) => slot,
        })
    }

    pub(crate) fn slot_reader(&self, node: NodeId, slot: FileSlot) -> Result<impl Read + Send + '_, ArchiveError> {
        let pak = &self.source.paks[slot.pak as usize];
        let entry = &pak.file.metadata().entries()[slot.entry as usize];
        pak.file
            .open_entry(entry)
            .map_err(|e| ArchiveError::Read { path: self.path(node), source: std::io::Error::other(e) })
    }

    /// Where the file's bytes start in its pak, to read many files in disk order.
    pub(crate) fn disk_order(&self, slot: FileSlot) -> (u32, u64) {
        let entry = &self.source.paks[slot.pak as usize].file.metadata().entries()[slot.entry as usize];
        (slot.pak, entry.offset_raw())
    }

    pub(crate) fn tree(&self) -> &Tree {
        &self.tree
    }
}

impl PakSet {
    fn open(paths: &[PathBuf]) -> Result<Self, ArchiveError> {
        let paks = paths.par_iter().map(|path| open_pak(path).map(Arc::new)).collect::<Result<Vec<_>, _>>()?;
        Ok(Self::index(paks))
    }

    fn index(paks: Vec<Arc<LoadedPak>>) -> Self {
        let mut winners = FxHashMap::default();
        let mut repeated = Vec::new();
        // Index only records displaced by a later pak. The inspector looks up
        // the hash within each earlier pak and assembles its history on demand.
        let mut overridden_entries = vec![Vec::new(); paks.len()];
        for (pak, source) in paks.iter().enumerate() {
            for (entry, item) in source.entries().iter().enumerate() {
                let slot = FileSlot { pak: pak as u32, entry: entry as u32 };
                let hash = item.hash();
                if let Some(previous) = winners.insert(hash, slot) {
                    if previous.pak == slot.pak {
                        repeated.push((slot.pak, hash));
                    } else {
                        overridden_entries[previous.pak as usize].push((hash, previous.entry));
                    }
                }
            }
        }
        for entries in &mut overridden_entries {
            entries.sort_unstable_by_key(|&(hash, _)| hash);
            entries.shrink_to_fit();
        }
        let mut summaries: Vec<_> = paks.iter().enumerate().map(|(index, pak)| PakSummary {
            index: index as u32,
            path: pak.path.clone(),
            name: pak.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            entries: pak.entry_count() as u64,
            provides: 0,
            overridden: pak.entry_count() as u64,
            bytes: pak.bytes,
        }).collect();
        for slot in winners.values() {
            let summary = &mut summaries[slot.pak as usize];
            summary.provides += 1;
            summary.overridden -= 1;
        }
        // Duplicate records in a pak that still wins were not overridden by a later pak.
        for (pak, hash) in repeated {
            if winners[&hash].pak == pak {
                summaries[pak as usize].overridden -= 1;
            }
        }
        Self { paks, winners, summaries, overridden_entries }
    }
}

/// The paths of a list, one a line, by the hashes of files there are.
fn read_names<'a>(list: &'a str, winners: &FxHashMap<u64, FileSlot>) -> FxHashMap<u64, Cow<'a, str>> {
    let lines = list.strip_prefix('\u{feff}').unwrap_or(list).par_lines();
    let paths = lines.filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
    let names = paths.filter_map(|path| {
        let path = if path.contains('\\') { Cow::Owned(path.replace('\\', "/")) } else { Cow::Borrowed(path) };
        let hash = Utf16LeString::new_from_str(&path).hash_mixed();
        winners.contains_key(&hash).then_some((hash, path))
    });
    names.collect::<Vec<_>>().into_iter().collect()
}

fn open_pak(path: &Path) -> Result<LoadedPak, ArchiveError> {
    let open_error = |source| ArchiveError::Open { path: path.to_path_buf(), source };
    let file = File::open(path).map_err(|e| open_error(e.into()))?;
    let bytes = file.metadata().map_err(|e| open_error(e.into()))?.len();
    let source = CloneableFile::new(file).map_err(|e| open_error(e.into()))?;
    let file = PakFile::from_reader(source.clone()).map_err(open_error)?;
    let header = file.metadata().header();
    let legacy_file = ((header.major_version(), header.minor_version()) == (2, 0)).then_some(source);
    Ok(LoadedPak { path: path.to_path_buf(), bytes, file, legacy_file })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use ree_pak_core::write::{FileOptions, PakWriter};

    use super::*;

    pub(crate) fn write_pak(path: &Path, files: &[(&str, &[u8])]) {
        let mut writer = PakWriter::new(File::create(path).unwrap(), files.len() as u64);
        for (name, bytes) in files {
            writer.start_file(*name, FileOptions::default()).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn later_paks_override_and_unnamed_files_go_to_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("re_chunk_000.pak");
        let patch = dir.path().join("re_chunk_000.pak.patch_001.pak");
        write_pak(&base, &[("natives/STM/a.user.2", b"old"), ("natives/STM/b.user.2", b"bb"), ("secret.bin", b"?")]);
        write_pak(&patch, &[("natives/STM/a.user.2", b"new!")]);
        let names = FileNameTable::from_list(["natives/STM/a.user.2", "natives/STM/b.user.2"]).unwrap();

        let archive = Archive::open(&[base, patch], Some(&names)).unwrap();

        let a = archive.resolve("natives/STM/a.user.2").unwrap();
        let mut bytes = Vec::new();
        archive.reader(a).unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"new!");
        assert_eq!(archive.info(a).unwrap().pak, Some(1));
        let stm = archive.resolve("natives/STM").unwrap();
        let listed: Vec<_> = archive.query(&crate::Query::new(crate::QuerySource::Folder(stm), None), crate::SortKey::Name, false).unwrap().nodes.iter().map(|&n| archive.path(n)).collect();
        assert_eq!(listed, ["natives/STM/a.user.2", "natives/STM/b.user.2"]);
        let unknown = archive.resolve(UNKNOWN_DIR).unwrap();
        assert_eq!(archive.info(unknown).unwrap().file_count, 1);
        assert_eq!(archive.info(archive.root()).unwrap().size, 4 + 2 + 1);
    }

    #[test]
    fn streamed_names_build_a_new_snapshot_and_keep_old_exports_readable() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.pak");
        let patch = dir.path().join("patch.pak");
        let name = "natives/STM/模型.tex.1";
        write_pak(&base, &[(name, b"old"), ("unknown.bin", b"other")]);
        write_pak(&patch, &[(name, b"patch")]);
        let original = Archive::open_with_list(&[base, patch], None).unwrap();
        let old_id = original.node_of_hash(name.hash_mixed()).unwrap();
        let old_name = original.info(old_id).unwrap().name;
        let list = format!("\u{feff}# metadata\r\n{0}\r\n{1}\r\n  # comment\r\nunmatched.txt\r\n", name.replace('/', "\\"), name);

        let named = original.with_file_list(&mut list.as_bytes()).unwrap();

        assert_eq!(original.naming_coverage(), (0, 2));
        assert_eq!(named.naming_coverage(), (1, 2));
        assert_eq!(named.path(named.node_of_hash(name.hash_mixed()).unwrap()), name);
        assert!(original.with_file_list(&mut &[0xff][..]).is_err());
        let out = dir.path().join("out");
        let exported = original.export([old_id], &out, &crate::ExportOptions::default(), &crate::ExportProgress::default());
        assert_eq!(exported.files, 1);
        assert_eq!(std::fs::read(out.join(old_name)).unwrap(), b"patch");
    }
}
