//! Files kept in two parts: `natives/<platform>/x` holds a texture's small mips or a model's outline, and the same
//! path under `natives/<platform>/streaming/` the rest. A mod usually needs both.
use rustc_hash::{FxHashMap, FxHashSet};

use crate::archive::Archive;
use crate::tree::{NodeId, NodeKind};

/// How deep `natives/<platform>/streaming` is.
const STREAMING_DEPTH: usize = 3;

/// The files paired with some picked ones, by the item each came from.
pub(crate) struct OtherParts {
    /// The counterpart of a picked item: the folder or file at the other path.
    pub root: NodeId,
    pub files: Vec<NodeId>,
}

impl Archive {
    /// The `streaming` folder `id` is in, or `None` for anything outside one.
    pub(crate) fn streaming_folder(&self, id: NodeId) -> Option<NodeId> {
        let mut ancestors: Vec<NodeId> = std::iter::successors(self.parent(id), |&dir| self.parent(dir)).collect();
        // From the root, which is no part of a path, down.
        ancestors.reverse();
        ancestors.get(STREAMING_DEPTH).copied().filter(|&dir| self.tree().get(dir).name.eq_ignore_ascii_case("streaming"))
    }

    /// The file or folder at the other path: the streamed one's plain counterpart, or the other way round.
    pub(crate) fn other_part(&self, id: NodeId) -> Option<NodeId> {
        let path = self.path(id);
        let mut parts = path.splitn(3, '/');
        let (natives, platform, rest) = (parts.next()?, parts.next()?, parts.next()?);
        match self.streaming_folder(id) {
            Some(_) => self.resolve(&format!("{natives}/{platform}/{}", rest.split_once('/')?.1)),
            None => self.resolve(&format!("{natives}/{platform}/streaming/{rest}")),
        }
    }

    /// The other parts of the files in `picked`, less those picked themselves. No item of `picked` is inside another.
    pub(crate) fn other_parts(&self, picked: &[NodeId]) -> Vec<OtherParts> {
        let own: FxHashSet<NodeId> = picked.iter().copied().collect();
        let is_picked = |id| std::iter::successors(Some(id), |&node| self.parent(node)).any(|node| own.contains(&node));
        picked
            .iter()
            .filter_map(|&id| {
                let root = self.other_part(id).filter(|&other| !is_picked(other))?;
                let mut files = Vec::new();
                self.pair(id, root, &own, &mut files);
                (!files.is_empty()).then_some(OtherParts { root, files })
            })
            .collect()
    }

    /// Collects the files under `other` that `id` has at the same place.
    fn pair(&self, id: NodeId, other: NodeId, picked: &FxHashSet<NodeId>, files: &mut Vec<NodeId>) {
        let tree = self.tree();
        if picked.contains(&other) {
            return;
        }
        match (&tree.get(id).kind, &tree.get(other).kind) {
            (NodeKind::File { .. }, NodeKind::File { .. }) => files.push(other),
            (NodeKind::Dir { children, .. }, NodeKind::Dir { children: others, .. }) => {
                let own: FxHashMap<String, NodeId> =
                    children.iter().map(|&child| (tree.get(child).name.to_ascii_lowercase(), child)).collect();
                for &child in others {
                    if let Some(&twin) = own.get(&tree.get(child).name.to_ascii_lowercase()) {
                        self.pair(twin, child, picked, files);
                    }
                }
            }
            _ => {}
        }
    }

    /// The files an export of `nodes` would leave the other part of behind.
    pub fn missing_parts(&self, nodes: impl IntoIterator<Item = NodeId>) -> Vec<NodeId> {
        self.other_parts(&self.outermost(nodes)).into_iter().flat_map(|parts| parts.files).collect()
    }
}
