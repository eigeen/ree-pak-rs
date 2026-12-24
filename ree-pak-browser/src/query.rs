mod paths;
mod quick;
mod text;

pub(crate) use text::TextCache;
pub use text::MatchedFolders;
#[cfg(test)]
mod tests;

use rustc_hash::FxHashMap;

use crate::tree::{NodeKind, file_kind};
use crate::{Archive, NodeId, Selection, SortKey};

pub(crate) use paths::PathIndex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuerySource {
    Folder(NodeId),
    Search(SearchSpec),
    Pak(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSpec {
    pub text: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub within: Option<NodeId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextMatch {
    pub text: String,
    pub case_sensitive: bool,
    pub regex: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryFilter {
    pub text: Option<TextMatch>,
    pub kinds: Vec<String>,
    pub paks: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    source: QuerySource,
    filter: QueryFilter,
    /// Folders a folder listing shows opened in place, their contents under them (an outline). Sorted.
    expanded: Vec<NodeId>,
}

impl Query {
    pub fn new(source: QuerySource, filter: Option<QueryFilter>) -> Self {
        let mut filter = filter.unwrap_or_default();
        if matches!(source, QuerySource::Search(_)) || filter.text.as_ref().is_some_and(|spec| spec.text.is_empty()) {
            filter.text = None;
        }
        filter.kinds.sort_unstable();
        filter.kinds.dedup();
        filter.paks.sort_unstable();
        filter.paks.dedup();
        Self { source, filter, expanded: Vec::new() }
    }

    /// Opens `folders` in place in a folder listing; flat listings have no outline and ignore them.
    pub fn with_expanded(mut self, mut folders: Vec<NodeId>) -> Self {
        folders.sort_unstable();
        folders.dedup();
        self.expanded = folders;
        self
    }

    pub fn flat(&self) -> bool {
        !matches!(self.source, QuerySource::Folder(_))
    }

    /// Whether `folder` is opened in place in this listing.
    pub fn is_expanded(&self, folder: NodeId) -> bool {
        self.expanded.binary_search(&folder).is_ok()
    }

}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindCount {
    pub kind: String,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakCount {
    pub pak: u32,
    pub count: u64,
}

/// The first folder of each chain listed as one row, by its last.
pub type FolderChains = FxHashMap<NodeId, NodeId>;

#[derive(Debug, Default)]
pub struct QueryResult {
    pub nodes: Vec<NodeId>,
    pub matched_folders: MatchedFolders,
    /// For a folder listing, how deep each row is in the outline (0 for the folder's own items); empty when flat.
    pub depths: Vec<u16>,
    /// For a row that stands for a chain of folders, each holding only the next (`A / B / C`), the first of them; the row
    /// itself is the last.
    pub chains: FolderChains,
    pub kind_counts: Vec<KindCount>,
    pub pak_counts: Vec<PakCount>,
}

fn lowercase(text: &str, out: &mut String) {
    out.clear();
    if text.is_ascii() {
        out.push_str(text);
        out.make_ascii_lowercase();
    } else {
        // Simple lowercase maps each scalar to one scalar, including İ to i.
        out.extend(text.chars().map(|c| c.to_lowercase().next().unwrap()));
    }
}

impl Archive {
    /// Scan only the rows in the current listing, including any open descendants.
    pub fn find_rows(&self, nodes: &[NodeId], chains: &FolderChains, text: &str, limit: u32) -> (Vec<u32>, u32) {
        let mut rows = Vec::new();
        let mut total = 0;
        if text.is_empty() {
            return (rows, total);
        }
        let mut needle = String::new();
        lowercase(text, &mut needle);
        let finder = memchr::memmem::Finder::new(needle.as_bytes());
        let mut name = String::new();
        // Sorted rows scatter reads across the tree. Gather a small batch of name
        // references so those lookups can overlap before scanning their contents.
        const BATCH: usize = 64;
        let mut names = [""; BATCH];
        for (batch, ids) in nodes.chunks(BATCH).enumerate() {
            for (slot, &id) in names.iter_mut().zip(ids) {
                *slot = &self.tree().get(id).name;
            }
            for (offset, raw) in names[..ids.len()].iter().enumerate() {
                match chains.get(&ids[offset]) {
                    Some(&first) => lowercase(&self.chain_name(first, ids[offset]), &mut name),
                    None => lowercase(raw, &mut name),
                }
                if finder.find(name.as_bytes()).is_some() {
                    if total < limit {
                        rows.push((batch * BATCH + offset) as u32);
                    }
                    total += 1;
                }
            }
        }
        (rows, total)
    }

    pub fn query(&self, query: &Query, sort: SortKey, descending: bool) -> Result<QueryResult, regex::Error> {
        let tree = self.tree();
        let matches = self.text_cache.matches(tree, &query.filter, &query.source)?;
        let mut nodes = Vec::new();
        let mut depths = Vec::new();
        let mut chains = FolderChains::default();
        let mut kinds = FxHashMap::<&str, u64>::default();
        let mut paks = vec![0; self.paks().len()];
        // Without text, preserve the original facet totals, including unchecked kinds and paks.
        let mut keep = |id: NodeId| {
            if !matches.visible(id) {
                return false;
            }
            let node = tree.get(id);
            let NodeKind::File { slot, .. } = node.kind else { return true };
            let kind = file_kind(&node.name);
            let allowed = query.filter.allows(kind, slot.pak);
            if allowed || query.filter.text.is_none() {
                *kinds.entry(kind).or_default() += 1;
                paks[slot.pak as usize] += 1;
            }
            allowed
        };
        let mut visit = |id| {
            if keep(id) {
                nodes.push(id);
            }
        };

        match &query.source {
            QuerySource::Folder(dir) => {
                self.outline(query, *dir, 0, sort, descending, &matches, &mut keep, &mut nodes, &mut depths, &mut chains);
                return Ok(QueryResult { nodes, depths, chains, matched_folders: matches, ..counts(kinds, paks) });
            }
            QuerySource::Pak(pak) => {
                if let Some(files) = &matches.pak_files {
                    files.iter().copied().for_each(visit);
                } else {
                    for (id, node) in tree.nodes.iter().enumerate() {
                        if node.slot().is_some_and(|slot| slot.pak == *pak) {
                            visit(id as NodeId);
                        }
                    }
                }
            }
            QuerySource::Search(spec) if !spec.text.is_empty() => {
                let expression = text::compile(&spec.text, spec.regex, spec.case_sensitive)?;
                let prefix = match spec.within {
                    Some(dir) if !self.is_dir(dir) => return Ok(QueryResult::default()),
                    Some(dir) if dir != self.root() => Some(format!("{}/", tree.path(dir))),
                    _ => None,
                };
                let index = self.path_index.get_or_init(|| PathIndex::build(tree));
                for (id, path) in index.paths() {
                    if prefix.as_ref().is_none_or(|prefix| path.starts_with(prefix)) && expression.is_match(path) {
                        visit(id);
                    }
                }
            }
            QuerySource::Search(_) => {}
        }

        Ok(QueryResult {
            nodes: tree.sorted_nodes(&nodes, sort, descending),
            ..counts(kinds, paks)
        })
    }

    /// Carries a listing's selection and anchor over to the next one of the same source and filter (a re-sort, a
    /// folder opened or closed in place); another source or filter starts with nothing selected. What a folder closed
    /// in place hides passes to that folder, as Finder selects a folder closed around its selected items.
    pub fn carry_selection(&self, query: &Query, nodes: &[NodeId], previous: Option<(&Query, &[NodeId], &Selection)>) -> Selection {
        let Some((before_query, before, selection)) = previous else { return Selection::new(nodes.len()) };
        if before_query.source != query.source || before_query.filter != query.filter {
            return Selection::new(nodes.len());
        }
        let closed: Vec<NodeId> = before_query.expanded.iter().copied().filter(|&n| !query.is_expanded(n)).collect();
        if closed.is_empty() {
            return selection.reordered(before, nodes);
        }
        // A selected row (or the anchor) under a closed folder stands for the outermost such folder.
        let mut shown = before.to_vec();
        for row in selection.iter().chain(selection.anchor()) {
            let ancestors = std::iter::successors(self.parent(before[row]), |&dir| self.parent(dir));
            if let Some(folder) = ancestors.filter(|dir| closed.contains(dir)).last() {
                shown[row] = folder;
            }
        }
        selection.reordered(&shown, nodes)
    }

    /// The names of a chain of folders as one, `A / B / C`.
    pub fn chain_name(&self, first: NodeId, last: NodeId) -> String {
        let mut names = vec![&*self.tree().get(last).name];
        let mut node = last;
        while node != first {
            node = self.tree().get(node).parent;
            names.push(&self.tree().get(node).name);
        }
        names.reverse();
        names.join(" / ")
    }

    /// The last of the chain of folders that starts at `folder`, each holding nothing `visible` but the next.
    fn chain_end(&self, folder: NodeId, visible: impl Fn(NodeId) -> bool) -> NodeId {
        let mut last = folder;
        loop {
            let mut items = self.tree().children(last).iter().copied().filter(|&id| visible(id));
            match (items.next(), items.next()) {
                (Some(only), None) if self.is_dir(only) => last = only,
                _ => return last,
            }
        }
    }

    /// The row an unfiltered folder listing shows `node` as: itself, or the end of the chain it starts or is in.
    pub fn listed_as(&self, node: NodeId) -> NodeId {
        if self.is_dir(node) { self.chain_end(node, |_| true) } else { node }
    }

    /// The nearest folder above `node` that lists more than the chain leading to it.
    pub fn folder_above(&self, node: NodeId) -> Option<NodeId> {
        std::iter::successors(self.parent(node), |&dir| self.parent(dir))
            .find(|&dir| dir == self.root() || self.tree().children(dir).len() != 1)
    }

    /// Lists `dir`'s items in order, each opened folder's items right under it one level deeper, as Finder's list
    /// view shows a folder opened in place. Each level is sorted on its own, folders first; a folder holding only another
    /// is one row with it.
    #[allow(clippy::too_many_arguments)]
    fn outline(
        &self,
        query: &Query,
        dir: NodeId,
        depth: u16,
        sort: SortKey,
        descending: bool,
        matches: &MatchedFolders,
        keep: &mut impl FnMut(NodeId) -> bool,
        nodes: &mut Vec<NodeId>,
        depths: &mut Vec<u16>,
        chains: &mut FolderChains,
    ) {
        let tree = self.tree();
        let level: Vec<NodeId> = tree.children(dir).iter().copied().filter(|&id| keep(id)).collect();
        for first in tree.sorted_nodes(&level, sort, descending) {
            let id = if tree.get(first).is_dir() { self.chain_end(first, |id| matches.visible(id)) } else { first };
            if id != first {
                chains.insert(id, first);
            }
            nodes.push(id);
            depths.push(depth);
            if query.is_expanded(id) && tree.get(id).is_dir() {
                self.outline(query, id, depth + 1, sort, descending, matches, keep, nodes, depths, chains);
            }
        }
    }
}

/// The kinds and paks a source's files come in, most frequent first; the listing's nodes are filled in by the caller.
fn counts(kinds: FxHashMap<&str, u64>, paks: Vec<u64>) -> QueryResult {
    let mut kind_counts: Vec<_> = kinds
        .into_iter()
        .map(|(kind, count)| KindCount {
            kind: kind.to_owned(),
            count,
        })
        .collect();
    kind_counts.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));
    let mut pak_counts: Vec<_> = paks
        .into_iter()
        .enumerate()
        .filter(|&(_, count)| count != 0)
        .map(|(pak, count)| PakCount { pak: pak as u32, count })
        .collect();
    pak_counts.sort_unstable_by(|a, b| b.count.cmp(&a.count).then(a.pak.cmp(&b.pak)));
    QueryResult { kind_counts, pak_counts, ..QueryResult::default() }
}
