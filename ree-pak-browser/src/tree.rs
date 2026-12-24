use std::cmp::Ordering;

use rustc_hash::FxHashMap;

/// Index of a node in an [`crate::Archive`]'s tree; the root is `0`.
pub type NodeId = u32;

pub(crate) const ROOT: NodeId = 0;

/// What a directory listing is ordered by. Directories always come before files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    /// The file kind ([`file_kind`]), then the name.
    Kind,
    Size,
    /// The pak that provides the file, in load order.
    Pak,
}

/// Where a file's winning version lives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FileSlot {
    pub pak: u32,
    pub entry: u32,
}

pub(crate) enum NodeKind {
    Dir { children: Vec<NodeId>, file_count: u64, size: u64 },
    File { slot: FileSlot, size: u64, named: bool },
}

pub(crate) struct Node {
    pub name: Box<str>,
    pub parent: NodeId,
    pub kind: NodeKind,
}

pub(crate) struct Tree {
    pub nodes: Vec<Node>,
}

impl Tree {
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id as usize)
    }

    pub fn get(&self, id: NodeId) -> &Node {
        &self.nodes[id as usize]
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        match self.node(id).map(|n| &n.kind) {
            Some(NodeKind::Dir { children, .. }) => children,
            _ => &[],
        }
    }

    pub fn path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut current = id;
        while current != ROOT {
            let Some(node) = self.node(current) else { break };
            parts.push(&*node.name);
            current = node.parent;
        }
        parts.reverse();
        parts.join("/")
    }

    /// Finds the node at a `/`-separated path (`\` also accepted; case-insensitive, as the game is).
    pub fn resolve(&self, path: &str) -> Option<NodeId> {
        let mut dir = ROOT;
        for part in path.split(['/', '\\']).filter(|part| !part.is_empty()) {
            dir = self.children(dir)
                .iter()
                .copied()
                .find(|&child| self.get(child).name.eq_ignore_ascii_case(part))?;
        }
        Some(dir)
    }

    /// Sorts a set of nodes with folders first, then the requested key and natural names.
    pub fn sorted_nodes(&self, nodes: &[NodeId], key: SortKey, descending: bool) -> Vec<NodeId> {
        match key {
            SortKey::Name => self.sort_keyed(nodes, descending, |_| ()),
            SortKey::Kind => self.sort_keyed(nodes, descending, |node| file_kind(&node.name)),
            SortKey::Size => self.sort_keyed(nodes, descending, Node::size),
            SortKey::Pak => self.sort_keyed(nodes, descending, |node| node.slot().map(|slot| slot.pak)),
        }
    }

    /// The folders directly under `dir`, in natural name order.
    pub fn folders(&self, dir: NodeId) -> Vec<NodeId> {
        let dirs: Vec<NodeId> = self.children(dir).iter().copied().filter(|&id| self.get(id).is_dir()).collect();
        self.sort_keyed(&dirs, false, |_| ())
    }

    fn sort_keyed<'a, K: Ord>(&'a self, ids: &[NodeId], descending: bool, key: impl Fn(&'a Node) -> K) -> Vec<NodeId> {
        let mut keyed: Vec<(bool, K, &'a str, NodeId)> = ids
            .iter()
            .map(|&id| {
                let node = &self.nodes[id as usize];
                (!node.is_dir(), key(node), &*node.name, id)
            })
            .collect();
        keyed.sort_unstable_by(|a, b| {
            let ordering = a.1.cmp(&b.1).then_with(|| natural_cmp(a.2, b.2)).then(a.3.cmp(&b.3));
            a.0.cmp(&b.0).then(if descending { ordering.reverse() } else { ordering })
        });
        keyed.into_iter().map(|(_, _, _, id)| id).collect()
    }
}

impl Node {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { .. })
    }

    pub fn size(&self) -> u64 {
        match self.kind {
            NodeKind::Dir { size, .. } | NodeKind::File { size, .. } => size,
        }
    }

    pub fn slot(&self) -> Option<FileSlot> {
        match self.kind {
            NodeKind::File { slot, .. } => Some(slot),
            NodeKind::Dir { .. } => None,
        }
    }
}

/// The kind of an RE Engine file name: `body.tex.241106027` and `msg_ui.msg.23.Ja` are `tex` and `msg`.
/// Version numbers and platform or language suffixes follow the kind, so the kind is the first non-numeric part
/// after the stem.
pub fn file_kind(name: &str) -> &str {
    name.split('.')
        .skip(1)
        .find(|part| !part.is_empty() && !part.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("")
}

/// Case-insensitive order where digit runs compare by value (`a2` < `a10`).
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let a_len = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let b_len = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (a_num, b_num) = (trim_zeros(&a[..a_len]), trim_zeros(&b[..b_len]));
                let ordering = a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num));
                if ordering != Ordering::Equal {
                    return ordering;
                }
                (a, b) = (&a[a_len..], &b[b_len..]);
            }
            (Some(x), Some(y)) => {
                let ordering = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ordering != Ordering::Equal {
                    return ordering;
                }
                (a, b) = (&a[1..], &b[1..]);
            }
        }
    }
}

fn trim_zeros(digits: &[u8]) -> &[u8] {
    let start = digits.iter().position(|&d| d != b'0').unwrap_or(digits.len());
    &digits[start..]
}

/// Builds a [`Tree`] from file paths; paths may arrive in any order.
pub(crate) struct TreeBuilder {
    nodes: Vec<Node>,
    // By their paths in lower case, as the game takes them.
    dirs: FxHashMap<Box<str>, NodeId>,
    files: FxHashMap<Box<str>, NodeId>,
    /// The path at hand in lower case.
    lower: String,
}

impl TreeBuilder {
    pub fn with_capacity(files: usize) -> Self {
        let root = Node {
            name: "".into(),
            parent: ROOT,
            kind: NodeKind::Dir { children: Vec::new(), file_count: 0, size: 0 },
        };
        let mut nodes = Vec::with_capacity(files + 1);
        nodes.push(root);
        Self { nodes, dirs: FxHashMap::from_iter([("".into(), ROOT)]), files: FxHashMap::with_capacity_and_hasher(files, Default::default()), lower: String::new() }
    }

    pub fn insert_file(&mut self, path: &str, slot: FileSlot, size: u64, named: bool) -> NodeId {
        let parts = || path.split(['/', '\\']).filter(|part| !part.is_empty());
        let mut lower = std::mem::take(&mut self.lower);
        lower.clear();
        for part in parts() {
            lower.push('/');
            lower.push_str(part);
        }
        lower.make_ascii_lowercase();
        let name = parts().next_back().unwrap_or_default();
        let dir_path = &lower[..lower.rfind('/').unwrap_or(0)];
        let id = if let Some(&id) = self.files.get(&*lower) {
            let node = &mut self.nodes[id as usize];
            let old = node.slot().expect("file node");
            if (slot.pak, slot.entry) > (old.pak, old.entry) {
                node.name = name.into();
                node.kind = NodeKind::File { slot, size, named };
            }
            id
        } else {
            let dir = match self.dirs.get(dir_path) {
                Some(&dir) => dir,
                None => self.insert_dir(dir_path, parts()),
            };
            let id = self.push(dir, name, NodeKind::File { slot, size, named });
            self.files.insert(lower.as_str().into(), id);
            id
        };
        self.lower = lower;
        id
    }

    /// The folder at `path`, in lower case, made with those above it by the names in `parts`.
    fn insert_dir<'a>(&mut self, path: &str, parts: impl Iterator<Item = &'a str>) -> NodeId {
        let (mut dir, mut end) = (ROOT, 0);
        for part in parts {
            end += 1 + part.len();
            let Some(own) = path.get(..end) else { break };
            dir = match self.dirs.get(own) {
                Some(&known) => known,
                None => {
                    let made = self.push(dir, part, NodeKind::Dir { children: Vec::new(), file_count: 0, size: 0 });
                    self.dirs.insert(own.into(), made);
                    made
                }
            };
        }
        dir
    }

    fn push(&mut self, parent: NodeId, name: &str, kind: NodeKind) -> NodeId {
        let id = self.nodes.len() as NodeId;
        self.nodes.push(Node { name: name.into(), parent, kind });
        if let NodeKind::Dir { children, .. } = &mut self.nodes[parent as usize].kind {
            children.push(id);
        }
        id
    }

    /// Fills each directory's recursive file count and size. Children are always created after their parent, so
    /// one pass from the end visits every child before its parent.
    pub fn finish(mut self) -> Tree {
        for id in (1..self.nodes.len()).rev() {
            let (files, size, parent) = match self.nodes[id].kind {
                NodeKind::File { size, .. } => (1, size, self.nodes[id].parent),
                NodeKind::Dir { file_count, size, .. } => (file_count, size, self.nodes[id].parent),
            };
            if let NodeKind::Dir { file_count, size: total, .. } = &mut self.nodes[parent as usize].kind {
                *file_count += files;
                *total = total.saturating_add(size);
            }
        }
        Tree { nodes: self.nodes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(pak: u32) -> FileSlot {
        FileSlot { pak, entry: 0 }
    }

    fn sample() -> Tree {
        let mut builder = TreeBuilder::with_capacity(4);
        builder.insert_file("natives/STM/ui/icon10.tex.241106027", slot(1), 300, true);
        builder.insert_file("natives/STM/ui/icon2.tex.241106027", slot(0), 100, true);
        builder.insert_file("natives/STM/ui/text.msg.23", slot(0), 50, true);
        builder.insert_file("natives/STM/ui/fonts/a.oft", slot(0), 7, true);
        builder.finish()
    }

    fn names(tree: &Tree, ids: &[NodeId]) -> Vec<String> {
        ids.iter().map(|&id| tree.nodes[id as usize].name.to_string()).collect()
    }

    #[test]
    fn directories_aggregate_their_files() {
        let tree = sample();
        let ui = tree.resolve("natives/stm/UI").unwrap();
        assert_eq!(tree.path(ui), "natives/STM/ui");
        match tree.nodes[ui as usize].kind {
            NodeKind::Dir { file_count, size, .. } => assert_eq!((file_count, size), (4, 457)),
            NodeKind::File { .. } => panic!("ui is a directory"),
        }
    }

    #[test]
    fn case_variants_share_a_directory_and_later_files_win() {
        let mut builder = TreeBuilder::with_capacity(4);
        let updated = builder.insert_file("natives/STM/UI/Logo.bin", slot(0), 7, true);
        builder.insert_file("Natives/stm/ui/LOGO.bin", slot(2), 12, true);
        builder.insert_file("NATIVES/stm/ui/Logo.bin", slot(1), 5, true);
        builder.insert_file("natives/stm/ui/Menu.bin", slot(0), 3, true);
        let tree = builder.finish();

        assert_eq!(tree.children(ROOT).len(), 1);
        let ui = tree.resolve("NATIVES/STM/ui").unwrap();
        assert_eq!(tree.children(ui).len(), 2);
        assert_eq!(tree.get(ui).size(), 15);
        assert_eq!(tree.resolve("natives/stm/UI/logo.BIN"), Some(updated));
        assert_eq!(tree.get(updated).slot().unwrap().pak, 2);
    }

    #[test]
    fn listing_puts_directories_first_in_every_order() {
        let tree = sample();
        let ui = tree.resolve("natives/STM/ui").unwrap();
        let cases = [
            (SortKey::Name, false, ["fonts", "icon2.tex.241106027", "icon10.tex.241106027", "text.msg.23"]),
            (SortKey::Size, true, ["fonts", "icon10.tex.241106027", "icon2.tex.241106027", "text.msg.23"]),
            (SortKey::Kind, false, ["fonts", "text.msg.23", "icon2.tex.241106027", "icon10.tex.241106027"]),
            (SortKey::Pak, true, ["fonts", "icon10.tex.241106027", "text.msg.23", "icon2.tex.241106027"]),
        ];
        for (key, descending, expected) in cases {
            let rows = tree.sorted_nodes(tree.children(ui), key, descending);
            assert_eq!(names(&tree, &rows), expected, "{key:?} descending={descending}");
        }
    }

    #[test]
    fn file_kind_skips_versions_and_suffixes() {
        for (name, kind) in [
            ("body.tex.241106027", "tex"),
            ("msg_ui.msg.23.Ja", "msg"),
            ("a.mesh.2109108288.x64", "mesh"),
            ("0123ABCD", ""),
        ] {
            assert_eq!(file_kind(name), kind, "{name}");
        }
    }
}
