//! Frozen outputs shared by the packer and sound banks.
use crate::{ExportConflict, ExportFailure, ExportProgress, ExportReport};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

pub struct Outputs {
    pub dest: PathBuf,
    pub files: Vec<Target>,
}
pub struct Target {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub skip: bool,
    replace: bool,
}

pub fn check(p: &ExportProgress) -> io::Result<()> {
    if p.is_cancelled() {
        Err(io::Error::other("Cancelled"))
    } else {
        Ok(())
    }
}

impl Outputs {
    /// The picker supplies an existing directory. Relative names are built by Rust from safe components.
    pub fn new(dest: &Path, names: impl IntoIterator<Item = (String, u64)>, inputs: &[&Path]) -> io::Result<Self> {
        // Keep Win32 paths usable by external decoders that reject verbatim paths.
        let dest = std::path::absolute(dest)?;
        if !dest.is_dir() {
            return Err(io::Error::other("Destination must be a folder"));
        }
        let mut used = std::collections::HashSet::new();
        let mut files = vec![];
        let single = if let [input] = inputs {
            Some(same_file::Handle::from_path(input)?)
        } else {
            None
        };
        let mut existing = std::collections::HashMap::new();
        for (name, size) in names {
            let path = dest.join(&name);
            if !used.insert(name.to_uppercase()) {
                return Err(io::Error::other(format!("Duplicate output: {name}")));
            }
            if path.try_exists()? {
                let handle = same_file::Handle::from_path(&path)?;
                if let Some(input) = &single {
                    if input == &handle {
                        return Err(io::Error::other(format!("Output would replace input: {name}")));
                    }
                } else {
                    existing.insert(handle, name.clone());
                }
            }
            files.push(Target {
                name,
                path,
                size,
                skip: false,
                replace: false,
            });
        }
        if !existing.is_empty() {
            for input in inputs {
                if let Some(name) = existing.get(&same_file::Handle::from_path(input)?) {
                    return Err(io::Error::other(format!("Output would replace input: {name}")));
                }
            }
        }
        if files.is_empty() {
            return Err(io::Error::other("Nothing selected"));
        }
        Ok(Self { dest, files })
    }
    pub fn scan(&self, p: &ExportProgress) -> io::Result<Vec<ExportConflict>> {
        let mut found = vec![];
        for (index, f) in self.files.iter().enumerate() {
            check(p)?;
            match fs::symlink_metadata(&f.path) {
                Ok(m) if m.is_file() => found.push(ExportConflict {
                    node: index as u32,
                    path: f.name.clone(),
                    size: f.size,
                    existing_size: m.len(),
                    existing_modified: m.modified().ok(),
                }),
                Ok(_) => return Err(io::Error::other(format!("Not a regular file: {}", f.name))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(found)
    }
    pub fn decide(&mut self, found: &[ExportConflict], skip: &[u32], p: &ExportProgress) -> io::Result<ExportReport> {
        for c in found {
            self.files[c.node as usize].replace = true;
        }
        for &i in skip {
            let c = found
                .get(i as usize)
                .ok_or_else(|| io::Error::other("Invalid conflict index"))?;
            self.files[c.node as usize].skip = true;
        }
        let mut skipped = 0;
        let mut bytes = 0u64;
        for file in &self.files {
            if file.skip { skipped += 1 } else { bytes = bytes.saturating_add(file.size) }
        }
        p.files_total.store(self.files.len() as u64 - skipped, Relaxed);
        p.bytes_total.store(bytes, Relaxed);
        Ok(ExportReport {
            files: 0,
            bytes: 0,
            failed_count: 0,
            failures: vec![],
            skipped,
            incomplete: vec![],
            cancelled: false,
        })
    }
}

impl Target {
    pub fn publish(&self, temp: tempfile::NamedTempFile, p: &ExportProgress) -> io::Result<u64> {
        let bytes = temp.as_file().metadata()?.len();
        check(p)?;
        crate::export::persist(temp, &self.path, self.replace)?;
        Ok(bytes)
    }
    pub fn record(&self, result: io::Result<u64>, p: &ExportProgress, report: &mut ExportReport) {
        match result {
            Ok(bytes) => {
                report.files += 1;
                report.bytes += bytes;
                p.files_done.fetch_add(1, Relaxed);
            }
            Err(_) if p.is_cancelled() => (),
            Err(e) => {
                report.failed_count += 1;
                if report.failures.len() < 20 {
                    report.failures.push(ExportFailure {
                        path: self.name.clone(),
                        error: e.to_string(),
                    });
                }
            }
        }
    }
}

/// Copy exactly the promised range, observing cancellation even within a multi-GB item.
pub fn copy_range(
    mut reader: impl Read,
    mut writer: impl Write,
    mut size: u64,
    buf: &mut [u8],
    p: &ExportProgress,
    count: bool,
) -> io::Result<()> {
    while size > 0 {
        check(p)?;
        let len = size.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..len])?;
        writer.write_all(&buf[..len])?;
        size -= len as u64;
        if count {
            p.bytes_done.fetch_add(len as u64, Relaxed);
        }
    }
    Ok(())
}
