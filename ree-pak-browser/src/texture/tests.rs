use std::fs::File;

use ree_pak_core::filename::FileNameTable;
use ree_pak_core::{pak::CompressionType, write::PakWriter};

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
    let mut writer = PakWriter::new(File::create(&pak).unwrap(), files.len() as u32).unwrap();
    for (name, bytes) in files {
        writer.add(*name, CompressionType::None, &bytes[..]).unwrap();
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

#[cfg(feature = "encode")]
#[test]
fn replacement_keeps_each_parts_storage_and_row_padding() {
    use re_tex::tex::Layout;

    // Both files have the same version. The base is raw, the full copy has a compressed
    // 64x64 mip and a 32x32 mip stored verbatim with a padded 256-byte row pitch.
    let mut base = tex(32, 32, 0, true);
    base[4..8].copy_from_slice(&241106027u32.to_le_bytes());
    base[28..32].copy_from_slice(&0x2001u32.to_le_bytes());
    let mut full = tex(64, 64, 0, false);
    full.truncate(40);
    full[4..8].copy_from_slice(&241106027u32.to_le_bytes());
    full[15] = 32;
    for (offset, size) in [(72u64, 16384u32), (16456, 8192)] {
        full.extend(offset.to_le_bytes());
        full.extend(256u32.to_le_bytes());
        full.extend(size.to_le_bytes());
    }
    for value in [152u32, 0, 8192, 152] {
        full.extend(value.to_le_bytes());
    }
    // GDeflateWrapper output for 16384 zero bytes.
    full.extend([4, 251, 1, 0, 1, 0, 1, 0, 140, 0, 0, 0, 99, 0, 0, 0, 163, 252, 63, 0]);
    full.resize(88 + 152, 0);
    full.resize(full.len() + 8192, 0x33);
    let dir = tempfile::tempdir().unwrap();
    let path = "natives/STM/ui/logo.tex.241106027";
    let archive = open(
        dir.path(),
        &[(path, base), ("natives/STM/streaming/ui/logo.tex.241106027", full)],
    );
    let color = image::Rgba([255, 0, 0, 255]);
    let picture = image::RgbaImage::from_pixel(64, 64, color);
    let replaced = archive
        .replace_texture(archive.resolve(path).unwrap(), &picture)
        .unwrap();
    assert_eq!(replaced.len(), 2);
    let base = Tex::from_bytes(replaced[0].bytes.clone()).unwrap();
    let full = Tex::from_bytes(replaced[1].bytes.clone()).unwrap();
    assert_eq!(base.layout, Layout::Plain);
    assert!(base.header.has_streaming());
    let Layout::GDeflate(entries) = &full.layout else {
        panic!("lost storage index")
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].compressed_offset, entries[0].compressed_size);
    assert_eq!(&full.as_bytes()[88..90], &[4, 251]);
    assert_eq!(full.stored_mip(0, 1).unwrap()[128..256], [0x33; 128]);
    for part in [&base, &full] {
        for level in 0..part.mip_count() {
            assert!(part.to_rgba_image(level).unwrap().pixels().all(|p| *p == color));
        }
    }
}

#[cfg(feature = "encode")]
#[test]
fn replacement_writes_a_multi_tile_directory_for_the_streamed_copy() {
    use re_tex::tex::Layout;

    let dir = tempfile::tempdir().unwrap();
    let path = "natives/STM/ui/large.tex.241106027";
    let mut base = tex(64, 64, 0, true);
    base[4..8].copy_from_slice(&241106027u32.to_le_bytes());
    base[28..32].copy_from_slice(&0x6001u32.to_le_bytes());
    let mut full = tex(512, 512, 0, false);
    full[4..8].copy_from_slice(&241106027u32.to_le_bytes());
    // The input has one indexed mip stored verbatim.
    full.splice(56..56, [512u32 * 512 * 4, 0].into_iter().flat_map(u32::to_le_bytes));
    let archive = open(
        dir.path(),
        &[(path, base), ("natives/STM/streaming/ui/large.tex.241106027", full)],
    );
    // Different runs per tile make a constant stride or a swapped directory entry visible.
    let picture = image::RgbaImage::from_fn(512, 512, |x, y| {
        image::Rgba([(x >> (y / 32 % 8)) as u8, (y / 32) as u8, 0, 255])
    });
    let parts = archive
        .replace_texture(archive.resolve(path).unwrap(), &picture)
        .unwrap();
    let full = Tex::from_bytes(parts[1].bytes.clone()).unwrap();
    assert!(matches!(full.layout, Layout::GDeflate(_)));
    let stream = &full.as_bytes()[64..];
    assert_eq!(&stream[..4], &[4, 251, 16, 0]);
    let directory: Vec<_> = stream[8..72]
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes(word.try_into().unwrap()) as usize)
        .collect();
    assert!(directory[1..].windows(2).all(|w| w[0] < w[1]));
    assert_eq!(directory[15] + directory[0], stream.len() - 72);
    assert_eq!(full.to_rgba_image(0).unwrap(), picture);
}
