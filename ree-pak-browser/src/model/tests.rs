use super::*;
use crate::archive::tests::write_pak;
use ree_pak_core::FileNameTable;

/// DMC5 layout, one LOD with a single triangle, optionally referring to an absent external buffer.
fn triangle(streaming: bool) -> Vec<u8> {
    let mut bytes = vec![0; 0x300];
    let mut put = |pos: usize, v: u32| bytes[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
    put(0, u32::from_le_bytes(*b"MESH"));
    put(4, 386270720);
    put(8, 0x300);
    put(24, 0x100);
    put(80, 0x200);
    put(0x100, 1);
    put(0x140, 0x148);
    put(0x148, 0x150);
    put(0x150, 1);
    put(0x158, 0x160);
    put(0x160, 0x170);
    put(0x170, 1 << 8);
    put(0x178, 3);
    put(0x17c, 3);
    put(0x180, (streaming as u32) << 16);
    put(0x184, 3);
    put(0x200, 0x240);
    put(0x208, 0x250);
    put(0x210, 0x274);
    put(0x218, 36);
    put(0x21c, 6);
    put(0x220, 0x10001);
    put(0x240, 12 << 16);
    put(0x25c, 1f32.to_bits());
    put(0x26c, 1f32.to_bits());
    put(0x274, 1 << 16);
    put(0x278, 2);
    bytes
}
#[test]
fn missing_material_is_optional_but_an_external_lod0_buffer_is_required() {
    let t = tempfile::tempdir().unwrap();
    let pak = t.path().join("a.pak");
    let names = [
        "a.mesh.1808312334",
        "b.mesh.1808312334",
        "natives/STM/Streaming/a.mesh.1808312334",
    ];
    write_pak(
        &pak,
        &[
            (names[0], &triangle(false)),
            (names[1], &triangle(true)),
            (names[2], b"buffer"),
        ],
    );
    let a = Archive::open(&[pak], Some(&FileNameTable::from_list(names).unwrap())).unwrap();
    let p = ExportProgress::default();
    assert!(!a.is_model(a.resolve(names[2]).unwrap()));
    let scene = a.model(a.resolve(names[0]).unwrap(), false, &p).unwrap();
    assert_eq!(scene.geometry.meshes[0].indices, [0, 1, 2]);
    assert_eq!(scene.geometry.meshes[0].positions[1], [1., 0., 0.]);
    assert!(scene.textures.is_empty());
    let error = a.model(a.resolve(names[1]).unwrap(), false, &p).err().unwrap();
    assert!(error.to_string().contains("streaming mesh"));
}
/// The oldest layout: materials with one albedo texture each.
fn material_file(materials: &[(&str, &str)]) -> Vec<u8> {
    let mut bytes = b"MDF\0\x01\0".to_vec();
    bytes.extend((materials.len() as u16).to_le_bytes());
    bytes.resize(16 + materials.len() * (64 + 24), 0);
    for (i, (name, texture)) in materials.iter().enumerate() {
        let header = 16 + i * 64;
        let binding = 16 + materials.len() * 64 + i * 24;
        let mut text = |at: usize, value: &str| {
            let end = bytes.len() as u64;
            bytes[at..at + 8].copy_from_slice(&end.to_le_bytes());
            bytes.extend(value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        };
        text(header, name);
        text(binding, "ALBD");
        text(binding + 16, texture);
        bytes[header + 20..header + 24].copy_from_slice(&1u32.to_le_bytes());
        bytes[header + 40..header + 48].copy_from_slice(&(binding as u64).to_le_bytes());
    }
    bytes
}
#[test]
fn materials_come_from_the_nearest_file_that_defines_them() {
    let t = tempfile::tempdir().unwrap();
    let pak = t.path().join("a.pak");
    let names = [
        "natives/STM/tops_1_z.mdf2.10",
        "natives/STM/tops_1.mdf2.10",
        "natives/STM/helm.mdf2.10",
    ];
    write_pak(
        &pak,
        &[
            (names[0], &material_file(&[("body", "variant.tex"), ("belt", "belt.tex")])),
            (names[1], &material_file(&[("body", "own.tex")])),
            (names[2], &material_file(&[("body", "helm.tex"), ("glass", "glass.tex")])),
        ],
    );
    let a = Archive::open(&[pak], Some(&FileNameTable::from_list(names).unwrap())).unwrap();
    let mut res = Resources {
        a: &a,
        p: &ExportProgress::default(),
        preferred: 0,
        dirs: FxHashMap::default(),
    };
    let mut materials = ["body", "belt", "glass", "unknown"].map(|name| PreviewMaterial {
        name: name.into(),
        ..Default::default()
    });
    res.fill_materials("natives/stm/tops_1", &mut materials).unwrap();
    assert_eq!(
        materials.map(|m| m.albedo_texture_path),
        [Some("own.tex"), Some("belt.tex"), Some("glass.tex"), None].map(|v| v.map(str::to_owned))
    );
}
#[test]
fn prefers_same_source_even_under_a_patch_and_honours_streaming_order() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path().join("a.pak");
    let patch = t.path().join("b.pak");
    let names = [
        "natives/STM/hero_a.mdf2.42",
        "natives/STM/hero_a.mdf2.50",
        "natives/STM/body.tex.1",
        "natives/STM/streaming/body.tex.1",
    ];
    write_pak(
        &base,
        &[(names[0], b"original"), (names[2], b"tex"), (names[3], b"high")],
    );
    write_pak(&patch, &[(names[0], b"override"), (names[1], b"other")]);
    let a = Archive::open(&[base, patch], Some(&FileNameTable::from_list(names).unwrap())).unwrap();
    let mut res = Resources {
        a: &a,
        p: &ExportProgress::default(),
        preferred: 0,
        dirs: FxHashMap::default(),
    };
    let m = res.find("natives/stm/hero_a", ".mdf2.").unwrap();
    assert_eq!(res.bytes(m).unwrap(), b"original");
    let mesh = "natives/stm/hero.mesh.1";
    assert!(res.texture(mesh, "missing.tex", false).is_none());
    for (high, i) in [(false, 2), (true, 3)] {
        let r = res.texture(mesh, "@body.tex", high).unwrap();
        assert_eq!(r.node, a.resolve(names[i]).unwrap());
    }
}
