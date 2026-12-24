use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum DiscoverError {
    #[error("failed to read {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("no pak files found")]
    Empty,
}

/// Expands opened paths into the paks to load, in load order (later entries override earlier ones).
///
/// A directory contributes the `.pak` files directly inside it and inside its `dlc` subdirectory, which is how RE
/// Engine games lay them out. Base chunks load first, then their patches by number, then everything else by name.
pub fn discover(inputs: &[PathBuf]) -> Result<Vec<PathBuf>, DiscoverError> {
    let mut paks = Vec::new();
    for input in inputs {
        if input.is_dir() {
            collect_dir(input, &mut paks)?;
            let dlc = input.join("dlc");
            if dlc.is_dir() {
                collect_dir(&dlc, &mut paks)?;
            }
        } else if is_pak(input) {
            paks.push(input.clone());
        }
    }
    paks.sort_by_cached_key(|path| load_order_key(path));
    paks.dedup();
    if paks.is_empty() {
        return Err(DiscoverError::Empty);
    }
    Ok(paks)
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), DiscoverError> {
    let entries = std::fs::read_dir(dir).map_err(|source| DiscoverError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let path = entry
            .map_err(|source| DiscoverError::Io {
                path: dir.to_path_buf(),
                source,
            })?
            .path();
        if path.is_file() && is_pak(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_pak(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
}

/// `re_chunk_000.pak` < `re_chunk_000.pak.patch_001.pak` < `re_chunk_000.pak.patch_002.pak` < other paks.
fn load_order_key(path: &Path) -> (u8, String, u32, String) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let full = path.to_string_lossy().to_ascii_lowercase();
    if let Some((base, rest)) = name.split_once(".pak.patch_") {
        let number = rest.trim_end_matches(".pak").parse().unwrap_or(u32::MAX);
        return (0, base.to_string(), number, full);
    }
    if let Some(base) = name.strip_suffix(".pak").filter(|base| base.starts_with("re_chunk_")) {
        return (0, base.to_string(), 0, full);
    }
    (1, name, 0, full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_directory_orders_base_then_patches_then_dlc() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("dlc")).unwrap();
        for name in [
            "re_chunk_000.pak.patch_010.pak",
            "re_chunk_000.pak",
            "re_chunk_000.pak.patch_002.pak",
            "dlc/re_dlc_stm_2581000.pak",
            "notes.txt",
        ] {
            std::fs::write(root.join(name), b"").unwrap();
        }

        let paks = discover(&[root.to_path_buf()]).unwrap();

        let names: Vec<_> = paks
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            names,
            [
                "re_chunk_000.pak",
                "re_chunk_000.pak.patch_002.pak",
                "re_chunk_000.pak.patch_010.pak",
                "dlc/re_dlc_stm_2581000.pak",
            ]
        );
    }

    #[test]
    fn nothing_to_open_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(discover(&[dir.path().to_path_buf()]), Err(DiscoverError::Empty)));
    }
}
