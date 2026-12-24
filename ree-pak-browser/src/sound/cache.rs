use super::*;
use sha2::{Digest, Sha256};
use std::{fs, time::UNIX_EPOCH};

/// Hold until the player has disposed its source. Readers share a lease, clearing takes it exclusively.
pub struct Preview {
    pub path: PathBuf,
    _lease: File,
}

fn lease(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
}
impl Bank {
    pub fn preview(&self, id: u32, dir: &Path, cli: &Path, p: &ExportProgress) -> io::Result<Preview> {
        check(p)?;
        let e = self
            .entries
            .get(id as usize)
            .ok_or_else(|| io::Error::other("Invalid media index"))?;
        let meta = self.pak.metadata()?;
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let mut key = Sha256::new();
        key.update(self.pak.as_os_str().as_encoded_bytes());
        key.update(format!(":{}:{modified}:{}:{id}:wav-i", meta.len(), self.hash));
        fs::create_dir_all(dir)?;
        let key = format!("{:x}", key.finalize());
        let path = dir.join(format!("{key}.wav"));
        let guard = lease(&path)?;
        guard.lock_shared()?;
        if !path.try_exists()? {
            // A crash leaves the key visible, so cleanup can take the same lease.
            let stage = tempfile::Builder::new()
                .prefix(&format!(".tmp-{key}-"))
                .tempdir_in(dir)?;
            let wem = self.stream()?.extract(e, stage.path(), p)?;
            let wav = tool::decode(cli, wem.path(), stage.path(), p)?;
            check(p)?;
            if let Err(err) = wav.persist_noclobber(&path)
                && err.error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(err.error);
            }
        }
        Ok(Preview { path, _lease: guard })
    }
}
pub fn cache_bytes(dir: &Path, clear: bool) -> io::Result<u64> {
    let mut bytes = 0;
    if !dir.try_exists()? {
        return Ok(0);
    }
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        let name = item.file_name();
        let name = name.to_string_lossy();
        let key = name
            .strip_suffix(".wav")
            .or_else(|| name.strip_suffix(".lock"))
            .or_else(|| name.strip_prefix(".tmp-")?.split_once('-').map(|(key, _)| key))
            .filter(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(key) = key else {
            // Older releases wrote loose .tmp*.wem and .tmp*.wav files.
            if name.starts_with(".tmp") && item.file_type()?.is_file() {
                bytes += file_bytes(&path, clear)?;
            }
            continue;
        };
        let lock = dir.join(format!("{key}.lock"));
        let _guard = if clear {
            let Ok(file) = lease(&lock) else { continue };
            if file.try_lock().is_err() {
                continue;
            }
            Some(file)
        } else {
            None
        };
        if name.starts_with(".tmp-") && item.file_type()?.is_dir() {
            for part in fs::read_dir(&path)? {
                let part = part?;
                if part.file_type()?.is_file() {
                    bytes += file_bytes(&part.path(), clear)?;
                }
            }
            if clear {
                let _ = fs::remove_dir(path);
            }
        } else if name.ends_with(".wav") {
            bytes += file_bytes(&path, clear)?;
        }
        if clear {
            let _ = fs::remove_file(lock);
        }
    }
    Ok(bytes)
}

fn file_bytes(path: &Path, clear: bool) -> io::Result<u64> {
    let size = match path.metadata() {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    if clear && fs::remove_file(path).is_err() {
        return Ok(0);
    }
    Ok(size)
}
