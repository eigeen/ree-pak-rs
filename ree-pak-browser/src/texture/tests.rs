use std::fs::File;
use std::io::Write;

use ree_pak_core::filename::FileNameTable;
use ree_pak_core::write::{FileOptions, PakWriter};

use super::*;

/// A one-mip RGBA8 texture of `width` × `height` filled with `fill`; `streamed` marks a full-size copy elsewhere.
fn tex(width: u16, height: u16, fill: u8, streamed: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(b"TEX\0");
    bytes.extend(251211553u32.to_le_bytes());
    bytes.extend(width.to_le_bytes());
    bytes.extend(height.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend([1, 16]);
    bytes.extend(0x1Cu32.to_le_bytes());
    bytes.extend((-1i32).to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(u32::from(streamed).to_le_bytes());
    bytes.extend([0; 8]);
    let size = width as usize * height as usize * 4;
    let offset = bytes.len() as u64 + 16;
    bytes.extend(offset.to_le_bytes());
    bytes.extend((width as u32 * 4).to_le_bytes());
    bytes.extend((size as u32).to_le_bytes());
    bytes.extend(std::iter::repeat_n(fill, size));
    bytes
}

fn open(dir: &std::path::Path, files: &[(&str, Vec<u8>)]) -> Archive {
    let pak = dir.join("re_chunk_000.pak");
    let mut writer = PakWriter::new(File::create(&pak).unwrap(), files.len() as u64);
    for (name, bytes) in files {
        writer.start_file(*name, FileOptions::default()).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap();
    let names = FileNameTable::from_list(files.iter().map(|(name, _)| name)).unwrap();
    Archive::open(&[pak], Some(&names)).unwrap()
}

#[test]
fn decodes_from_the_streamed_copy_only_when_its_own_mips_are_too_small() {
    let dir = tempfile::tempdir().unwrap();
    let archive = open(
        dir.path(),
        &[
            ("natives/STM/ui/logo.tex.251211553", tex(4, 2, 0x11, true)),
            ("natives/STM/streaming/ui/logo.tex.251211553", tex(8, 4, 0x22, false)),
        ],
    );
    let logo = archive.resolve("natives/STM/ui/logo.tex.251211553").unwrap();

    let large = archive.texture(logo, 1024).unwrap();
    assert_eq!((large.width, large.height, large.pixel_width, large.pixel_height), (8, 4, 8, 4));
    assert!(large.rgba.iter().all(|&b| b == 0x22));
    assert_eq!(large.format, "R8G8B8A8_UNORM");

    let small = archive.texture(logo, 4).unwrap();
    assert_eq!((small.width, small.pixel_width), (8, 4));
    assert!(small.rgba.iter().all(|&b| b == 0x11));
}

#[test]
fn a_texture_without_its_streamed_copy_decodes_its_own_mips() {
    let dir = tempfile::tempdir().unwrap();
    let archive = open(dir.path(), &[("natives/STM/ui/logo.tex.251211553", tex(4, 2, 0x11, true)), ("natives/STM/ui/a.txt", b"x".to_vec())]);
    let found = archive.texture(archive.resolve("natives/STM/ui/logo.tex.251211553").unwrap(), 1024).unwrap();
    assert_eq!((found.width, found.pixel_width), (4, 4));
    assert!(archive.texture(archive.resolve("natives/STM/ui/a.txt").unwrap(), 64).is_err());
}

#[test]
fn png_export_writes_textures_at_full_size_and_leaves_other_files_out() {
    use crate::{ExportFormat, ExportOptions, ExportProgress};

    let dir = tempfile::tempdir().unwrap();
    let archive = open(
        dir.path(),
        &[
            ("natives/STM/ui/logo.tex.251211553", tex(4, 2, 0x11, true)),
            ("natives/STM/ui/notes.txt", b"x".to_vec()),
            ("natives/STM/streaming/ui/logo.tex.251211553", tex(8, 4, 0x22, false)),
        ],
    );
    let out = dir.path().join("out");
    let options = ExportOptions { format: ExportFormat::Png, ..ExportOptions::default() };
    let report = archive.export([archive.resolve("natives/STM/ui").unwrap()], &out, &options, &ExportProgress::default());

    assert_eq!((report.files, report.failed_count), (1, 0));
    assert!(!out.join("ui/notes.txt").exists());
    let png = image::open(out.join("ui/logo.png")).unwrap().into_rgba8();
    assert_eq!(png.dimensions(), (8, 4));
    assert!(png.as_raw().iter().all(|&b| b == 0x22));
}

#[test]
fn dds_keeps_native_mips_and_unrelated_files() {
    use crate::{ExportFormat, ExportOptions, ExportProgress};

    let dir = tempfile::tempdir().unwrap();
    let archive = open(
        dir.path(),
        &[
            ("natives/STM/ui/logo.tex.251211553", tex(4, 2, 0x11, true)),
            ("natives/STM/ui/notes.txt", b"note".to_vec()),
            ("natives/STM/streaming/ui/logo.tex.251211553", tex(8, 4, 0x22, false)),
        ],
    );
    let out = dir.path().join("out");
    let options = ExportOptions { format: ExportFormat::Dds, ..ExportOptions::default() };
    let folder = archive.resolve("natives/STM/ui").unwrap();
    let report = archive.export([folder], &out, &options, &ExportProgress::default());

    assert_eq!((report.files, report.failed_count), (2, 0));
    assert_eq!(std::fs::read(out.join("ui/notes.txt")).unwrap(), b"note");
    let dds = ddsfile::Dds::read(File::open(out.join("ui/logo.dds")).unwrap()).unwrap();
    assert_eq!((dds.get_width(), dds.get_height(), dds.get_num_mipmap_levels()), (8, 4, 2));
    assert_eq!(dds.header10.unwrap().dxgi_format as u32, 28);
    assert_eq!(dds.data, [vec![0x22; 128], vec![0x11; 32]].concat());
}
