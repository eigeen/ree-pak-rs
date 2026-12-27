use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
};

use color_eyre::eyre::{Context, bail, eyre};
use ree_pak_core::{pak::CompressionType, utf16_hash::Utf16HashExt, write::PakWriter};
use walkdir::WalkDir;

use crate::PackCommand;

/// Where `unpack` puts the files it has no path for, named by their hash.
const UNKNOWN: &str = "_Unknown";

struct Input {
    file: PathBuf,
    /// The path inside the pak, or the hash as text.
    name: String,
    hash: u64,
}

pub fn package(cmd: &PackCommand) -> color_eyre::Result<()> {
    let input = std::path::absolute(&cmd.input)?;
    let inputs = collect(&input)?;
    let output = match &cmd.output {
        Some(output) => std::path::absolute(output)?,
        None => input.parent().unwrap_or(&input).join("re_chunk_000.pak.patch_999.pak"),
    };
    if !cmd.r#override && output.exists() {
        bail!("{} exists already, use --override to replace it", output.display());
    }
    let folder = output.parent().ok_or_else(|| eyre!("{} is not a file", output.display()))?;
    std::fs::create_dir_all(folder)?;

    // The output appears once it is whole.
    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    let mut writer = PakWriter::new(BufWriter::new(temp.as_file_mut()), u32::try_from(inputs.len())?)?;
    for Input { file, name, hash } in &inputs {
        println!("Packing file: {name}");
        let content = File::open(file).wrap_err_with(|| file.display().to_string())?;
        writer
            .add(*hash, CompressionType::None, content)
            .wrap_err_with(|| file.display().to_string())?;
    }
    writer.finish()?;
    if cmd.r#override {
        temp.persist(&output)?;
    } else {
        temp.persist_noclobber(&output)?;
    }

    println!("Packed {} files: {}", inputs.len(), output.display());
    Ok(())
}

/// The files of `input` below `natives`, and those of `_Unknown` next to it. Others, such as `modinfo.ini`, are not
/// for the game.
fn collect(input: &Path) -> color_eyre::Result<Vec<Input>> {
    if !input.is_dir() {
        bail!("Input directory does not exist: {}", input.display());
    }
    let mut roots = vec![];
    let mut walk = WalkDir::new(input).sort_by_file_name().into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry?;
        if entry.file_type().is_dir() && (is_named(entry.path(), "natives") || is_named(entry.path(), UNKNOWN)) {
            roots.push(entry.into_path());
            walk.skip_current_dir();
        }
    }
    if roots.is_empty() {
        // A folder inside `natives`: only what it has.
        let inside = input.ancestors().any(|folder| is_named(folder, "natives"));
        if !inside {
            bail!("No natives folder in {}", input.display());
        }
        roots.push(input.to_owned());
    }
    for name in ["natives", UNKNOWN] {
        let same: Vec<_> = roots.iter().filter(|root| is_named(root, name)).collect();
        if let [first, second, ..] = same[..] {
            bail!("Pack one of these at a time: {}, {}", first.display(), second.display());
        }
    }

    let mut inputs = vec![];
    for root in &roots {
        let unknown = is_named(root, UNKNOWN);
        let base = root.ancestors().find(|folder| is_named(folder, "natives")).and_then(Path::parent);
        for entry in WalkDir::new(root).sort_by_file_name() {
            let entry = entry?;
            // Links to files count as the files.
            if !entry.path().is_file() {
                continue;
            }
            let file = entry.into_path();
            let (name, hash) = if unknown {
                let hash = hash_of(&file).ok_or_else(|| eyre!("{} is not named by a hash", file.display()))?;
                (format!("{hash:016X}"), hash)
            } else {
                let path = file.strip_prefix(base.unwrap_or(root))?;
                let path = path.to_str().ok_or_else(|| eyre!("{} is not Unicode", file.display()))?;
                let name = path.replace('\\', "/");
                let hash = name.hash_mixed();
                (name, hash)
            };
            inputs.push(Input { file, name, hash });
        }
    }
    if inputs.is_empty() {
        bail!("No input files found");
    }
    Ok(inputs)
}

fn is_named(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|own| own.eq_ignore_ascii_case(name))
}

/// The hash a file of `_Unknown` is named by: `0123456789ABCDEF.tex` or `0x0123456789ABCDEF`.
fn hash_of(file: &Path) -> Option<u64> {
    let stem = file.file_name()?.to_str()?.split('.').next()?;
    u64::from_str_radix(stem.strip_prefix("0x").unwrap_or(stem), 16).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ree_pak_core::PakFile;

    use super::*;

    fn touch(root: &Path, files: &[&str]) {
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
    }

    fn names(input: &Path) -> Vec<String> {
        collect(input).unwrap().into_iter().map(|input| input.name).collect()
    }

    #[test]
    fn paths_start_at_natives_wherever_the_input_does() {
        let t = tempfile::tempdir().unwrap();
        // A folder above whose name only ends in `natives`, and files that are not for the game.
        let root = t.path().join("alternatives/mod");
        touch(&root, &["natives/STM/a/b.tex.2", "natives/STM/c.user.3", "_Unknown/00000000000000FF.tex.2", "modinfo.ini"]);

        let own = ["natives/STM/a/b.tex.2", "natives/STM/c.user.3"];
        let all = [&["00000000000000FF"][..], &own[..]].concat();
        assert_eq!(names(&root), all);
        assert_eq!(names(root.parent().unwrap()), all);
        assert_eq!(names(&root.join("natives")), own);
        assert_eq!(names(&root.join("natives/STM/a")), own[..1]);
        assert!(collect(&root.join("..").join("..").join("missing")).is_err());

        touch(&root, &["other/natives/STM/d"]);
        assert!(collect(&root).is_err());
    }

    #[test]
    fn a_failed_pack_keeps_the_former_output() {
        let t = tempfile::tempdir().unwrap();
        let input = t.path().join("mod");
        touch(&input, &["natives/STM/a"]);
        let output = t.path().join("out/mod.pak");
        let mut command = PackCommand {
            input: input.to_str().unwrap().into(),
            output: Some(output.to_str().unwrap().into()),
            r#override: false,
        };
        package(&command).unwrap();
        assert_eq!(PakFile::from_file(File::open(&output).unwrap()).unwrap().metadata().entries().len(), 1);
        let former = fs::read(&output).unwrap();
        assert!(package(&command).is_err());

        // The hash of a path, once by the path and once by itself.
        let same = format!("_Unknown/{:016X}", "natives/STM/a".hash_mixed());
        touch(&input, &[&same]);
        command.r#override = true;
        assert!(package(&command).is_err());
        assert_eq!(fs::read(&output).unwrap(), former);
        assert_eq!(fs::read_dir(output.parent().unwrap()).unwrap().count(), 1);
    }
}
