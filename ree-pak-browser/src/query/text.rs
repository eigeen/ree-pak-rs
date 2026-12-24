use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use regex::{Regex, RegexBuilder};

use super::{QueryFilter, QuerySource};
use crate::tree::Tree;
use crate::{Archive, NodeId, file_kind};

pub(super) fn compile(text: &str, regex: bool, case_sensitive: bool) -> Result<Regex, regex::Error> {
    let pattern = if regex { Cow::Borrowed(text) } else { Cow::Owned(regex::escape(text)) };
    RegexBuilder::new(&pattern).case_insensitive(!case_sensitive).build()
}

impl QueryFilter {
    pub(super) fn allows(&self, kind: &str, pak: u32) -> bool {
        (self.kinds.is_empty() || self.kinds.binary_search_by(|k| k.as_str().cmp(kind)).is_ok())
            && (self.paks.is_empty() || self.paks.binary_search(&pak).is_ok())
    }
}

/// Keep one active pattern per archive. Listings retain their own immutable snapshot.
#[derive(Default)]
pub(crate) struct TextCache(Mutex<Option<Entry>>);

struct Entry {
    filter: QueryFilter,
    names: Vec<bool>,
    pak_files: Option<(u32, Arc<Vec<NodeId>>)>,
    outline: Option<Arc<Vec<Visibility>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Hidden,
    Ancestor,
    Subtree,
}

#[derive(Debug, Default)]
pub struct MatchedFolders {
    folder: Option<(NodeId, Arc<Vec<Visibility>>)>,
    pub(super) pak_files: Option<Arc<Vec<NodeId>>>,
}

impl TextCache {
    pub(super) fn matches(
        &self,
        tree: &Tree,
        filter: &QueryFilter,
        source: &QuerySource,
    ) -> Result<MatchedFolders, regex::Error> {
        let Some(spec) = &filter.text else { return Ok(MatchedFolders::default()) };
        let mut cache = self.0.lock().expect("text cache poisoned");
        if cache.as_ref().is_none_or(|entry| entry.filter.text != filter.text) {
            let expression = compile(&spec.text, spec.regex, spec.case_sensitive)?;
            let names = tree.nodes.iter().map(|node| expression.is_match(&node.name)).collect();
            *cache = Some(Entry { filter: filter.clone(), names, pak_files: None, outline: None });
        }
        let entry = cache.as_mut().unwrap();
        let mut matches = MatchedFolders::default();
        if let QuerySource::Folder(dir) = source {
            if entry.filter != *filter {
                entry.filter = filter.clone();
                entry.outline = None;
            }
            let outline = entry.outline.get_or_insert_with(|| Arc::new(visibility(tree, filter, &entry.names)));
            matches.folder = Some((*dir, Arc::clone(outline)));
        } else if let QuerySource::Pak(pak) = source {
            if entry.pak_files.as_ref().is_none_or(|(id, _)| id != pak) {
                let files = tree.nodes.iter().enumerate()
                    .filter(|(id, node)| entry.names[*id] && node.slot().is_some_and(|slot| slot.pak == *pak))
                    .map(|(id, _)| id as NodeId)
                    .collect();
                entry.pak_files = Some((*pak, Arc::new(files)));
            }
            matches.pak_files = entry.pak_files.as_ref().map(|(_, files)| Arc::clone(files));
        }
        Ok(matches)
    }
}

fn visibility(tree: &Tree, filter: &QueryFilter, names: &[bool]) -> Vec<Visibility> {
    use Visibility::*;
    // TreeBuilder creates parents first. A folder name releases every file below
    // it from text filtering, but kind and pak still apply to those files.
    let mut covered = names.to_vec();
    covered[0] = false;
    for (id, node) in tree.nodes.iter().enumerate().skip(1) {
        covered[id] = covered[id] || covered[node.parent as usize];
    }

    // Only surviving files keep a path open, including inside a matching folder.
    let mut states = vec![Hidden; tree.nodes.len()];
    let narrowed = !filter.kinds.is_empty() || !filter.paks.is_empty();
    for id in (1..states.len()).rev() {
        let node = &tree.nodes[id];
        if let Some(slot) = node.slot() {
            if !covered[id] || (narrowed && !filter.allows(file_kind(&node.name), slot.pak)) {
                continue;
            }
            states[id] = Subtree;
        } else if states[id] == Hidden {
            continue;
        }
        let parent = node.parent as usize;
        states[parent] = if covered[parent] { Subtree } else { Ancestor };
    }
    states
}

impl MatchedFolders {
    pub(super) fn visible(&self, id: NodeId) -> bool {
        self.folder.as_ref().is_none_or(|(_, states)| states[id as usize] != Visibility::Hidden)
    }

    /// Natural tree order, stopping at a matching folder instead of expanding its entire subtree.
    pub fn collect(&self, archive: &Archive, limit: u32) -> Option<Vec<NodeId>> {
        let mut result = Vec::new();
        let Some((dir, states)) = &self.folder else { return Some(result) };
        if states.get(*dir as usize) != Some(&Visibility::Ancestor) {
            return Some(result);
        }
        let tree = archive.tree();
        let mut pending = vec![*dir];
        while let Some(parent) = pending.pop() {
            if parent != *dir {
                result.push(parent);
            }
            if states[parent as usize] != Visibility::Ancestor {
                continue;
            }
            let mut children = Vec::new();
            for &id in tree.children(parent) {
                if self.visible(id) && tree.get(id).is_dir() {
                    children.push(id);
                    if result.len() + pending.len() + children.len() > limit as usize {
                        return None;
                    }
                }
            }
            pending.extend(tree.sorted_nodes(&children, crate::SortKey::Name, true));
        }
        Some(result)
    }
}
