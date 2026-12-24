use std::fs::{self, File};
use std::io::Write;

use ree_pak_core::utf16_hash::Utf16HashExt;
use ree_pak_core::write::{FileOptions, PakWriter};

use super::*;
use crate::archive::tests::write_pak;

#[test]
fn reports_package_counts_and_earlier_versions_from_nearest_to_farthest() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.pak");
    let patch = dir.path().join("patch.pak");
    let latest = dir.path().join("latest.pak");
    let name = "natives/a.tex.1";
    write_pak(&base, &[(name, b"old"), ("unknown.tex", b"unknown")]);
    write_pak(&patch, &[(name, b"previous")]);
    write_pak(&latest, &[(name, b"new!")]);
    let names = b"natives/a.tex.1\n";
    let archive = Archive::open_with_list(&[base.clone(), patch, latest], Some(&mut names.as_slice())).unwrap();
    let id = archive.resolve(name).unwrap();

    let summaries = archive.pak_summaries();
    assert_eq!(
        summaries
            .iter()
            .map(|p| (p.entries, p.provides, p.overridden))
            .collect::<Vec<_>>(),
        [(2, 1, 1), (1, 0, 1), (1, 1, 0)]
    );
    assert_eq!(summaries[0].bytes, fs::metadata(base).unwrap().len());
    assert_eq!(summaries[0].name, "base.pak");
    let Details::File(file) = archive.details(id).unwrap() else {
        panic!("expected a file")
    };
    assert_eq!(file.path, name);
    assert_eq!((file.named, file.size, file.compressed_size, file.pak), (true, 4, 4, 2));
    assert_eq!(file.overrides, [Override { pak: 1, size: 8 }, Override { pak: 0, size: 3 }]);
    let moved = archive.reordered(&[2, 0, 1]).unwrap();
    let Details::File(winner) = moved.details(moved.resolve(name).unwrap()).unwrap() else { panic!() };
    assert_eq!((winner.size, winner.pak), (8, 2));
    assert_eq!(winner.overrides, [Override { pak: 1, size: 3 }, Override { pak: 0, size: 4 }]);
    let removed = moved.reordered(&[0, 1]).unwrap();
    let Details::File(winner) = removed.details(removed.resolve(name).unwrap()).unwrap() else { panic!() };
    assert_eq!((winner.size, winner.pak), (3, 1));
    assert_eq!(winner.overrides, [Override { pak: 0, size: 4 }]);
    assert_eq!(removed.pak_summaries()[1].provides, 2);
    assert_eq!(removed.pak_summaries()[0].overridden, 1);
    let Details::Folder(folder) = archive.details(archive.resolve("natives").unwrap()).unwrap() else {
        panic!("expected a folder")
    };
    assert_eq!(
        folder,
        FolderDetails {
            path: "natives".into(),
            file_count: 1,
            size: 4
        }
    );
    let unknown = archive
        .folders(archive.root())
        .into_iter()
        .find(|&id| archive.path(id) == "_Unknown")
        .unwrap();
    let Details::File(unknown_file) = archive.details(archive.tree().children(unknown)[0]).unwrap() else {
        panic!("expected a file")
    };
    assert!(!unknown_file.named);
    assert!(unknown_file.path.ends_with(&format!("{:016X}", unknown_file.hash)));
    assert!(archive.details(u32::MAX).is_none());
}

#[test]
fn previews_text_and_binary_and_limits_decompressed_output() {
    let dir = tempfile::tempdir().unwrap();
    let pak = dir.path().join("preview.pak");
    let text = "hello 世界";
    let binary = b"TEX\0\x01\x02\x03\x04\xff";
    let mut utf16 = vec![0xff, 0xfe];
    utf16.extend("hello".encode_utf16().flat_map(u16::to_le_bytes));
    let samples = [
        ("text.txt", text.as_bytes()),
        ("binary.tex.1", binary.as_slice()),
        ("wide.txt", utf16.as_slice()),
    ];
    let mut writer = PakWriter::new(File::create(&pak).unwrap(), 3);
    for (name, data) in samples {
        // PakWriter records the compression flag but expects the caller to encode the payload.
        let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        writer
            .start_file(name, FileOptions::default().with_compression_type(CompressionType::Deflate))
            .unwrap();
        writer.write_all(&encoder.finish().unwrap()).unwrap();
    }
    writer.finish().unwrap();
    let mut encoded = fs::read(&pak).unwrap();
    for (i, (_, data)) in samples.iter().enumerate() {
        let length = 16 + i * 48 + 24;
        encoded[length..length + 8].copy_from_slice(&(data.len() as u64).to_le_bytes());
    }
    fs::write(&pak, encoded).unwrap();
    let names = b"text.txt\nbinary.tex.1\nwide.txt\n";
    let archive = Archive::open_with_list(&[pak], Some(&mut names.as_slice())).unwrap();
    let peek = |name, limit| archive.preview(archive.resolve(name).unwrap(), limit).unwrap();

    assert_eq!(peek("text.txt", 256).text.as_deref(), Some(text));
    let partial = peek("text.txt", 7);
    assert!(partial.truncated);
    assert_eq!(partial.bytes, &text.as_bytes()[..7]);
    assert_eq!(partial.text.as_deref(), Some("hello "));
    let texture = peek("binary.tex.1", 8);
    assert_eq!(texture.detected_kind, Some("tex"));
    assert_eq!(texture.bytes, binary[..8]);
    assert!(texture.text.is_none());
    assert_eq!(peek("wide.txt", 256).text.as_deref(), Some("hello"));
    assert!(archive.preview(archive.root(), 256).is_err());
}

#[test]
fn previews_a_legacy_stored_entry_using_its_only_length_field() {
    let dir = tempfile::tempdir().unwrap();
    let pak = dir.path().join("v1.pak");
    let payload = b"hello";
    let hash = "old.txt".hash_mixed();
    let mut data = b"KPKA\x02\x00\0\0\x01\0\0\0\0\0\0\0".to_vec();
    data.extend(40u64.to_le_bytes());
    data.extend((payload.len() as u64).to_le_bytes());
    data.extend(hash.to_le_bytes());
    data.extend(payload);
    fs::write(&pak, data).unwrap();
    let archive = Archive::open_with_list(&[pak], Some(&mut b"old.txt\n".as_slice())).unwrap();
    let id = archive.resolve("old.txt").unwrap();

    let preview = archive.preview(id, 3).unwrap();
    assert_eq!(preview.bytes, b"hel");
    assert!(preview.truncated);
    let Details::File(details) = archive.details(id).unwrap() else {
        panic!("expected a file")
    };
    assert_eq!(details.compressed_size, 5);
}
