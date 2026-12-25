//! The types of each game's objects and the names of its enums, straight from REasy's repository and kept in the cache of the lists.
use std::io::{BufRead, Read};
use std::sync::Arc;

use ree_rsz::Types;
use reqwest::Url;

use super::{CancellationToken, Error, FileLists, Progress};

/// Dumps by [REasy](https://github.com/seifhassine/REasy), MIT.
pub(super) const DATA: &str = "https://raw.githubusercontent.com/seifhassine/REasy/refs/heads/master/resources/data/";
const KIND: &str = "types";
const ENUMS: &str = "enums";

impl FileLists {
    /// What REasy calls `game`, by the catalog as last downloaded.
    fn dump(&self, game: &str) -> Option<String> {
        self.indexes
            .iter()
            .find_map(|source| self.cached_index(&source.url)?.dump(game).map(str::to_owned))
    }

    /// Where the types of `game` come from, `None` for one the catalog has none of or before it is downloaded.
    pub fn types_url(&self, game: &str) -> Option<Url> {
        self.data.join(&format!("dumps/rsz{}.json", self.dump(game)?)).ok()
    }

    fn enums_url(&self, game: &str) -> Option<Url> {
        // This one goes by another name there.
        let name = if game == "mhwilds" { "mhws".to_owned() } else { self.dump(game)? };
        self.data.join(&format!("enums/{name}_enums.json")).ok()
    }

    /// All that is kept of `game`.
    pub(super) fn type_urls(&self, game: &str) -> impl Iterator<Item = Url> {
        self.types_url(game).into_iter().chain(self.enums_url(game))
    }

    /// The types of `game` when they are downloaded, with the names of its enums if those are too. The first time takes as long as reading tens of megabytes does.
    pub fn types(&self, game: &str) -> Option<Arc<Types>> {
        let url = self.types_url(game)?;
        // Others who want them wait for the one reading.
        let mut read = self.types.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((of, types)) = &*read
            && *of == url
        {
            return Some(Arc::clone(types));
        }
        let mut json = Vec::new();
        self.cache.cached(KIND, &url)?.read(|reader| reader.read_to_end(&mut json)).ok()?.ok()?;
        let Ok(mut types) = Types::read(&json) else {
            // Kept, it would pass for the current version at every download.
            self.cache.discard(KIND, &url);
            return None;
        };
        let enums = self.enums_url(game).and_then(|url| Some((self.cache.cached(ENUMS, &url)?, url)));
        if let Some((file, url)) = enums {
            json.clear();
            let is_read = matches!(file.read(|reader| reader.read_to_end(&mut json)), Ok(Ok(_)));
            if is_read && types.read_enums(&json).is_err() {
                self.cache.discard(ENUMS, &url);
            }
        }
        let types = Arc::new(types);
        *read = Some((url, Arc::clone(&types)));
        Some(types)
    }

    pub fn has_types(&self, game: &str) -> bool {
        self.types_url(game).is_some_and(|url| self.cache.cached(KIND, &url).is_some())
    }

    /// Downloads the types of `game` and the names of its enums, those that changed if they are there; tells whether any
    /// did.
    pub async fn fetch_types(&self, game: &str, cancel: &CancellationToken, progress: &Progress) -> Result<bool, Error> {
        let url = self.types_url(game).ok_or(Error::NotTypes)?;
        let mut changed = self.fetch_data(KIND, &url, cancel, progress).await?;
        // Objects read without names too: the next check gets them.
        if let Some(url) = self.enums_url(game) {
            changed |= match self.fetch_data(ENUMS, &url, cancel, progress).await {
                Err(Error::Cancelled) if !changed => return Err(Error::Cancelled),
                result => result.unwrap_or(false),
            };
        }
        if changed {
            *self.types.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }
        Ok(changed)
    }

    async fn fetch_data(&self, kind: &str, url: &Url, cancel: &CancellationToken, progress: &Progress) -> Result<bool, Error> {
        let _lock = self.cache.lock(url, cancel).await?;
        Ok(self.cache.download(kind, url, cancel, progress, validate).await?.is_some())
    }
}

/// Large files of the repository can come as a pointer to them, which is text.
fn validate(reader: &mut dyn BufRead) -> Result<(), Error> {
    let first = reader.bytes().find(|byte| !byte.as_ref().is_ok_and(u8::is_ascii_whitespace)).transpose()?;
    if first == Some(b'{') { Ok(()) } else { Err(Error::NotTypes) }
}
