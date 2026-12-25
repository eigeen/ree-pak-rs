use std::{
    cell::OnceCell,
    path::PathBuf,
    sync::Arc,
};

use clap::Args;
use color_eyre::eyre::{self, OptionExt, WrapErr};
use ree_pak_browser::{
    Archive, NodeId, discover,
    file_lists::{CancellationToken, FileLists, Progress},
};
use ree_rsz::Types;
use serde_json::{Value, json};

#[derive(Debug, Args)]
pub struct GameArgs {
    /// Game folder; or single paks, later ones overriding earlier ones
    #[arg(short, long, env = "REE_GAME_DIR", required = true, num_args = 1.., value_name = "PATH")]
    game: Vec<PathBuf>,
    /// The game's key, such as dd2; told by its executable by default
    #[arg(long, value_name = "KEY")]
    game_key: Option<String>,
    /// Name list file to use instead of the downloaded one
    #[arg(long, value_name = "FILE")]
    list: Option<PathBuf>,
    /// Where downloaded name lists and object types are kept
    #[arg(long, env = "REE_PAK_CACHE", value_name = "FOLDER")]
    cache: Option<PathBuf>,
}

/// The files of a game under their names.
pub struct Game {
    pub archive: Archive,
    sources: Sources,
    types: OnceCell<Option<Arc<Types>>>,
}

struct Sources {
    lists: FileLists,
    runtime: tokio::runtime::Runtime,
    key: Option<String>,
}

impl GameArgs {
    pub fn open(&self) -> eyre::Result<Game> {
        let paks = discover(&self.game)?;
        let sources = self.sources()?;
        let choice = match &self.list {
            Some(list) => list.to_string_lossy().into_owned(),
            None => sources.choice()?,
        };
        let list = sources
            .runtime
            .block_on(sources.lists.fetch(&choice, false, &CancellationToken::new(), &Progress::default()))
            .wrap_err_with(|| format!("cannot get the name list {choice}"))?
            .ok_or_eyre("the name list is missing")?;
        let archive = list.read(|reader| Archive::open_with_list(&paks, Some(reader)))??;
        Ok(Game { archive, sources, types: OnceCell::new() })
    }

    /// Brings what is downloaded up to date.
    pub fn prepare(&self) -> eyre::Result<Value> {
        let sources = self.sources()?;
        let (cancel, progress) = (CancellationToken::new(), Progress::default());
        sources.runtime.block_on(sources.lists.catalog(true));
        let choice = sources.choice()?;
        let is_new = sources.runtime.block_on(sources.lists.fetch(&choice, true, &cancel, &progress))?.is_some();
        let key = sources.key.as_deref().unwrap_or_default();
        let types = match sources.lists.types_url(key) {
            None => "unavailable",
            Some(_) if sources.runtime.block_on(sources.lists.fetch_types(key, &cancel, &progress))? => "updated",
            Some(_) => "current",
        };
        Ok(json!({"game": key, "list": choice, "listState": if is_new { "updated" } else { "current" }, "types": types}))
    }

    fn sources(&self) -> eyre::Result<Sources> {
        let cache = match &self.cache {
            Some(cache) => cache.clone(),
            None => default_cache().ok_or_eyre("no folder for downloads; give one with --cache")?,
        };
        std::fs::create_dir_all(&cache).wrap_err_with(|| format!("cannot create {}", cache.display()))?;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let mut sources = Sources { lists: FileLists::new(cache)?, runtime, key: self.game_key.clone() };
        if sources.key.is_none() {
            // The catalog says which executable is whose.
            sources.runtime.block_on(sources.lists.catalog(false));
            let found = sources.lists.detect_game(&self.game)?;
            if found.key.is_none() && self.list.is_none() {
                eyre::ensure!(!found.candidates.is_empty(), "cannot tell which game this is; give --game-key or --list");
                eyre::bail!("this can be any of {}; give --game-key", found.candidates.join(", "));
            }
            sources.key = found.key;
        }
        Ok(sources)
    }
}

impl Sources {
    fn choice(&self) -> eyre::Result<String> {
        let key = self.key.as_deref().unwrap_or_default();
        let catalog = self.runtime.block_on(self.lists.catalog(false));
        let game = catalog.games.into_iter().find(|game| game.key == key);
        if let Some(choice) = game.and_then(|game| game.choices.into_iter().next()) {
            return Ok(choice.id);
        }
        let errors: Vec<String> = catalog.sources.into_iter().filter_map(|source| source.error).collect();
        if errors.is_empty() {
            eyre::bail!("there is no name list for {key}; give one with --list");
        }
        Err(eyre::eyre!("the catalog of name lists could not be downloaded: {}", errors.join("; ")))
    }
}

impl Game {
    /// The types of the game's objects, downloaded the first time.
    pub fn types(&self) -> Option<Arc<Types>> {
        let load = || {
            let Sources { lists, runtime, key } = &self.sources;
            let key = key.as_deref()?;
            // It says where the types are.
            runtime.block_on(lists.catalog(false));
            lists.types_url(key)?;
            if !lists.has_types(key) {
                let fetched = runtime.block_on(lists.fetch_types(key, &CancellationToken::new(), &Progress::default()));
                if let Err(error) = fetched {
                    eprintln!("the object types could not be downloaded: {error}");
                }
            }
            lists.types(key)
        };
        self.types.get_or_init(load).clone()
    }

    pub fn resolve(&self, path: &str) -> eyre::Result<NodeId> {
        let path = path.replace('\\', "/");
        let path = path.trim_matches('/');
        if path.is_empty() {
            return Ok(self.archive.root());
        }
        self.archive.resolve(path).ok_or_else(|| eyre::eyre!("no file or folder {path}; look for it with `find`"))
    }

    pub fn folder(&self, path: &str) -> eyre::Result<NodeId> {
        let node = self.resolve(path)?;
        eyre::ensure!(self.archive.is_dir(node), "{path} is a file");
        Ok(node)
    }

    pub fn file(&self, path: &str) -> eyre::Result<NodeId> {
        let node = self.resolve(path)?;
        eyre::ensure!(!self.archive.is_dir(node), "{path} is a folder");
        Ok(node)
    }
}

fn default_cache() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| Some(std::env::home_dir()?.join(".cache")))?;
    Some(base.join("ree-pak-cli"))
}
