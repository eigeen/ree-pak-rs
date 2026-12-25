//! Filename list catalog, cache, and install-directory detection, and the types of a game's objects.

mod bundled;
mod cache;
mod catalog;
#[cfg(test)]
mod tests;
mod types;

use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ree_rsz::Types;
use reqwest::{StatusCode, Url};
pub use tokio_util::sync::CancellationToken;

use cache::{Cache, CachedFile};
pub use catalog::{Catalog, Choice, GameMatch, Source, SourceAvailability};

const OURS: &str = "https://raw.githubusercontent.com/eigeen/ree-pak-gui-update/refs/heads/main/lists/index.json";
const CONTENT_EDITOR: &str =
    "https://raw.githubusercontent.com/kagenocookie/REE-Lib-Resources/refs/heads/master/resource-info.json";
const UNKNOWN_TOTAL: u64 = u64::MAX;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Http(#[from] reqwest::Error),
    #[error("unexpected HTTP status {0}")]
    UnexpectedStatus(StatusCode),
    #[error("expected a file list or index, but the server returned HTML")]
    UnexpectedHtml,
    #[error("invalid filename list index: {0}")]
    Json(#[from] serde_json::Error),
    #[error("filename list contains no paths")]
    EmptyList,
    #[error("the server returned something else than types")]
    NotTypes,
    #[error("filename list cache disappeared")]
    MissingCache,
    #[error("cancelled")]
    Cancelled,
}

pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(UNKNOWN_TOTAL),
        }
    }
}

impl Progress {
    pub fn status(&self) -> (u64, Option<u64>) {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        (done, (total != UNKNOWN_TOTAL).then_some(total))
    }

    fn set_total(&self, total: Option<u64>) {
        self.total.store(total.unwrap_or(UNKNOWN_TOTAL), Ordering::Relaxed);
    }

    fn advance(&self, bytes: u64) {
        self.done.fetch_add(bytes, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub struct ReadyList {
    pub choice_id: String,
    body: Arc<CachedFile>,
}

impl ReadyList {
    fn new(choice_id: String, body: CachedFile) -> Self {
        Self {
            choice_id,
            body: Arc::new(body),
        }
    }

    pub fn read<R>(&self, read: impl FnOnce(&mut dyn BufRead) -> R) -> io::Result<R> {
        self.body.read(read)
    }
}

pub struct FileLists {
    cache: Cache,
    indexes: [IndexSource; 2],
    /// Where compressed copies of the files are.
    bundled: Option<PathBuf>,
    /// The folder of the types and enums.
    data: Url,
    /// The types read last, by where they come from.
    types: Mutex<Option<(Url, Arc<Types>)>>,
}

struct IndexSource {
    source: Source,
    url: Url,
    attempted: AtomicBool,
}

impl FileLists {
    pub fn new(root: PathBuf) -> Result<Self, Error> {
        Self::with_sources(
            root,
            OURS.parse().expect("built-in URL"),
            CONTENT_EDITOR.parse().expect("built-in URL"),
        )
    }

    fn with_sources(root: PathBuf, ours: Url, content_editor: Url) -> Result<Self, Error> {
        let lists = Self {
            cache: Cache::new(root)?,
            bundled: std::env::var_os(bundled::VARIABLE).map(PathBuf::from),
            data: types::DATA.parse().expect("built-in URL"),
            types: Mutex::new(None),
            indexes: [
                IndexSource {
                    source: Source::Ours,
                    url: ours,
                    attempted: AtomicBool::new(false),
                },
                IndexSource {
                    source: Source::ContentEditor,
                    url: content_editor,
                    attempted: AtomicBool::new(false),
                },
            ],
        };
        lists.follow_bundle();
        Ok(lists)
    }

    pub async fn catalog(&self, refresh: bool) -> Catalog {
        let (ours, editor) = tokio::join!(
            self.index(&self.indexes[0], refresh),
            self.index(&self.indexes[1], refresh)
        );
        catalog::merge([ours, editor], |id| {
            remote_url(id).is_some_and(|url| self.cache.cached("list", &url).is_some())
        })
    }

    pub fn detect_game(&self, paths: &[PathBuf]) -> io::Result<GameMatch> {
        let indexes = self.indexes.iter().filter_map(|source| self.cached_index(&source.url));
        catalog::detect_game(paths, indexes)
    }

    pub fn local_choice(path: &Path) -> Choice {
        let id = path.to_string_lossy().into_owned();
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        Choice {
            id,
            source: Source::Local,
            label,
            cached: path.is_file(),
        }
    }

    pub async fn fetch(
        &self,
        choice_id: &str,
        check_update: bool,
        cancel: &CancellationToken,
        progress: &Progress,
    ) -> Result<Option<ReadyList>, Error> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Some(url) = remote_url(choice_id) else {
            if check_update {
                return Ok(None);
            }
            let file = CachedFile::plain(Path::new(choice_id))?;
            return Ok(Some(ReadyList::new(choice_id.to_owned(), file)));
        };
        let id = url.as_str().to_owned();
        if !check_update && let Some(file) = self.cache.cached("list", &url) {
            return Ok(Some(ReadyList::new(id, file)));
        }
        let _lock = self.cache.lock(&url, cancel).await?;
        if !check_update && let Some(file) = self.cache.cached("list", &url) {
            return Ok(Some(ReadyList::new(id, file)));
        }
        let downloaded = self.download("list", &url, cancel, progress, validate_list).await?;
        match downloaded {
            Some(file) => Ok(Some(ReadyList::new(id, file))),
            None if check_update => Ok(None),
            None => self
                .cache
                .cached("list", &url)
                .map(|file| Some(ReadyList::new(id, file)))
                .ok_or(Error::MissingCache),
        }
    }

    /// Bytes the downloaded lists and types take on disk.
    pub fn cache_size(&self) -> u64 {
        self.cache.removable_size()
    }

    /// Removes the downloaded lists and types but the lists in `keep` and the types of `game` (the ones in use), which
    /// are fetched again when next needed; returns the bytes freed. Local lists and the catalogs stay.
    pub fn clear_cache(&self, keep: &[&str], game: Option<&str>) -> u64 {
        let types = game.into_iter().flat_map(|game| self.type_urls(game));
        let keep: Vec<Url> = keep.iter().filter_map(|id| remote_url(id)).chain(types).collect();
        self.cache.remove_all_but(&keep)
    }

    fn cached_index(&self, url: &Url) -> Option<catalog::Index> {
        self.cache.cached("index", url)?.read(catalog::parse).ok()?.ok()
    }

    async fn index(&self, source: &IndexSource, refresh: bool) -> catalog::IndexResult {
        let cached = self.cached_index(&source.url);
        if !refresh && cached.is_some() {
            return catalog::IndexResult::cached(source.source, cached, None);
        }
        let cancel = CancellationToken::new();
        let result = async {
            let _lock = self.cache.lock(&source.url, &cancel).await?;
            let cached = self.cached_index(&source.url);
            if !refresh && (cached.is_some() || source.attempted.swap(true, Ordering::Relaxed)) {
                return Ok(catalog::IndexResult::cached(source.source, cached, None));
            }
            source.attempted.store(true, Ordering::Relaxed);
            let body = self
                .download("index", &source.url, &cancel, &Progress::default(), |reader| {
                    catalog::parse(reader).map(|_| ())
                })
                .await?;
            let index = match body {
                Some(body) => body.read(catalog::parse)??,
                None => self.cached_index(&source.url).ok_or(Error::MissingCache)?,
            };
            Ok(catalog::IndexResult::live(source.source, index))
        }
        .await;
        result.unwrap_or_else(|error: Error| {
            catalog::IndexResult::cached(
                source.source,
                self.cached_index(&source.url).or(cached),
                Some(error.to_string()),
            )
        })
    }
}

fn remote_url(id: &str) -> Option<Url> {
    let mut url = Url::parse(id).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

fn validate_list(reader: &mut dyn BufRead) -> Result<(), Error> {
    let mut line = String::new();
    let mut has_path = false;
    while reader.read_line(&mut line)? != 0 {
        let text = line.trim_start_matches('\u{feff}').trim();
        has_path |= !text.is_empty() && !text.starts_with('#');
        line.clear();
    }
    if !has_path {
        return Err(Error::EmptyList);
    }
    Ok(())
}
