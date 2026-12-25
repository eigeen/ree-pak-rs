use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead};
use std::path::PathBuf;

use serde::Deserialize;

use super::{Error, remote_url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Ours,
    ContentEditor,
    Local,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub source: Source,
    pub label: String,
    pub cached: bool,
}

#[derive(Debug)]
pub struct GameLists {
    pub key: String,
    pub choices: Vec<Choice>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceAvailability {
    Live,
    Cached,
    Unavailable,
}

#[derive(Debug)]
pub struct SourceState {
    pub source: Source,
    pub state: SourceAvailability,
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct Catalog {
    pub games: Vec<GameLists>,
    pub sources: Vec<SourceState>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GameMatch {
    pub key: Option<String>,
    pub candidates: Vec<String>,
}

#[derive(Deserialize)]
pub(super) struct Index {
    resources: BTreeMap<String, Resource>,
}

#[derive(Deserialize)]
struct Resource {
    #[serde(rename = "FileList")]
    list: Option<String>,
    #[serde(rename = "Executables", default)]
    executables: Vec<String>,
    #[serde(rename = "RszPatchFiles", default)]
    types: Vec<String>,
}

impl Index {
    /// What REasy calls `game`, going by its dump `rsz<name>.json` among the files of the types.
    pub(super) fn dump(&self, game: &str) -> Option<&str> {
        self.resources.get(game)?.types.iter().find_map(|url| {
            let name = url.rsplit('/').next()?.strip_prefix("rsz")?.strip_suffix(".json")?;
            // `rsz_patch.json` corrects a dump.
            (!name.is_empty() && !name.starts_with('_')).then_some(name)
        })
    }
}

pub(super) fn parse(reader: &mut dyn BufRead) -> Result<Index, Error> {
    Ok(serde_json::from_reader(reader)?)
}

pub(super) struct IndexResult {
    state: SourceState,
    index: Option<Index>,
}

impl IndexResult {
    pub(super) fn cached(source: Source, index: Option<Index>, error: Option<String>) -> Self {
        let state = if index.is_some() {
            SourceAvailability::Cached
        } else {
            SourceAvailability::Unavailable
        };
        Self {
            state: SourceState { source, state, error },
            index,
        }
    }

    pub(super) fn live(source: Source, index: Index) -> Self {
        Self {
            state: SourceState {
                source,
                state: SourceAvailability::Live,
                error: None,
            },
            index: Some(index),
        }
    }
}

pub(super) fn merge(indexes: [IndexResult; 2], cached: impl Fn(&str) -> bool) -> Catalog {
    let mut games = BTreeMap::<String, Vec<Choice>>::new();
    let mut sources = Vec::with_capacity(indexes.len());
    for result in indexes {
        let source = result.state.source;
        sources.push(result.state);
        if let Some(index) = result.index {
            for (key, resource) in index.resources {
                let choices = games.entry(key).or_default();
                let Some(url) = resource.list.as_deref().and_then(remote_url) else {
                    continue;
                };
                let id = url.as_str().to_owned();
                if choices.iter().any(|choice| choice.id == id) {
                    continue;
                }
                let label = url
                    .path_segments()
                    .and_then(Iterator::last)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(&id);
                choices.push(Choice {
                    source,
                    label: label.to_owned(),
                    cached: cached(&id),
                    id,
                });
            }
        }
    }
    Catalog {
        games: games
            .into_iter()
            .map(|(key, choices)| GameLists { key, choices })
            .collect(),
        sources,
    }
}

pub(super) fn detect_game(paths: &[PathBuf], indexes: impl Iterator<Item = Index>) -> io::Result<GameMatch> {
    let mut executables = BTreeMap::<String, BTreeSet<String>>::new();
    for index in indexes {
        for (key, resource) in index.resources {
            for exe in resource.executables {
                executables
                    .entry(exe.to_ascii_lowercase())
                    .or_default()
                    .insert(key.clone());
            }
        }
    }
    if executables.is_empty() {
        return Ok(GameMatch {
            key: None,
            candidates: Vec::new(),
        });
    }

    let roots: BTreeSet<_> = paths
        .iter()
        .filter_map(|path| {
            let dir = if path.is_dir() { path.as_path() } else { path.parent()? };
            if dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("dlc")) {
                dir.parent()
            } else {
                Some(dir)
            }
        })
        .collect();

    let mut matches = BTreeSet::new();
    for root in roots {
        let root = if root.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            root
        };
        let entries = match fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            if let Some(keys) = executables.get(&entry.file_name().to_string_lossy().to_ascii_lowercase())
                && entry.path().is_file()
            {
                matches.extend(keys.iter().cloned());
            }
        }
    }
    let key = (matches.len() == 1).then(|| matches.first().expect("one game").clone());
    Ok(GameMatch {
        key,
        candidates: matches.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: &[u8] = include_bytes!("fixtures/our-index.json");
    const EDITOR: &[u8] = include_bytes!("fixtures/content-editor.json");

    #[test]
    fn merges_real_catalogs_in_source_order_and_deduplicates_equal_urls() {
        let mut owned: serde_json::Value = serde_json::from_slice(OURS).unwrap();
        let editor: serde_json::Value = serde_json::from_slice(EDITOR).unwrap();
        assert!(owned["resources"]["dd2"].get("FileList").is_none());
        owned["resources"]["dd2"]["FileList"] = serde_json::Value::String(format!(
            "{}#same-list",
            editor["resources"]["dd2"]["FileList"].as_str().unwrap(),
        ));
        let owned = serde_json::to_vec(&owned).unwrap();
        let merged = merge(
            [
                IndexResult::cached(Source::Ours, Some(parse(&mut owned.as_slice()).unwrap()), None),
                IndexResult::live(Source::ContentEditor, parse(&mut &EDITOR[..]).unwrap()),
            ],
            |_| false,
        );
        let dd2 = merged.games.iter().find(|game| game.key == "dd2").unwrap();
        assert_eq!(dd2.choices.len(), 1);
        assert_eq!(dd2.choices[0].source, Source::Ours);
        assert_eq!(
            dd2.choices[0].id,
            editor["resources"]["dd2"]["FileList"].as_str().unwrap()
        );
        let wilds = merged.games.iter().find(|game| game.key == "mhwilds").unwrap();
        assert_eq!(
            wilds.choices.iter().map(|choice| choice.source).collect::<Vec<_>>(),
            [Source::Ours, Source::ContentEditor]
        );
    }

    #[test]
    fn finds_the_dump_of_a_game_among_the_files_of_its_types() {
        let index = parse(&mut &EDITOR[..]).unwrap();
        assert_eq!(index.dump("dd2"), Some("dd2"));
        assert_eq!(index.dump("dmc5"), Some("dmc5"));
        assert_eq!(index.dump("unknown"), None);
        let renamed = br#"{"resources": {"oni2": {"RszPatchFiles": ["https://a.b/rsz_patch.json", "https://a.b/rszo2.json"]},
            "re2": {"RszPatchFiles": ["https://a.b/rsz_patch.json"]}, "re3": {}}}"#;
        let index = parse(&mut &renamed[..]).unwrap();
        assert_eq!(["oni2", "re2", "re3"].map(|game| index.dump(game)), [Some("o2"), None, None]);
    }

    #[test]
    fn recognizes_unique_executable_from_dlc_and_exposes_compatible_game_variants() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let dlc = root.join("dlc");
        fs::create_dir(&dlc).unwrap();
        let pak = dlc.join("resource.pak");
        fs::write(&pak, []).unwrap();

        let find = || detect_game(std::slice::from_ref(&pak), [parse(&mut &OURS[..]).unwrap()].into_iter()).unwrap();
        assert_eq!(find().key, None);
        let dd2 = root.join("dd2.EXE");
        fs::write(&dd2, []).unwrap();
        assert_eq!(find().key.as_deref(), Some("dd2"));
        fs::remove_file(dd2).unwrap();
        fs::write(root.join("re2.exe"), []).unwrap();
        assert_eq!(
            find(),
            GameMatch {
                key: None,
                candidates: vec!["re2".into(), "re2rt".into()]
            }
        );
    }
}
