use rustc_hash::FxHashSet;

use crate::NodeId;

/// Which rows of a listing are selected, by row index: a bit per row, so selecting every one of hundreds of
/// thousands of rows costs a few kilobytes and no per-row allocation.
#[derive(Debug, Clone)]
pub struct Selection {
    words: Vec<u64>,
    len: usize,
    count: usize,
    /// Where a Shift-press range starts: the row last pressed on its own or with the toggle modifier.
    anchor: Option<usize>,
}

impl Selection {
    pub fn new(len: usize) -> Self {
        Self { words: vec![0; len.div_ceil(64)], len, count: 0, anchor: None }
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// Transfers the selection and its anchor to an ordering of the same directory.
    pub fn reordered(&self, previous: &[NodeId], next: &[NodeId]) -> Self {
        let mut selection = Self::new(next.len());
        if self.count == 0 && self.anchor.is_none() {
            return selection;
        }
        let selected: FxHashSet<_> = self.iter().map(|row| previous[row]).collect();
        let anchor = self.anchor.map(|row| previous[row]);
        for (row, &node) in next.iter().enumerate() {
            if selected.contains(&node) {
                selection.set(row);
            }
            if anchor == Some(node) {
                selection.anchor = Some(row);
            }
        }
        selection
    }

    pub fn contains(&self, index: usize) -> bool {
        index < self.len && self.words[index / 64] & (1 << (index % 64)) != 0
    }

    /// The selected rows in order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(w, &word)| {
            let mut bits = word;
            std::iter::from_fn(move || {
                (bits != 0).then(|| {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    w * 64 + bit
                })
            })
        })
    }

    /// Selects `index` alone (a plain press, or moving with the arrow keys).
    pub fn select_only(&mut self, index: usize) {
        if index >= self.len {
            return;
        }
        self.clear();
        self.set(index);
        self.anchor = Some(index);
    }

    /// Adds `index` to the selection or takes it out (a press with the toggle modifier).
    pub fn toggle(&mut self, index: usize) {
        if index >= self.len {
            return;
        }
        let (word, bit) = (index / 64, 1 << (index % 64));
        if self.words[word] & bit == 0 {
            self.words[word] |= bit;
            self.count += 1;
        } else {
            self.words[word] &= !bit;
            self.count -= 1;
        }
        self.anchor = Some(index);
    }

    /// Selects the rows from the anchor to `index` and nothing else (a Shift-press); without an anchor, `index` alone.
    pub fn extend_to(&mut self, index: usize) {
        if index >= self.len {
            return;
        }
        let Some(anchor) = self.anchor else {
            self.select_only(index);
            return;
        };
        self.words.fill(0);
        self.count = 0;
        self.set_range(anchor.min(index), anchor.max(index) + 1);
    }

    /// Selects what `base` holds and rows `start..end` (a drag's box over the rows), anchoring a later Shift-press at
    /// `start`. `base` is the selection the drag began on: empty for a plain drag, the one before for an added box.
    pub fn select_box(&mut self, base: &Selection, start: usize, end: usize) {
        let end = end.min(self.len);
        // A base of another listing (none taken yet) holds nothing of this one.
        if base.len == self.len {
            self.words.copy_from_slice(&base.words);
            self.count = base.count;
        } else {
            self.clear();
        }
        if start < end {
            self.set_range(start, end);
            self.anchor = Some(start);
        }
    }

    pub fn select_all(&mut self) {
        self.set_range(0, self.len);
    }

    /// Clears the selected rows while retaining the range anchor.
    pub fn clear(&mut self) {
        self.words.fill(0);
        self.count = 0;
    }

    fn set(&mut self, index: usize) {
        let (word, bit) = (index / 64, 1 << (index % 64));
        if self.words[word] & bit == 0 {
            self.words[word] |= bit;
            self.count += 1;
        }
    }

    /// Sets rows `start..end` a word at a time.
    fn set_range(&mut self, start: usize, end: usize) {
        let mut index = start;
        while index < end {
            let word = index / 64;
            let from = index % 64;
            let to = (end - word * 64).min(64);
            let mask = if to - from == 64 { u64::MAX } else { ((1u64 << (to - from)) - 1) << from };
            self.count += (mask & !self.words[word]).count_ones() as usize;
            self.words[word] |= mask;
            index = word * 64 + to;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_adds_its_rows_to_the_base_and_drops_rows_it_leaves() {
        let mut base = Selection::new(300);
        base.toggle(5);
        let mut selection = base.clone();
        selection.select_box(&base, 60, 140);
        selection.select_box(&base, 60, 70);
        assert_eq!(selection.count(), 11);
        assert!(selection.contains(5) && selection.contains(69) && !selection.contains(70));
        assert_eq!(selection.anchor(), Some(60));
        selection.select_box(&base, 400, 500);
        assert_eq!(selection.count(), 1);
    }

    #[test]
    fn shift_range_replaces_and_spans_word_boundaries() {
        let mut selection = Selection::new(300);
        selection.toggle(5);
        selection.toggle(250);
        selection.extend_to(130);
        assert_eq!(selection.count(), 250 - 130 + 1);
        assert!(!selection.contains(5));
        assert!(selection.contains(130) && selection.contains(250) && !selection.contains(251));
        assert_eq!(selection.iter().next(), Some(130));
        assert_eq!(selection.iter().last(), Some(250));
    }

    #[test]
    fn select_all_counts_each_row_once() {
        let mut selection = Selection::new(130);
        selection.toggle(64);
        selection.select_all();
        assert_eq!(selection.count(), 130);
        assert_eq!(selection.iter().count(), 130);
    }

    #[test]
    fn reorder_keeps_selected_nodes_and_an_unselected_anchor() {
        let mut selection = Selection::new(4);
        selection.select_only(1);
        selection.toggle(2);
        selection.toggle(2);

        let mut selection = selection.reordered(&[10, 20, 30, 40], &[30, 40, 10, 20]);

        assert_eq!(selection.iter().collect::<Vec<_>>(), [3]);
        assert_eq!(selection.anchor(), Some(0));
        selection.clear();
        assert_eq!(selection.count(), 0);
        selection.extend_to(1);
        assert_eq!(selection.iter().collect::<Vec<_>>(), [0, 1]);
    }
}

