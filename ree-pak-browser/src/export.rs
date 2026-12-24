//! Exports selected archive nodes using compact jobs and a fixed number of streaming workers.

pub(crate) mod paths;

use std::borrow::Cow;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::SystemTime;

use ree_rsz::{Objects, Types};
use rustc_hash::{FxHashMap, FxHashSet};
use tempfile::Builder;

use crate::archive::Archive;
use crate::contents::{Contents, is_objects_name};
use crate::model::ModelFormat;
use crate::objects::{doubts, write_json};
use crate::texture::is_texture_name;
use crate::tree::{NodeId, NodeKind};

const BUFFER_SIZE: usize = 1 << 20;
const MAX_WORKERS: usize = 8;
const FAILURE_SAMPLES: usize = 20;
/// Limit concurrent texture buffers. A single 4096 × 4096 PNG conversion needs 64 MiB of RGBA.
const MAX_TEXTURE_WORKERS: usize = 4;

/// Counters and cancellation shared by the export and its caller.
#[derive(Debug, Default)]
pub struct ExportProgress {
    pub files_total: AtomicU64,
    pub bytes_total: AtomicU64,
    pub files_done: AtomicU64,
    /// Bytes written so far, including partial output in temporary files.
    pub bytes_done: AtomicU64,
    bytes_committed: AtomicU64,
    skipped: AtomicU64,
    cancelled: AtomicBool,
}

impl ExportProgress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Where the picked items go under the destination.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportLayout {
    /// Each picked item at the destination's top, as a copy of it would be.
    #[default]
    Selection,
    /// Each picked item under the folders it is in within the archive (`natives/STM/...`).
    FullPath,
}

/// What each file is written as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportFormat {
    /// Its bytes as the archive holds them.
    #[default]
    Raw,
    /// Textures only, each as a PNG of its full-size image (`name.png`); other files are left out.
    Png,
    /// Preserve DXGI texture data and copy other files unchanged.
    Dds,
    /// Models only, each as one file with its textures and skeleton (`name.glb`).
    Glb,
    /// The same as FBX (`name.fbx`).
    Fbx,
    /// Scenes, prefabs and user data only, each as JSON (`name.user.json`), read by `ExportOptions::types`.
    Json,
}

#[derive(Clone, Default)]
pub struct ExportOptions {
    pub layout: ExportLayout,
    pub format: ExportFormat,
    /// The types of the game's objects, for JSON.
    pub types: Option<Arc<Types>>,
    /// Also write the files' other parts (`Archive::missing_parts`).
    pub other_parts: bool,
    /// Files left out: nodes of `export_conflicts` the user chose to keep.
    pub skip: FxHashSet<NodeId>,
    /// Existing files the user chose to replace: nodes of `export_conflicts`. Any other file found in a target's place
    /// stays, and its file fails.
    pub replace: FxHashSet<NodeId>,
}

/// An existing file that an export would replace.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportConflict {
    pub node: NodeId,
    /// Relative to the destination.
    pub path: String,
    /// The archive file's size.
    pub size: u64,
    pub existing_size: u64,
    pub existing_modified: Option<SystemTime>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportFailure {
    /// Where the file or directory was to go, relative to the destination.
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    pub files: u64,
    pub bytes: u64,
    pub failed_count: u64,
    pub failures: Vec<ExportFailure>,
    /// Files left as they were at the destination (`ExportOptions::skip`).
    pub skipped: u64,
    /// What written models had to go without, by their place.
    pub incomplete: Vec<ExportFailure>,
    pub cancelled: bool,
}

#[derive(Clone, Copy)]
struct Job {
    offset: u64,
    pak: u32,
    node: NodeId,
    directory: u32,
}

impl Job {
    fn disk_order(self) -> (u32, u64) {
        (self.pak, self.offset)
    }
}

struct Directory {
    node: NodeId,
    parent: u32,
    /// The planned files under it, at any depth.
    files: u64,
}

struct Plan {
    jobs: Vec<Job>,
    directories: Vec<Directory>,
    alias_directories: FxHashSet<u32>,
    bytes: u64,
}

impl Plan {
    /// Counts each folder's files from the jobs, so a skipped file neither makes a folder nor fails with one.
    fn count_files(&mut self) {
        for job in &self.jobs {
            let mut directory = job.directory;
            while directory != 0 {
                let dir = &mut self.directories[directory as usize - 1];
                dir.files += 1;
                directory = dir.parent;
            }
        }
    }
}

#[derive(Default)]
struct Failures {
    count: u64,
    samples: Vec<ExportFailure>,
    incomplete: Vec<ExportFailure>,
}

impl Failures {
    fn record(&mut self, count: u64, relative: &Path, error: io::Error) {
        self.count += count;
        if self.samples.len() < FAILURE_SAMPLES {
            self.samples.push(ExportFailure { path: relative.display().to_string(), error: error.to_string() });
        }
    }

    fn note(&mut self, relative: &Path, missing: Vec<String>) {
        let room = FAILURE_SAMPLES.saturating_sub(self.incomplete.len());
        let path = relative.display().to_string();
        self.incomplete.extend(missing.into_iter().take(room).map(|error| ExportFailure { path: path.clone(), error }));
    }

    fn report(self, progress: &ExportProgress) -> ExportReport {
        ExportReport {
            files: progress.files_done.load(Ordering::Relaxed),
            bytes: progress.bytes_committed.load(Ordering::Relaxed),
            failed_count: self.count,
            failures: self.samples,
            skipped: progress.skipped.load(Ordering::Relaxed),
            incomplete: self.incomplete,
            cancelled: progress.is_cancelled(),
        }
    }
}

impl Archive {
    /// Exports selected siblings. A folder includes its descendants; a complete file replaces an existing one the
    /// user chose to replace (`ExportOptions::replace`), and only then.
    pub fn export(
        &self,
        nodes: impl IntoIterator<Item = NodeId>,
        dest: &Path,
        options: &ExportOptions,
        progress: &ExportProgress,
    ) -> ExportReport {
        let mut failures = Failures::default();
        let Some(mut plan) = self.plan(nodes, options, progress) else {
            return failures.report(progress);
        };
        progress.bytes_total.store(plan.bytes, Ordering::Relaxed);
        progress.files_total.store(plan.jobs.len() as u64, Ordering::Relaxed);

        if progress.is_cancelled() || plan.jobs.is_empty() {
            return failures.report(progress);
        }
        if let Err(error) = fs::create_dir_all(dest) {
            failures.record(plan.jobs.len() as u64, Path::new("."), error);
            return failures.report(progress);
        }
        let directories = self.create_directories(&plan.directories, dest, progress, &mut failures);
        if progress.is_cancelled() {
            return failures.report(progress);
        }
        self.keep_writable_jobs(&mut plan, &directories, options.format, progress, &mut failures);
        if progress.is_cancelled() || plan.jobs.is_empty() {
            return failures.report(progress);
        }

        plan.jobs.sort_unstable_by_key(|job| job.disk_order());
        if progress.is_cancelled() {
            return failures.report(progress);
        }

        let next = AtomicUsize::new(0);
        let failures = Mutex::new(failures);
        let most = if matches!(options.format, ExportFormat::Raw | ExportFormat::Json) { MAX_WORKERS } else { MAX_TEXTURE_WORKERS };
        let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(most).min(plan.jobs.len());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut buffer = vec![0; BUFFER_SIZE];
                    while !progress.is_cancelled() {
                        let Some(job) = plan.jobs.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let node = self.tree().get(job.node);
                        let directory = directories[job.directory as usize].as_ref().expect("writable directory");
                        let mut target = dest.join(directory);
                        target.push(output_name(job.node, &node.name, options.format).as_ref());
                        let replace = options.replace.contains(&job.node);
                        let written = match options.format.for_name(&node.name) {
                            ExportFormat::Raw => self.write_file(job.node, &target, replace, &mut buffer, progress),
                            format => {
                                let mut missing = Vec::new();
                                let written = self.write_converted(job.node, &target, replace, format, options, &mut missing, progress);
                                if !missing.is_empty() && matches!(written, Ok(Some(_))) {
                                    failures.lock().unwrap().note(target.strip_prefix(dest).unwrap_or(&target), missing);
                                }
                                written
                            }
                        };
                        match written {
                            Ok(Some(bytes)) => {
                                progress.bytes_committed.fetch_add(bytes, Ordering::Relaxed);
                                progress.files_done.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(None) => break,
                            Err(error) => failures.lock().unwrap().record(
                                1,
                                target.strip_prefix(dest).unwrap_or(&target),
                                error,
                            ),
                        }
                    }
                });
            }
        });
        failures.into_inner().unwrap().report(progress)
    }

    /// The files at `dest` that exporting `nodes` would replace, in the order the export lists them; `None` once
    /// `progress` is cancelled. A folder that is not there yet holds none, so nothing under it is looked up, and of two
    /// picks that map to one name only the first counts, as in the export.
    pub fn export_conflicts(
        &self,
        nodes: impl IntoIterator<Item = NodeId>,
        dest: &Path,
        options: &ExportOptions,
        progress: &ExportProgress,
    ) -> Option<Vec<ExportConflict>> {
        if !dest.is_dir() {
            return Some(Vec::new());
        }
        let plan = self.plan(nodes, options, progress)?;
        let tree = self.tree();
        let mut directories: Vec<Option<PathBuf>> = Vec::with_capacity(plan.directories.len() + 1);
        directories.push(Some(PathBuf::new()));
        for dir in &plan.directories {
            if progress.is_cancelled() {
                return None;
            }
            let existing = directories[dir.parent as usize]
                .as_ref()
                .map(|parent| parent.join(paths::component(dir.node, &tree.get(dir.node).name).as_ref()))
                .filter(|relative| dest.join(relative).is_dir());
            directories.push(existing);
        }
        let mut names = FxHashSet::default();
        let mut conflicts = Vec::new();
        for job in &plan.jobs {
            if progress.is_cancelled() {
                return None;
            }
            let Some(directory) = &directories[job.directory as usize] else { continue };
            let node = tree.get(job.node);
            let name = output_name(job.node, &node.name, options.format);
            if plan.alias_directories.contains(&job.directory) && !names.insert((job.directory, paths::case_key(&name))) {
                continue;
            }
            let relative = directory.join(name.as_ref());
            // A folder in a file's place fails the export rather than being replaced.
            let Some(existing) = fs::metadata(dest.join(&relative)).ok().filter(|meta| meta.is_file()) else { continue };
            conflicts.push(ExportConflict {
                node: job.node,
                path: relative.display().to_string(),
                size: node.size(),
                existing_size: existing.len(),
                existing_modified: existing.modified().ok(),
            });
        }
        Some(conflicts)
    }

    /// The picked nodes less those inside a picked folder, which brings them along: a folder opened in place can be
    /// selected together with some of its files, and each file goes out once, where its folder puts it.
    pub(crate) fn outermost(&self, nodes: impl IntoIterator<Item = NodeId>) -> Vec<NodeId> {
        let picked: Vec<NodeId> = nodes.into_iter().collect();
        let folders: FxHashSet<NodeId> = picked.iter().copied().filter(|&id| self.is_dir(id)).collect();
        if folders.is_empty() {
            return picked;
        }
        let inside_picked = |id: NodeId| std::iter::successors(self.parent(id), |&dir| self.parent(dir)).any(|dir| folders.contains(&dir));
        picked.into_iter().filter(|&id| !inside_picked(id)).collect()
    }

    fn plan(&self, nodes: impl IntoIterator<Item = NodeId>, options: &ExportOptions, progress: &ExportProgress) -> Option<Plan> {
        let tree = self.tree();
        let mut plan = Plan { jobs: Vec::new(), directories: Vec::new(), alias_directories: FxHashSet::default(), bytes: 0 };
        let mut ancestors = FxHashMap::default();
        let mut skipped = 0;
        let picked = self.outermost(nodes);
        let others = if options.other_parts { self.other_parts(&picked) } else { Vec::new() };
        // At the destination's top both parts of a file would have one name: the streamed ones go in a folder.
        let streamed = |id| self.streaming_folder(id);
        let mixed = options.layout == ExportLayout::Selection
            && (!others.is_empty()
                || picked.iter().any(|&id| streamed(id).is_some()) && picked.iter().any(|&id| streamed(id).is_none()));
        let mut streaming = None;
        let mut top = |id, plan: &mut Plan| match streamed(id).filter(|_| mixed) {
            Some(folder) => *streaming.get_or_insert_with(|| {
                plan.directories.push(Directory { node: folder, parent: 0, files: 0 });
                let directory = plan.directories.len() as u32;
                plan.alias_directories.insert(directory);
                directory
            }),
            None => 0,
        };
        let mut picked = picked.into_iter();
        let mut stack: Vec<(u32, std::slice::Iter<'_, NodeId>)> = Vec::new();
        while !progress.is_cancelled() {
            let (directory, id) = match stack.last_mut() {
                Some((directory, children)) => {
                    let Some(&child) = children.next() else {
                        stack.pop();
                        continue;
                    };
                    (*directory, child)
                }
                None => {
                    let Some(id) = picked.next() else {
                        for parts in &others {
                            let (above, base) = match options.layout {
                                ExportLayout::Selection => (self.parent(parts.root), top(parts.root, &mut plan)),
                                ExportLayout::FullPath => (None, 0),
                            };
                            for &id in &parts.files {
                                let directory = self.ancestor_directories(id, above, base, &mut plan, &mut ancestors);
                                self.plan_file(id, directory, options, &mut plan, &mut skipped);
                            }
                        }
                        progress.skipped.store(skipped, Ordering::Relaxed);
                        plan.count_files();
                        return Some(plan);
                    };
                    let directory = match options.layout {
                        ExportLayout::Selection => top(id, &mut plan),
                        ExportLayout::FullPath => self.ancestor_directories(id, None, 0, &mut plan, &mut ancestors),
                    };
                    (directory, id)
                }
            };
            let Some(node) = tree.node(id) else { continue };
            match &node.kind {
                NodeKind::File { .. } => self.plan_file(id, directory, options, &mut plan, &mut skipped),
                NodeKind::Dir { children, .. } => {
                    plan.directories.push(Directory { node: id, parent: directory, files: 0 });
                    stack.push((plan.directories.len() as u32, children.iter()));
                }
            }
        }
        None
    }

    /// Plans a file to go in `directory`, unless `options` leave it out.
    fn plan_file(&self, id: NodeId, directory: u32, options: &ExportOptions, plan: &mut Plan, skipped: &mut u64) {
        let node = self.tree().get(id);
        let NodeKind::File { slot, size, .. } = &node.kind else { return };
        if options.skip.contains(&id) {
            *skipped += 1;
            return;
        }
        let left_out = match options.format {
            ExportFormat::Raw | ExportFormat::Dds => false,
            ExportFormat::Png => !is_texture_name(&node.name),
            ExportFormat::Glb | ExportFormat::Fbx => !self.is_model(id),
            ExportFormat::Json => !is_objects_name(&node.name),
        };
        if left_out {
            return;
        }
        let (pak, offset) = self.disk_order(*slot);
        plan.jobs.push(Job { offset, pak, node: id, directory });
        plan.bytes = plan.bytes.saturating_add(*size);
        // The destination's top takes picks from any folder (a search's, an outline's), which may share a name.
        if directory == 0 || options.format != ExportFormat::Raw || paths::can_alias(&node.name) {
            plan.alias_directories.insert(directory);
        }
    }

    /// Plans the folders holding `id` in the archive, from under `above` (the root when `None`) down, inside `base`,
    /// once for all the items they hold. Returns the folder `id` goes in.
    fn ancestor_directories(
        &self,
        id: NodeId,
        above: Option<NodeId>,
        base: u32,
        plan: &mut Plan,
        planned: &mut FxHashMap<NodeId, u32>,
    ) -> u32 {
        let root = above.unwrap_or(self.root());
        let chain: Vec<NodeId> =
            std::iter::successors(self.parent(id), |&dir| self.parent(dir)).take_while(|&dir| dir != root).collect();
        let mut directory = base;
        for &dir in chain.iter().rev() {
            let parent = directory;
            directory = *planned.entry(dir).or_insert_with(|| {
                plan.directories.push(Directory { node: dir, parent, files: 0 });
                plan.directories.len() as u32
            });
        }
        directory
    }

    fn create_directories(
        &self,
        plan: &[Directory],
        dest: &Path,
        progress: &ExportProgress,
        failures: &mut Failures,
    ) -> Vec<Option<PathBuf>> {
        let mut directories = Vec::with_capacity(plan.len() + 1);
        directories.push(Some(PathBuf::new()));
        let mut names = FxHashSet::default();
        for dir in plan {
            if progress.is_cancelled() {
                break;
            }
            // A folder whose files are all skipped is left alone.
            if dir.files == 0 {
                directories.push(None);
                continue;
            }
            let Some(parent) = &directories[dir.parent as usize] else {
                directories.push(None);
                continue;
            };
            let node = self.tree().get(dir.node);
            let name = paths::component(dir.node, &node.name);
            let relative = parent.join(name.as_ref());
            if !names.insert((dir.parent, paths::case_key(&name))) {
                failures.record(dir.files, &relative, name_collision());
                directories.push(None);
                continue;
            }
            let target = dest.join(&relative);
            match fs::create_dir(&target) {
                Ok(()) => directories.push(Some(relative)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && target.is_dir() => {
                    directories.push(Some(relative));
                }
                Err(error) => {
                    failures.record(dir.files, &relative, error);
                    directories.push(None);
                }
            }
        }
        directories
    }

    /// Two archive names may map to the same output: the first keeps it, the others fail.
    fn keep_writable_jobs(
        &self,
        plan: &mut Plan,
        directories: &[Option<PathBuf>],
        format: ExportFormat,
        progress: &ExportProgress,
        failures: &mut Failures,
    ) {
        let mut names = FxHashSet::default();
        plan.jobs.retain(|job| {
            if progress.is_cancelled() {
                return false;
            }
            let Some(directory) = &directories[job.directory as usize] else { return false };
            // Ordinary ASCII siblings already have distinct names in the archive tree.
            if !plan.alias_directories.contains(&job.directory) {
                return true;
            }
            let name = output_name(job.node, &self.tree().get(job.node).name, format);
            if names.insert((job.directory, paths::case_key(&name))) {
                return true;
            }
            failures.record(1, &directory.join(name.as_ref()), name_collision());
            false
        });
    }

    fn write_file(
        &self,
        id: NodeId,
        target: &Path,
        replace: bool,
        buffer: &mut [u8],
        progress: &ExportProgress,
    ) -> io::Result<Option<u64>> {
        if progress.is_cancelled() {
            return Ok(None);
        }
        let mut reader = self.reader(id).map_err(io::Error::other)?;
        let expected = self.tree().get(id).size();
        write_checked(&mut reader, target, replace, expected, buffer, progress)
    }

    /// Writes a texture, a model or objects as another format; what they go without is added to `missing`.
    #[allow(clippy::too_many_arguments)]
    fn write_converted(
        &self,
        id: NodeId,
        target: &Path,
        replace: bool,
        format: ExportFormat,
        options: &ExportOptions,
        missing: &mut Vec<String>,
        progress: &ExportProgress,
    ) -> io::Result<Option<u64>> {
        use image::ImageEncoder;

        if progress.is_cancelled() {
            return Ok(None);
        }
        let mut temp = Builder::new().prefix(".ree-pak-").tempfile_in(target.parent().expect("export target parent"))?;
        let mut out = io::BufWriter::new(temp.as_file_mut());
        let model = match format {
            ExportFormat::Glb => Some(ModelFormat::Glb),
            ExportFormat::Fbx => Some(ModelFormat::Fbx),
            _ => None,
        };
        if let Some(model) = model {
            match self.write_model(id, model, None, &mut out, progress) {
                Ok(found) => *missing = found,
                Err(_) if progress.is_cancelled() => return Ok(None),
                Err(error) => return Err(error),
            }
        } else if format == ExportFormat::Dds {
            self.write_dds(id, &mut out, progress)?;
        } else if format == ExportFormat::Json {
            let objects = self.objects(id, options.types.clone())?;
            write_json(&objects, &mut out)?;
            let (_, unread) = doubts(&objects);
            if unread > 0 {
                missing.push(format!("{unread} of {} objects could not be read", objects.len()));
            }
        } else {
            let texture = self.texture(id, u32::MAX).map_err(io::Error::other)?;
            if progress.is_cancelled() {
                return Ok(None);
            }
            image::codecs::png::PngEncoder::new(&mut out)
                .write_image(&texture.rgba, texture.pixel_width, texture.pixel_height, image::ExtendedColorType::Rgba8)
                .map_err(io::Error::other)?;
        }
        out.flush()?;
        drop(out);
        progress.bytes_done.fetch_add(self.tree().get(id).size(), Ordering::Relaxed);
        if progress.is_cancelled() {
            return Ok(None);
        }
        let written = temp.as_file().metadata()?.len();
        persist(temp, target, replace)?;
        Ok(Some(written))
    }
}

impl Archive {
    fn objects(&self, id: NodeId, types: Option<Arc<Types>>) -> io::Result<Arc<Objects>> {
        match self.contents(id, || types)? {
            Contents::Objects(Some(objects), _) => Ok(objects),
            _ => Err(io::Error::other("its objects could not be read")),
        }
    }
}

pub(crate) fn persist(temp: tempfile::NamedTempFile, target: &Path, replace: bool) -> io::Result<()> {
    if replace {
        temp.persist(target).map_err(|error| error.error)?;
    } else {
        temp.persist_noclobber(target).map_err(|error| error.error)?;
    }
    Ok(())
}

impl ExportFormat {
    fn for_name(self, name: &str) -> Self {
        if self == Self::Dds && !is_texture_name(name) { Self::Raw } else { self }
    }
}

/// The name file `id` is written under.
fn output_name(id: NodeId, name: &str, format: ExportFormat) -> Cow<'_, str> {
    match format.for_name(name) {
        ExportFormat::Raw => paths::component(id, name),
        ExportFormat::Png => Cow::Owned(paths::component(id, &converted_name(name, "tex", "png")).into_owned()),
        ExportFormat::Dds => Cow::Owned(paths::component(id, &converted_name(name, "tex", "dds")).into_owned()),
        ExportFormat::Glb => Cow::Owned(paths::component(id, &converted_name(name, "mesh", "glb")).into_owned()),
        ExportFormat::Fbx => Cow::Owned(paths::component(id, &converted_name(name, "mesh", "fbx")).into_owned()),
        // The kind stays: a scene and a prefab can share a name.
        ExportFormat::Json => {
            let kind = crate::file_kind(name);
            Cow::Owned(paths::component(id, &converted_name(name, kind, &format!("{}.json", kind.to_ascii_lowercase()))).into_owned())
        }
    }
}

/// `logo.tex.251211553` as `logo.png`.
fn converted_name(name: &str, kind: &str, extension: &str) -> String {
    let parts: Vec<&str> = name.split('.').collect();
    let stem = parts.iter().rposition(|part| part.eq_ignore_ascii_case(kind)).map_or(name.len(), |at| parts[..at].join(".").len());
    format!("{}.{extension}", &name[..stem])
}

fn name_collision() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "archive paths map to the same destination name")
}

/// Writes `target` whole or not at all; an existing file is replaced only when `replace` says so.
fn write_checked(
    reader: &mut impl Read,
    target: &Path,
    replace: bool,
    expected: u64,
    buffer: &mut [u8],
    progress: &ExportProgress,
) -> io::Result<Option<u64>> {
    if progress.is_cancelled() {
        return Ok(None);
    }
    let parent = target.parent().expect("export target parent");
    let mut temp = Builder::new().prefix(".ree-pak-").tempfile_in(parent)?;
    let mut written = 0;
    while !progress.is_cancelled() {
        let read = match reader.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        written += read as u64;
        if written > expected {
            break;
        }
        temp.write_all(&buffer[..read])?;
        progress.bytes_done.fetch_add(read as u64, Ordering::Relaxed);
    }
    if progress.is_cancelled() {
        return Ok(None);
    }
    if written != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("expected {expected} bytes, read {written}")));
    }
    if progress.is_cancelled() {
        return Ok(None);
    }
    persist(temp, target, replace)?;
    Ok(Some(written))
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Write;

    use ree_pak_core::filename::FileNameTable;
    use ree_pak_core::write::{FileOptions, PakWriter};

    use super::*;

    fn open_pak(dir: &Path, files: &[(&str, &[u8])]) -> Archive {
        let pak = dir.join("re_chunk_000.pak");
        let mut writer = PakWriter::new(File::create(&pak).unwrap(), files.len() as u64);
        for &(name, bytes) in files {
            writer.start_file(name, FileOptions::default()).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        let names = FileNameTable::from_list(files.iter().map(|(name, _)| name)).unwrap();
        Archive::open(&[pak], Some(&names)).unwrap()
    }

    #[test]
    fn exports_folders_recursively_and_replaces_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(
            dir.path(),
            &[("natives/STM/ui/a.tex.1", b"aaaa"), ("natives/STM/ui/deep/b.tex.1", b"bb"), ("natives/STM/c.msg.2", b"c")],
        );
        let stm = archive.resolve("natives/STM").unwrap();
        let picked = archive.query(&crate::Query::new(crate::QuerySource::Folder(stm), None), crate::SortKey::Name, false).unwrap().nodes;

        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("c.msg.2"), b"old contents").unwrap();
        let progress = ExportProgress::default();
        let replace = [archive.resolve("natives/STM/c.msg.2").unwrap()].into_iter().collect();
        let report = archive.export(picked, &out, &ExportOptions { replace, ..ExportOptions::default() }, &progress);

        assert_eq!(report, ExportReport { files: 3, bytes: 7, failed_count: 0, failures: vec![], skipped: 0, incomplete: vec![], cancelled: false });
        assert_eq!(fs::read(out.join("ui/a.tex.1")).unwrap(), b"aaaa");
        assert_eq!(fs::read(out.join("ui/deep/b.tex.1")).unwrap(), b"bb");
        assert_eq!(fs::read(out.join("c.msg.2")).unwrap(), b"c");
        assert_eq!(progress.bytes_total.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn cancelled_write_advances_progress_without_adding_bytes_to_the_report() {
        struct CancelOnSecondRead<'a> {
            progress: &'a ExportProgress,
            sent: bool,
        }

        impl Read for CancelOnSecondRead<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.sent {
                    assert_eq!(self.progress.bytes_done.load(Ordering::Relaxed), 3);
                    self.progress.cancel();
                    return Ok(0);
                }
                self.sent = true;
                buffer[..3].copy_from_slice(b"new");
                Ok(3)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("file.bin");
        fs::write(&target, b"old").unwrap();
        let progress = ExportProgress::default();
        let mut reader = CancelOnSecondRead { progress: &progress, sent: false };
        assert_eq!(write_checked(&mut reader, &target, true, 6, &mut [0; 4], &progress).unwrap(), None);
        let report = Failures::default().report(&progress);
        assert!(report.cancelled);
        assert_eq!(report.bytes, 0);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn failed_replacement_preserves_a_locked_windows_file() {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("file.bin", b"new")]);
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let target = out.join("file.bin");
        fs::write(&target, b"old").unwrap();
        let lock = OpenOptions::new().read(true).share_mode(1).open(&target).unwrap();

        let file = archive.resolve("file.bin").unwrap();
        let options = ExportOptions { replace: [file].into_iter().collect(), ..ExportOptions::default() };
        let report = archive.export([file], &out, &options, &ExportProgress::default());

        drop(lock);
        assert_eq!((report.files, report.bytes, report.failed_count), (0, 0, 1));
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }

    #[test]
    fn rejects_a_short_entry_without_replacing_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let pak = dir.path().join("short.pak");
        let name = "file.bin";
        let mut writer = PakWriter::new(File::create(&pak).unwrap(), 1);
        writer.start_file(name, FileOptions::default()).unwrap();
        writer.write_all(b"no").unwrap();
        writer.finish().unwrap();
        // The V2 header is 16 bytes and the first entry's uncompressed length starts at byte 24.
        let mut data = fs::read(&pak).unwrap();
        data[40..48].copy_from_slice(&3u64.to_le_bytes());
        fs::write(&pak, data).unwrap();

        let names = FileNameTable::from_list([name]).unwrap();
        let archive = Archive::open(&[pak], Some(&names)).unwrap();
        let id = archive.resolve(name).unwrap();
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let target = out.join(name);
        fs::write(&target, b"old").unwrap();

        let report = archive.export([id], &out, &ExportOptions::default(), &ExportProgress::default());

        assert_eq!((report.files, report.bytes, report.failed_count), (0, 0, 1));
        assert_eq!(report.failures[0].path, name);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }

    #[test]
    fn maps_invalid_windows_components_and_keeps_a_legal_tilde() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("../outside.bin", "~2E~2E/outside.bin"),
            ("./inside.bin", "~2E/inside.bin"),
            ("C:/drive.bin", "C~3A/drive.bin"),
            ("//absolute.bin", "absolute.bin"),
            ("CON.txt", "~43ON.txt"),
            ("bad?.bin", "bad~3F.bin"),
            ("literal~3F.bin", "literal~3F.bin"),
            ("trail. ", "trail~2E~20"),
        ];
        let files: Vec<_> = cases.iter().map(|&(name, _)| (name, &b"ok"[..])).collect();
        let archive = open_pak(dir.path(), &files);
        let out = dir.path().join("out");
        let picked = archive.query(&crate::Query::new(crate::QuerySource::Folder(archive.root()), None), crate::SortKey::Name, false).unwrap().nodes;
        let report = archive.export(picked, &out, &ExportOptions::default(), &ExportProgress::default());

        assert_eq!(report.files, cases.len() as u64);
        assert_eq!(report.failed_count, 0);
        for (_, expected) in cases {
            assert_eq!(fs::read(out.join(expected)).unwrap(), b"ok", "{expected}");
        }
        assert!(!dir.path().join("outside.bin").exists());
    }

    #[test]
    fn a_mapped_file_name_collision_reports_one_failure() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("bad?.bin", b"escaped"), ("bad~3F.bin", b"literal")]);
        let out = dir.path().join("out");
        let escaped = archive.resolve("bad?.bin").unwrap();
        let literal = archive.resolve("bad~3F.bin").unwrap();

        let report = archive.export([escaped, literal], &out, &ExportOptions::default(), &ExportProgress::default());

        assert_eq!((report.files, report.bytes, report.failed_count), (1, 7, 1));
        assert_eq!(report.failures[0].path, "bad~3F.bin");
        assert_eq!(fs::read(out.join("bad~3F.bin")).unwrap(), b"escaped");
    }

    #[test]
    fn a_blocked_directory_reports_once_and_zero_byte_files_count_as_done() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(
            dir.path(),
            &[("blocked/one.bin", b"abc"), ("blocked/sub/two.bin", b"def"), ("empty.bin", b"")],
        );
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("blocked"), b"leave this file").unwrap();
        let progress = ExportProgress::default();
        let picked = archive.query(&crate::Query::new(crate::QuerySource::Folder(archive.root()), None), crate::SortKey::Name, false).unwrap().nodes;

        let report = archive.export(picked, &out, &ExportOptions::default(), &progress);

        assert_eq!(progress.files_total.load(Ordering::Relaxed), 3);
        assert_eq!(progress.files_done.load(Ordering::Relaxed), 1);
        assert_eq!((report.files, report.bytes, report.failed_count), (1, 0, 2));
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].path, "blocked");
        assert_eq!(fs::read(out.join("blocked")).unwrap(), b"leave this file");
        assert!(fs::read(out.join("empty.bin")).unwrap().is_empty());
    }

    #[test]
    fn caps_failure_samples_without_losing_the_failed_file_count() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<_> = (0..25).map(|i| format!("file{i}")).collect();
        let files: Vec<_> = names.iter().map(|name| (name.as_str(), &b"ok"[..])).collect();
        let archive = open_pak(dir.path(), &files);
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        for name in &names {
            fs::create_dir(out.join(name)).unwrap();
        }
        let picked = archive.query(&crate::Query::new(crate::QuerySource::Folder(archive.root()), None), crate::SortKey::Name, false).unwrap().nodes;
        let report = archive.export(picked, &out, &ExportOptions::default(), &ExportProgress::default());

        assert_eq!((report.files, report.bytes, report.failed_count), (0, 0, 25));
        assert_eq!(report.failures.len(), 20);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 25);
    }

    #[test]
    fn full_path_layout_keeps_the_archive_folders_once_for_every_pick() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(
            dir.path(),
            &[("natives/STM/ui/a.tex.1", b"aaaa"), ("natives/STM/ui/deep/b.tex.1", b"bb"), ("natives/STM/c.msg.2", b"c")],
        );
        let picked = [archive.resolve("natives/STM/ui/a.tex.1").unwrap(), archive.resolve("natives/STM/ui/deep").unwrap(), archive.resolve("natives/STM/c.msg.2").unwrap()];
        let out = dir.path().join("out");
        let options = ExportOptions { layout: ExportLayout::FullPath, ..ExportOptions::default() };

        let report = archive.export(picked, &out, &options, &ExportProgress::default());

        assert_eq!((report.files, report.bytes, report.failed_count), (3, 7, 0));
        assert_eq!(fs::read(out.join("natives/STM/ui/a.tex.1")).unwrap(), b"aaaa");
        assert_eq!(fs::read(out.join("natives/STM/ui/deep/b.tex.1")).unwrap(), b"bb");
        assert_eq!(fs::read(out.join("natives/STM/c.msg.2")).unwrap(), b"c");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
    }

    #[test]
    fn other_parts_come_along_in_a_streaming_folder_without_clashing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(
            dir.path(),
            &[
                ("natives/STM/ch/a.tex.1", b"small"),
                ("natives/STM/ch/deep/b.tex.1", b"b"),
                ("natives/STM/ch/c.msg.2", b"c"),
                ("natives/STM/streaming/ch/a.tex.1", b"large a"),
                ("natives/STM/streaming/ch/deep/b.tex.1", b"large b"),
                ("natives/STM/streaming/ch/alone.tex.1", b"no other part"),
            ],
        );
        let node = |path: &str| archive.resolve(path).unwrap();
        let written = |picked: &[NodeId], layout, name: &str| {
            let out = dir.path().join(name);
            let options = ExportOptions { layout, other_parts: true, ..ExportOptions::default() };
            let report = archive.export(picked.iter().copied(), &out, &options, &ExportProgress::default());
            assert_eq!(report.failures, []);
            let mut files: Vec<_> = walkdir::WalkDir::new(&out)
                .into_iter()
                .map(Result::unwrap)
                .filter(|entry| entry.file_type().is_file())
                .map(|entry| entry.path().strip_prefix(&out).unwrap().to_str().unwrap().replace('\\', "/"))
                .collect();
            files.sort();
            files
        };

        let folder = node("natives/STM/ch");
        assert_eq!(archive.missing_parts([folder]).len(), 2);
        assert_eq!(
            written(&[folder], ExportLayout::Selection, "folder"),
            ["ch/a.tex.1", "ch/c.msg.2", "ch/deep/b.tex.1", "streaming/ch/a.tex.1", "streaming/ch/deep/b.tex.1"]
        );
        let streamed = node("natives/STM/streaming/ch/a.tex.1");
        assert_eq!(written(&[streamed], ExportLayout::Selection, "streamed"), ["a.tex.1", "streaming/a.tex.1"]);
        assert_eq!(
            written(&[streamed], ExportLayout::FullPath, "full"),
            ["natives/STM/ch/a.tex.1", "natives/STM/streaming/ch/a.tex.1"]
        );
        // Nothing is left behind when both are picked, or a folder holding both.
        let both = [node("natives/STM/ch/a.tex.1"), streamed];
        assert!(archive.missing_parts(both).is_empty());
        assert_eq!(written(&both, ExportLayout::Selection, "both"), ["a.tex.1", "streaming/a.tex.1"]);
        assert!(archive.missing_parts([node("natives")]).is_empty());
    }

    #[test]
    fn lists_existing_files_and_keeps_the_ones_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("ui/a.bin", b"new a"), ("ui/b.bin", b"new b"), ("ui/sub/c.bin", b"new c"), ("ui/sub/d.bin", b"d")]);
        let ui = archive.resolve("ui").unwrap();
        let out = dir.path().join("out");
        fs::create_dir_all(out.join("ui/sub")).unwrap();
        fs::write(out.join("ui/a.bin"), b"old").unwrap();
        fs::write(out.join("ui/sub/c.bin"), b"old c").unwrap();
        // A folder where a file goes fails the export; it is not a file to replace.
        fs::create_dir(out.join("ui/sub/d.bin")).unwrap();

        let scan = |dest: &Path| archive.export_conflicts([ui], dest, &ExportOptions::default(), &ExportProgress::default()).unwrap();
        assert!(scan(&dir.path().join("missing")).is_empty());
        let conflicts = scan(&out);
        let found: Vec<_> = conflicts.iter().map(|c| (c.path.replace('\\', "/"), c.size, c.existing_size)).collect();
        assert_eq!(found, [("ui/a.bin".to_owned(), 5, 3), ("ui/sub/c.bin".to_owned(), 5, 5)]);
        // Written while the user was answering: no one chose to replace it.
        fs::write(out.join("ui/b.bin"), b"late").unwrap();

        let options = ExportOptions {
            skip: [conflicts[1].node].into_iter().collect(),
            replace: [conflicts[0].node].into_iter().collect(),
            ..ExportOptions::default()
        };
        let progress = ExportProgress::default();
        let report = archive.export([ui], &out, &options, &progress);

        assert_eq!((report.files, report.skipped, report.failed_count), (1, 1, 2));
        assert_eq!(progress.files_total.load(Ordering::Relaxed), 3);
        assert_eq!(fs::read(out.join("ui/a.bin")).unwrap(), b"new a");
        assert_eq!(fs::read(out.join("ui/b.bin")).unwrap(), b"late");
        assert_eq!(fs::read(out.join("ui/sub/c.bin")).unwrap(), b"old c");
    }

    #[test]
    fn picks_from_different_folders_with_one_name_go_out_once() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("a/x.bin", b"from a"), ("b/x.bin", b"from b"), ("b/y/z.bin", b"z")]);
        let picked = [archive.resolve("a/x.bin").unwrap(), archive.resolve("b/x.bin").unwrap()];
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("x.bin"), b"old").unwrap();

        let conflicts = archive.export_conflicts(picked, &out, &ExportOptions::default(), &ExportProgress::default()).unwrap();
        assert_eq!(conflicts.iter().map(|c| c.node).collect::<Vec<_>>(), [picked[0]]);
        let options = ExportOptions { replace: [picked[0]].into_iter().collect(), ..ExportOptions::default() };
        let report = archive.export(picked, &out, &options, &ExportProgress::default());

        assert_eq!((report.files, report.failed_count), (1, 1));
        assert_eq!(fs::read(out.join("x.bin")).unwrap(), b"from a");

        // A folder whose files are all skipped is not made.
        let b = archive.resolve("b").unwrap();
        let z = archive.resolve("b/y/z.bin").unwrap();
        let options = ExportOptions { skip: [picked[1], z].into_iter().collect(), ..ExportOptions::default() };
        let report = archive.export([b], &out, &options, &ExportProgress::default());
        assert_eq!((report.files, report.skipped, report.failed_count), (0, 2, 0));
        assert!(!out.join("b").exists());
    }

    #[test]
    fn a_cancelled_scan_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("ui/a.bin", b"a")]);
        let progress = ExportProgress::default();
        progress.cancel();
        assert!(archive.export_conflicts([archive.resolve("ui").unwrap()], dir.path(), &ExportOptions::default(), &progress).is_none());
    }

    #[test]
    fn a_file_picked_with_its_folder_goes_out_once() {
        let dir = tempfile::tempdir().unwrap();
        let archive = open_pak(dir.path(), &[("ui/icon.bin", b"abc"), ("ui/sub/menu.bin", b"de")]);
        let out = dir.path().join("out");
        let ui = archive.resolve("ui").unwrap();
        let menu = archive.resolve("ui/sub/menu.bin").unwrap();

        let report = archive.export([menu, ui], &out, &ExportOptions::default(), &ExportProgress::default());

        assert_eq!((report.files, report.bytes, report.failed_count), (2, 5, 0));
        assert_eq!(fs::read(out.join("ui/sub/menu.bin")).unwrap(), b"de");
        assert!(!out.join("menu.bin").exists());
    }
}
