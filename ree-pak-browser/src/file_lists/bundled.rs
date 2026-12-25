//! Compressed copies of the upstream files in a local folder, by the URL of the original. They serve when a file was
//! never downloaded, or when its origin cannot be reached.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use reqwest::Url;
use serde::Deserialize;

use super::cache::CachedFile;
use super::{CancellationToken, Error, FileLists, Progress};

/// Names the folder.
pub(super) const VARIABLE: &str = "REE_PAK_DATA";

#[derive(Deserialize)]
struct Index {
    files: BTreeMap<String, Copy>,
}

#[derive(Deserialize)]
struct Copy {
    /// Within the folder, compressed with zstd.
    file: PathBuf,
    /// What the origin gave with the original.
    etag: Option<String>,
}

impl FileLists {
    /// Call under the URL lock. `None` means the cached body is current.
    pub(super) async fn download(
        &self,
        kind: &str,
        url: &Url,
        cancel: &CancellationToken,
        progress: &Progress,
        validate: fn(&mut dyn BufRead) -> Result<(), Error>,
    ) -> Result<Option<CachedFile>, Error> {
        let cached = self.cache.cached(kind, url);
        let copy = self.bundled(url);
        if let (None, Some((copy, body))) = (&cached, &copy)
            && let Ok(file) = self.cache.store(kind, url, copy.etag.clone(), body, cancel, validate).await
        {
            return Ok(Some(file));
        }
        match (self.cache.download(kind, url, cancel, progress, validate).await, copy) {
            (Err(Error::Cancelled), _) => Err(Error::Cancelled),
            (Err(_), Some((copy, body))) => {
                if cached.is_some_and(|cached| cached.etag() == copy.etag.as_deref()) {
                    return Ok(None);
                }
                self.cache.store(kind, url, copy.etag, &body, cancel, validate).await.map(Some)
            }
            (result, _) => result,
        }
    }

    fn bundled(&self, url: &Url) -> Option<(Copy, PathBuf)> {
        let folder = self.bundled.as_ref()?;
        let index = BufReader::new(File::open(folder.join("index.json")).ok()?);
        let copy = serde_json::from_reader::<_, Index>(index).ok()?.files.remove(url.as_str())?;
        let body = folder.join(&copy.file);
        Some((copy, body))
    }
}
