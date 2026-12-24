use crate::tree::{NodeId, NodeKind, ROOT, Tree};

#[derive(Default)]
pub(crate) struct PathIndex {
    paths: String,
    entries: Vec<(NodeId, u32)>,
}

impl PathIndex {
    pub(super) fn build(tree: &Tree) -> Self {
        // Size the buffers first: growing large buffers left extra MiB resident in the Windows heap.
        let (mut bytes, mut count) = (0, 0);
        walk_paths::<false>(tree, |_, length, _| {
            bytes += length;
            count += 1;
        });
        let mut index = Self { paths: String::with_capacity(bytes), entries: Vec::with_capacity(count) };
        walk_paths::<true>(tree, |id, _, path| {
            index.entries.push((id, index.paths.len() as u32));
            index.paths.push_str(path);
        });
        index
    }

    pub(super) fn paths(&self) -> impl Iterator<Item = (NodeId, &str)> {
        self.entries.iter().enumerate().map(|(i, &(id, start))| {
            let end = self.entries.get(i + 1).map_or(self.paths.len(), |&(_, offset)| offset as usize);
            (id, &self.paths[start as usize..end])
        })
    }

    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.paths.capacity() + self.entries.capacity() * std::mem::size_of::<(NodeId, u32)>()
    }
}

fn walk_paths<const COPY: bool>(tree: &Tree, mut visit: impl FnMut(NodeId, usize, &str)) {
    let mut path = String::new();
    let mut stack = vec![(0, tree.children(ROOT).iter())];
    while let Some((prefix, children)) = stack.last_mut() {
        let Some(&id) = children.next() else {
            stack.pop();
            continue;
        };
        let node = tree.get(id);
        let length = *prefix + node.name.len();
        if COPY {
            path.truncate(*prefix);
            path.push_str(&node.name);
        }
        match &node.kind {
            NodeKind::Dir { children, .. } => {
                if COPY {
                    path.push('/');
                }
                stack.push((length + 1, children.iter()));
            }
            NodeKind::File { .. } => visit(id, length, &path),
        }
    }
}
