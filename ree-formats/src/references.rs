//! The files named in a file of any kind.
use std::collections::HashSet;

/// The paths of files in `data`, UTF-16 as the engine writes them, each once in the order they come.
pub fn references(data: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    // Strings start at any byte in some kinds.
    for start in 0..2.min(data.len()) {
        let mut run = String::new();
        let units = data[start..].as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit));
        for (index, unit) in units.chain([0]).enumerate() {
            match u8::try_from(unit) {
                Ok(unit @ b' '..=b'~') => run.push(unit.into()),
                _ => {
                    if is_path(&run) && seen.insert(run.to_ascii_lowercase()) {
                        found.push((start + index * 2, std::mem::take(&mut run)));
                    }
                    run.clear();
                }
            }
        }
    }
    found.sort_unstable();
    found.into_iter().map(|(_, path)| path).collect()
}

/// Folders, then a name with a kind: `Character/ch/ch53_000/ch53_000.mesh`.
pub fn is_path(text: &str) -> bool {
    let Some((folder, name)) = text.rsplit_once(['/', '\\']) else { return false };
    let Some((stem, kind)) = name.rsplit_once('.') else { return false };
    !folder.is_empty()
        && !stem.is_empty()
        && (2..=16).contains(&kind.len())
        && kind.starts_with(|c: char| c.is_ascii_alphabetic())
        && kind.bytes().all(|c| c.is_ascii_alphanumeric())
        && !text.contains(['<', '>', '"', '|', '?', '*'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_found_at_any_byte_and_once() {
        let text = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).chain([0, 0]).collect::<Vec<_>>();
        let data = [text("a/one.tex"), text("just words"), vec![7], text("@b/c/two.mesh"), vec![0, 1], text("A/One.tex"), text("1/2.5"), text("a/b/three.pfb")].concat();
        assert_eq!(references(&data), ["a/one.tex", "@b/c/two.mesh", "a/b/three.pfb"]);
        assert!(references(&[0]).is_empty());
    }
}
