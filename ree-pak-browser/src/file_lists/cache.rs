use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, ETAG, IF_NONE_MATCH};
use reqwest::{Client, StatusCode, Url};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use super::{CancellationToken, Error, Progress};

/// What the user can have removed: it is fetched again when next needed.
const REMOVABLE: [&str; 3] = ["list", "types", "enums"];

/// A cache entry opens its body only while a caller is reading it.
pub(super) struct CachedFile {
    path: PathBuf,
    read_lock: Option<PathBuf>,
    etag: Option<String>,
}

impl CachedFile {
    pub(super) fn plain(path: &Path) -> io::Result<Self> {
        File::open(path)?;
        Ok(Self {
            path: path.to_owned(),
            read_lock: None,
            etag: None,
        })
    }

    fn open(path: PathBuf, read_lock: PathBuf) -> Result<Self, Error> {
        let entry = Self {
            path,
            read_lock: Some(read_lock),
            etag: None,
        };
        let (_, _, etag) = entry.reader()?;
        Ok(Self { etag, ..entry })
    }

    pub(super) fn read<R>(&self, read: impl FnOnce(&mut dyn BufRead) -> R) -> io::Result<R> {
        let (_lock, mut reader, _) = self.reader()?;
        Ok(read(&mut reader))
    }

    fn reader(&self) -> io::Result<(Option<File>, BufReader<File>, Option<String>)> {
        let lock = self
            .read_lock
            .as_ref()
            .map(|path| -> io::Result<File> {
                let lock = open_lock(path)?;
                lock.lock_shared()?;
                Ok(lock)
            })
            .transpose()?;
        let mut reader = BufReader::new(File::open(&self.path)?);
        let mut etag = None;
        if lock.is_some() {
            let mut header = String::new();
            reader.read_line(&mut header)?;
            etag = serde_json::from_str(&header).map_err(io::Error::other)?;
        }
        Ok((lock, reader, etag))
    }
}

pub(super) struct Cache {
    root: PathBuf,
    client: Client,
}

impl Cache {
    pub(super) fn new(root: PathBuf) -> Result<Self, Error> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(12))
            .build()?;
        Ok(Self { root, client })
    }

    fn key(url: &Url) -> String {
        format!("{:x}", Sha256::digest(url.as_str()))
    }

    fn path(&self, kind: &str, url: &Url) -> PathBuf {
        self.root.join(format!("{kind}-{}.cache", Self::key(url)))
    }

    /// The downloaded lists and types, each with its size; not the indexes or the lock files.
    fn removable(&self) -> impl Iterator<Item = (PathBuf, u64)> {
        fs::read_dir(&self.root).into_iter().flatten().flatten().filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let meta = entry.metadata().ok()?;
            let kind = name.strip_suffix(".cache")?.split_once('-')?.0;
            (REMOVABLE.contains(&kind) && meta.is_file()).then(|| (entry.path(), meta.len()))
        })
    }

    pub(super) fn removable_size(&self) -> u64 {
        self.removable().map(|(_, size)| size).sum()
    }

    /// Removes the downloaded lists and types but those of `keep`; returns the bytes freed. One being read or published,
    /// in this process or another, holds its read lock and stays.
    pub(super) fn remove_all_but(&self, keep: &[Url]) -> u64 {
        let kept: Vec<PathBuf> = keep.iter().flat_map(|url| REMOVABLE.map(|kind| self.path(kind, url))).collect();
        self.removable()
            .filter(|(path, _)| !kept.contains(path))
            .filter_map(|(path, size)| self.remove(&path).then_some(size))
            .sum()
    }

    /// Removes a file of the cache nobody is reading.
    fn remove(&self, path: &Path) -> bool {
        let name = path.file_name().and_then(|name| name.to_str());
        let key = name.and_then(|name| name.strip_suffix(".cache")?.split_once('-'));
        let Some((_, key)) = key else { return false };
        let Ok(lock) = open_lock(&self.root.join(format!("{key}.read-lock"))) else { return false };
        lock.try_lock().is_ok() && fs::remove_file(path).is_ok()
    }

    /// Forgets a body that turned out not to be what it should.
    pub(super) fn discard(&self, kind: &str, url: &Url) -> bool {
        self.remove(&self.path(kind, url))
    }

    /// Forgets whatever was downloaded from `url`.
    pub(super) fn forget(&self, url: &Url) {
        for kind in REMOVABLE.into_iter().chain(["index"]) {
            self.discard(kind, url);
        }
    }

    /// Keeps the index of the bundled copies as last seen.
    pub(super) fn seen_bundle(&self) -> PathBuf {
        self.root.join("bundled.json")
    }

    fn read_lock(&self, url: &Url) -> PathBuf {
        self.root.join(format!("{}.read-lock", Self::key(url)))
    }

    pub(super) fn cached(&self, kind: &str, url: &Url) -> Option<CachedFile> {
        let path = self.path(kind, url);
        path.is_file()
            .then(|| CachedFile::open(path, self.read_lock(url)).ok())
            .flatten()
    }

    /// The stable lock file also serializes writers from multiple app processes.
    pub(super) async fn lock(&self, url: &Url, cancel: &CancellationToken) -> Result<File, Error> {
        fs::create_dir_all(&self.root)?;
        acquire(&self.root.join(format!("{}.lock", Self::key(url))), cancel).await
    }

    /// Call under the URL lock. The body and its validator become visible in one rename.
    pub(super) async fn download(
        &self,
        kind: &str,
        url: &Url,
        cancel: &CancellationToken,
        progress: &Progress,
        validate: fn(&mut dyn BufRead) -> Result<(), Error>,
    ) -> Result<Option<CachedFile>, Error> {
        let mut etag = self.cached(kind, url).and_then(|file| file.etag);
        let mut response = loop {
            let mut request = self.client.get(url.clone());
            if let Some(tag) = &etag {
                request = request.header(IF_NONE_MATCH, tag);
            }
            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(Error::Cancelled),
                response = request.send() => response?,
            };
            if response.status() != StatusCode::NOT_MODIFIED {
                break response;
            }
            if self.cached(kind, url).is_some() {
                return Ok(None);
            }
            if etag.take().is_none() {
                return Err(Error::UnexpectedStatus(StatusCode::NOT_MODIFIED));
            }
        };
        if response.status() != StatusCode::OK {
            return Err(Error::UnexpectedStatus(response.status()));
        }

        let received = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if etag.is_some() && etag == received && self.cached(kind, url).is_some() {
            return Ok(None);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
            })
        {
            return Err(Error::UnexpectedHtml);
        }
        // Reqwest strips the wire length when decompressing; progress counts decoded bytes.
        progress.set_total(response.content_length());
        let (mut temp, offset) = self.temp(received.as_deref())?;
        while let Some(chunk) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            chunk = response.chunk() => chunk?,
        } {
            temp.write_all(&chunk)?;
            progress.advance(chunk.len() as u64);
        }
        self.publish(kind, url, temp, offset, received, cancel, validate).await.map(Some)
    }

    /// Like [`Self::download`], from the copy of `url` compressed at `body`.
    pub(super) async fn store(
        &self,
        kind: &str,
        url: &Url,
        etag: Option<String>,
        body: &Path,
        cancel: &CancellationToken,
        validate: fn(&mut dyn BufRead) -> Result<(), Error>,
    ) -> Result<CachedFile, Error> {
        let (mut temp, offset) = self.temp(etag.as_deref())?;
        zstd::stream::copy_decode(File::open(body)?, temp.as_file_mut())?;
        self.publish(kind, url, temp, offset, etag, cancel, validate).await
    }

    /// A file for a new body, with where the body starts.
    fn temp(&self, etag: Option<&str>) -> Result<(NamedTempFile, u64), Error> {
        let mut temp = NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(temp.as_file_mut(), &etag)?;
        temp.write_all(b"\n")?;
        let offset = temp.as_file_mut().stream_position()?;
        Ok((temp, offset))
    }

    #[allow(clippy::too_many_arguments)]
    async fn publish(
        &self,
        kind: &str,
        url: &Url,
        mut temp: NamedTempFile,
        offset: u64,
        etag: Option<String>,
        cancel: &CancellationToken,
        validate: fn(&mut dyn BufRead) -> Result<(), Error>,
    ) -> Result<CachedFile, Error> {
        temp.as_file_mut().seek(SeekFrom::Start(offset))?;
        validate(&mut BufReader::new(temp.as_file_mut()))?;
        // Windows cannot replace a destination open for reading. The shorter
        // lock keeps readers out of the rename, without blocking them during download.
        let read_lock = self.read_lock(url);
        let _publish = acquire(&read_lock, cancel).await?;
        let path = self.path(kind, url);
        temp.persist(&path).map_err(|error| error.error)?;
        Ok(CachedFile { path, read_lock: Some(read_lock), etag })
    }
}

fn open_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

async fn acquire(path: &Path, cancel: &CancellationToken) -> Result<File, Error> {
    let lock = open_lock(path)?;
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) => {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(30)) => {}
                }
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}
