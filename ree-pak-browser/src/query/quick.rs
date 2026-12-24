//! Finding a file by typing parts of its name, best match first.
use std::collections::BinaryHeap;

use super::lowercase;
use crate::{Archive, NodeId};

/// How well a word fits a name, best first; the number breaks ties among subsequences by the letters skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    /// The name up to its first dot.
    Stem,
    Start,
    /// After a separator.
    Word,
    Inside,
    /// Its letters in order, others between them.
    Scattered(u32),
}

fn fit(word: &str, name: &str) -> Option<Fit> {
    let mut found = None;
    for (at, _) in name.match_indices(word) {
        let fit = if at == 0 {
            if name[word.len()..].starts_with('.') || name.len() == word.len() { Fit::Stem } else { Fit::Start }
        } else if name[..at].ends_with(['_', '-', '.', ' ', '/']) {
            Fit::Word
        } else {
            Fit::Inside
        };
        found = Some(found.map_or(fit, |best: Fit| best.min(fit)));
        if fit <= Fit::Word {
            break;
        }
    }
    found.or_else(|| scattered(word, name))
}

fn scattered(word: &str, name: &str) -> Option<Fit> {
    let mut letters = word.chars().peekable();
    let mut skipped = 0;
    for letter in name.chars() {
        match letters.peek() {
            None => break,
            Some(&next) if next == letter => {
                letters.next();
            }
            Some(_) => skipped += 1,
        }
    }
    letters.peek().is_none().then_some(Fit::Scattered(skipped))
}

impl Archive {
    /// The files whose names hold every word of `text`, in any case, the best `limit` of them in order. A word with a
    /// `/` in it is looked for in the whole path.
    pub fn find_files(&self, text: &str, limit: usize) -> Vec<NodeId> {
        let mut query = String::new();
        lowercase(text, &mut query);
        let query = query.replace('\\', "/");
        let (in_path, in_name): (Vec<&str>, Vec<&str>) = query.split_whitespace().partition(|word| word.contains('/'));
        if limit == 0 || (in_path.is_empty() && in_name.is_empty()) {
            return Vec::new();
        }
        let mut best = BinaryHeap::with_capacity(limit + 1);
        let (mut name, mut path) = (String::new(), String::new());
        for (id, node) in self.tree().nodes.iter().enumerate().filter(|(_, node)| !node.is_dir()) {
            lowercase(&node.name, &mut name);
            let Some(mut worst) = in_name.iter().try_fold(Fit::Stem, |worst, word| Some(worst.max(fit(word, &name)?))) else { continue };
            if !in_path.is_empty() {
                lowercase(&self.path(id as NodeId), &mut path);
                if !in_path.iter().all(|word| path.contains(word)) {
                    continue;
                }
                worst = worst.max(Fit::Start);
            }
            let rank = (worst, node.name.len(), &*node.name, id as NodeId);
            if best.len() < limit {
                best.push(rank);
            } else if best.peek().is_some_and(|last| rank < *last) {
                best.pop();
                best.push(rank);
            }
        }
        best.into_sorted_vec().into_iter().map(|(.., id)| id).collect()
    }
}
