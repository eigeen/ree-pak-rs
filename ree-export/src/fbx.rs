//! Binary FBX 7.4, the version other programs read most widely.
use std::io::{self, Write};

use crate::{Animation, Textures, triangles, unit};
use ree_formats::{
    AlbedoAlpha, Bone, PreviewModel, PreviewSubmesh,
    math::{Matrix, local},
    motion::Track,
};

const VERSION: u32 = 7400;
/// The format wants an ID made from the creation time; this pair is the one other writers use for a fixed time.
const CREATION_TIME: &str = "1970-01-01 10:00:00:000";
const FILE_ID: [u8; 16] = [0x28, 0xb3, 0x2a, 0xeb, 0xb6, 0x24, 0xcc, 0xc2, 0xbf, 0xc8, 0xb0, 0x2a, 0xa9, 0x2b, 0xfc, 0xf1];
const FOOTER_ID: [u8; 16] = [0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e];
const FOOTER_END: [u8; 16] = [0xf8, 0x5a, 0x8c, 0x6a, 0xde, 0xf5, 0xd9, 0x7e, 0xec, 0xe9, 0x0c, 0xe3, 0x75, 0x8f, 0x29, 0x0b];
/// Ends a list of nodes: the header of a node without anything.
const END: [u8; 13] = [0; 13];

enum Property<'a> {
    Bool(bool),
    I32(i32),
    I64(i64),
    F64(f64),
    Text(&'a str),
    Bytes(&'a [u8]),
    I32s(Vec<i32>),
    I64s(Vec<i64>),
    F32s(Vec<f32>),
    F64s(Vec<f64>),
}
use Property::{Bool, Bytes, F32s, F64, F64s, I32, I32s, I64, I64s, Text};

struct Writer {
    data: Vec<u8>,
}

impl Writer {
    /// A node with its properties, and the nodes `children` adds inside.
    fn node(&mut self, name: &str, properties: &[Property<'_>], children: impl FnOnce(&mut Self)) {
        let start = self.data.len();
        self.data.extend([0; 4]); // where it ends
        self.data.extend((properties.len() as u32).to_le_bytes());
        self.data.extend([0; 4]); // the properties' size
        self.data.push(name.len() as u8);
        self.data.extend(name.as_bytes());
        let from = self.data.len();
        for property in properties {
            self.property(property);
        }
        let size = (self.data.len() - from) as u32;
        self.data[start + 8..start + 12].copy_from_slice(&size.to_le_bytes());
        let inside = self.data.len();
        children(self);
        if self.data.len() > inside || properties.is_empty() {
            self.data.extend(END);
        }
        let end = self.data.len() as u32;
        self.data[start..start + 4].copy_from_slice(&end.to_le_bytes());
    }

    fn leaf(&mut self, name: &str, properties: &[Property<'_>]) {
        self.node(name, properties, |_| {});
    }

    fn property(&mut self, property: &Property<'_>) {
        let data = &mut self.data;
        let mut bytes = |tag: u8, bytes: &[u8]| {
            data.push(tag);
            data.extend((bytes.len() as u32).to_le_bytes());
            data.extend(bytes);
        };
        match property {
            Text(text) => bytes(b'S', text.as_bytes()),
            Bytes(value) => bytes(b'R', value),
            Bool(value) => data.extend([b'C', u8::from(*value)]),
            I32(value) => {
                data.push(b'I');
                data.extend(value.to_le_bytes());
            }
            I64(value) => {
                data.push(b'L');
                data.extend(value.to_le_bytes());
            }
            F64(value) => {
                data.push(b'D');
                data.extend(value.to_le_bytes());
            }
            I32s(values) => {
                self.array(b'i', values.len(), 4);
                values.iter().for_each(|value| self.data.extend(value.to_le_bytes()));
            }
            I64s(values) => {
                self.array(b'l', values.len(), 8);
                values.iter().for_each(|value| self.data.extend(value.to_le_bytes()));
            }
            F32s(values) => {
                self.array(b'f', values.len(), 4);
                values.iter().for_each(|value| self.data.extend(value.to_le_bytes()));
            }
            F64s(values) => {
                self.array(b'd', values.len(), 8);
                values.iter().for_each(|value| self.data.extend(value.to_le_bytes()));
            }
        }
    }

    /// The start of an array that is not compressed.
    fn array(&mut self, tag: u8, count: usize, width: usize) {
        self.data.push(tag);
        for value in [count as u32, 0, (count * width) as u32] {
            self.data.extend(value.to_le_bytes());
        }
    }

    /// One entry of a `Properties70` list.
    fn setting(&mut self, name: &str, kind: &str, label: &str, flags: &str, values: &[Property<'_>]) {
        let start = self.data.len();
        self.leaf("P", &[Text(name), Text(kind), Text(label), Text(flags)]);
        // The values follow in the same property list.
        for value in values {
            self.property(value);
        }
        let count = 4 + values.len() as u32;
        self.data[start + 4..start + 8].copy_from_slice(&count.to_le_bytes());
        let size = (self.data.len() - start - 14) as u32;
        self.data[start + 8..start + 12].copy_from_slice(&size.to_le_bytes());
        let end = self.data.len() as u32;
        self.data[start..start + 4].copy_from_slice(&end.to_le_bytes());
    }

    fn int(&mut self, name: &str, value: i32) {
        self.setting(name, "int", "Integer", "", &[I32(value)]);
    }

    fn vector(&mut self, name: &str, kind: &str, [x, y, z]: [f64; 3]) {
        self.setting(name, kind, "", "A", &[F64(x), F64(y), F64(z)]);
    }
}

/// A name with its class, as object nodes have them.
fn named(name: &str, class: &str) -> String {
    format!("{name}\0\u{1}{class}")
}

/// What each object is called in the connections.
#[derive(Clone, Copy)]
#[repr(i64)]
enum Id {
    Armature = 1,
    ArmatureAttribute,
    Pose,
    Geometry = 1 << 32,
    Mesh = 2 << 32,
    Skin = 3 << 32,
    Bone = 4 << 32,
    BoneAttribute = 5 << 32,
    Material = 6 << 32,
    Texture = 7 << 32,
    Video = 8 << 32,
    Stack = 9 << 32,
    Layer = 10 << 32,
    /// Followed by one range for each mesh.
    Cluster = 1 << 48,
    /// Followed by one range for each animation.
    Curve = 1 << 56,
}

impl Id {
    fn of(self, index: usize) -> i64 {
        self as i64 + index as i64
    }
    fn cluster(mesh: usize, bone: usize) -> i64 {
        Self::Cluster.of(mesh << 20 | bone)
    }
    /// The curves of a bone's part, which follow it.
    fn curves(animation: usize, bone: usize, part: usize) -> i64 {
        Self::Curve.of(animation << 24 | bone << 4 | part << 2)
    }
}

/// Writes the model as a binary `.fbx`.
pub fn write_fbx(model: &PreviewModel, textures: &Textures, animations: &[Animation], out: &mut impl Write) -> io::Result<()> {
    let mut meshes = Vec::new();
    for mesh in &model.meshes {
        let indices = triangles(mesh).ok_or_else(|| io::Error::other("A face names a missing vertex"))?;
        if !indices.is_empty() {
            meshes.push(Part { mesh, indices, clusters: clusters(model, mesh) });
        }
    }
    let skinned = meshes.iter().any(|part| !part.clusters.is_empty());
    let bones = if skinned { model.bones.len() } else { 0 };

    let animations = if skinned { animations } else { &[] };
    let curves: Vec<Vec<Curves>> = animations.iter().map(|animation| curves(animation, bones)).collect();
    let curve_nodes: usize = curves.iter().map(Vec::len).sum();

    let mut w = Writer { data: Vec::new() };
    w.data.extend(b"Kaydara FBX Binary  \0\x1a\0");
    w.data.extend(VERSION.to_le_bytes());
    header(&mut w, animations);
    let skins = meshes.iter().filter(|part| !part.clusters.is_empty()).count();
    let clusters: usize = meshes.iter().map(|part| part.clusters.len()).sum();
    let kinds = [
        ("GlobalSettings", 1),
        ("Geometry", meshes.len()),
        ("Model", meshes.len() + bones + usize::from(skinned)),
        ("NodeAttribute", bones + usize::from(skinned)),
        ("Deformer", skins + clusters),
        ("Pose", usize::from(skinned)),
        ("Material", model.materials.len()),
        ("Texture", textures.images.len()),
        ("Video", textures.images.len()),
        ("AnimationStack", animations.len()),
        ("AnimationLayer", animations.len()),
        ("AnimationCurveNode", curve_nodes),
        ("AnimationCurve", curve_nodes * 3),
    ];
    w.node("Definitions", &[], |w| {
        w.leaf("Version", &[I32(100)]);
        w.leaf("Count", &[I32(kinds.iter().map(|(_, count)| *count as i32).sum())]);
        for (kind, count) in kinds.into_iter().filter(|(_, count)| *count > 0) {
            w.node("ObjectType", &[Text(kind)], |w| w.leaf("Count", &[I32(count as i32)]));
        }
    });
    w.node("Objects", &[], |w| {
        for (index, part) in meshes.iter().enumerate() {
            geometry(w, index, part);
        }
        for (index, part) in meshes.iter().enumerate() {
            w.node("Model", &[I64(Id::Mesh.of(index)), Text(&named(&part.mesh.name, "Model")), Text("Mesh")], |w| {
                w.leaf("Version", &[I32(232)]);
                w.node("Properties70", &[], |w| w.int("DefaultAttributeIndex", 0));
                w.leaf("Shading", &[Bool(true)]);
                w.leaf("Culling", &[Text("CullingOff")]);
            });
        }
        if skinned {
            skeleton(w, model, meshes.len());
        }
        for (index, part) in meshes.iter().enumerate().filter(|(_, part)| !part.clusters.is_empty()) {
            skin(w, model, index, part);
        }
        for (index, material) in model.materials.iter().enumerate() {
            w.node("Material", &[I64(Id::Material.of(index)), Text(&named(&material.name, "Material")), Text("")], |w| {
                w.leaf("Version", &[I32(102)]);
                w.leaf("ShadingModel", &[Text("phong")]);
                w.leaf("MultiLayer", &[I32(0)]);
                w.node("Properties70", &[], |w| {
                    w.vector("DiffuseColor", "Color", [0.8; 3]);
                    w.vector("SpecularColor", "Color", [0.2; 3]);
                });
            });
        }
        images(w, textures);
        for (index, (animation, curves)) in animations.iter().zip(&curves).enumerate() {
            stack(w, index, animation, curves);
        }
    });
    w.node("Connections", &[], |w| {
        let mut object = |child, parent| w.leaf("C", &[Text("OO"), I64(child), I64(parent)]);
        for (index, part) in meshes.iter().enumerate() {
            object(Id::Mesh.of(index), 0);
            object(Id::Geometry.of(index), Id::Mesh.of(index));
            if part.mesh.material_index < model.materials.len() {
                object(Id::Material.of(part.mesh.material_index), Id::Mesh.of(index));
            }
            if !part.clusters.is_empty() {
                object(Id::Skin.of(index), Id::Geometry.of(index));
            }
            for &(bone, _) in &part.clusters {
                object(Id::cluster(index, bone), Id::Skin.of(index));
                object(Id::Bone.of(bone), Id::cluster(index, bone));
            }
        }
        if skinned {
            object(Id::Armature as i64, 0);
            object(Id::ArmatureAttribute as i64, Id::Armature as i64);
        }
        for (index, bone) in model.bones[..bones].iter().enumerate() {
            object(Id::Bone.of(index), bone.parent.map_or(Id::Armature as i64, |parent| Id::Bone.of(parent)));
            object(Id::BoneAttribute.of(index), Id::Bone.of(index));
        }
        for index in 0..textures.images.len() {
            object(Id::Video.of(index), Id::Texture.of(index));
        }
        for (index, own) in textures.materials.iter().enumerate() {
            let opacity = own.albedo.filter(|_| model.materials[index].albedo_alpha == AlbedoAlpha::Opacity);
            for (image, slot) in [(own.albedo, "DiffuseColor"), (opacity, "TransparencyFactor"), (own.normal, "NormalMap"), (own.metal, "ReflectionFactor")] {
                if let Some(image) = image {
                    w.leaf("C", &[Text("OP"), I64(Id::Texture.of(image)), I64(Id::Material.of(index)), Text(slot)]);
                }
            }
        }
        for (index, curves) in curves.iter().enumerate() {
            w.leaf("C", &[Text("OO"), I64(Id::Layer.of(index)), I64(Id::Stack.of(index))]);
            for Curves { bone, part, .. } in curves {
                let node = Id::curves(index, *bone, *part as usize);
                w.leaf("C", &[Text("OO"), I64(node), I64(Id::Layer.of(index))]);
                w.leaf("C", &[Text("OP"), I64(node), I64(Id::Bone.of(*bone)), Text(part.property())]);
                for (axis, name) in AXES.into_iter().enumerate() {
                    w.leaf("C", &[Text("OP"), I64(node + 1 + axis as i64), I64(node), Text(name)]);
                }
            }
        }
    });
    footer(&mut w);
    if w.data.len() > u32::MAX as usize {
        return Err(io::Error::other("The model is too large for an FBX file"));
    }
    out.write_all(&w.data)
}

struct Part<'a> {
    mesh: &'a PreviewSubmesh,
    indices: &'a [u32],
    clusters: Vec<(usize, Vec<(i32, f64)>)>,
}

/// The vertices each bone moves, with how much.
fn clusters(model: &PreviewModel, mesh: &PreviewSubmesh) -> Vec<(usize, Vec<(i32, f64)>)> {
    if mesh.skin.per_vertex == 0 || model.bones.is_empty() {
        return Vec::new();
    }
    let mut moved = vec![Vec::new(); model.bones.len()];
    for vertex in 0..mesh.positions.len() {
        for (bone, weight) in mesh.skin.influences(vertex) {
            moved[usize::from(bone)].push((vertex as i32, f64::from(weight)));
        }
    }
    moved.into_iter().enumerate().filter(|(_, vertices)| !vertices.is_empty()).collect()
}

fn header(w: &mut Writer, animations: &[Animation]) {
    w.node("FBXHeaderExtension", &[], |w| {
        w.leaf("FBXHeaderVersion", &[I32(1003)]);
        w.leaf("FBXVersion", &[I32(VERSION as i32)]);
        w.leaf("EncryptionType", &[I32(0)]);
        w.leaf("Creator", &[Text("REE Pak Tool")]);
    });
    w.leaf("FileId", &[Bytes(&FILE_ID)]);
    w.leaf("CreationTime", &[Text(CREATION_TIME)]);
    w.leaf("Creator", &[Text("REE Pak Tool")]);
    w.node("GlobalSettings", &[], |w| {
        w.leaf("Version", &[I32(1000)]);
        w.node("Properties70", &[], |w| {
            // Y up, Z to the front, and centimeters to a unit.
            for (name, value) in [("UpAxis", 1), ("UpAxisSign", 1), ("FrontAxis", 2), ("FrontAxisSign", 1), ("CoordAxis", 0), ("CoordAxisSign", 1)] {
                w.int(name, value);
            }
            w.setting("UnitScaleFactor", "double", "Number", "", &[F64(100.)]);
            w.setting("OriginalUnitScaleFactor", "double", "Number", "", &[F64(100.)]);
            if let Some(animation) = animations.first() {
                // A rate of its own rather than one of the format's list.
                w.setting("TimeMode", "enum", "", "", &[I32(14)]);
                w.setting("CustomFrameRate", "double", "Number", "", &[F64(animation.fps.into())]);
            }
        });
    });
    w.node("Documents", &[], |w| {
        w.leaf("Count", &[I32(1)]);
        w.node("Document", &[I64(Id::Pose as i64 + 1), Text(""), Text("Scene")], |w| w.leaf("RootNode", &[I64(0)]));
    });
    w.leaf("References", &[]);
}

fn footer(w: &mut Writer) {
    w.data.extend(END);
    w.data.extend(FOOTER_ID);
    w.data.extend([0; 4]);
    // Always some padding, a whole block when already aligned.
    w.data.resize((w.data.len() + 1).next_multiple_of(16), 0);
    w.data.extend(VERSION.to_le_bytes());
    w.data.extend([0; 120]);
    w.data.extend(FOOTER_END);
}

fn doubles<const N: usize>(values: &[[f32; N]]) -> Vec<f64> {
    values.iter().flatten().map(|&value| f64::from(value)).collect()
}

fn geometry(w: &mut Writer, index: usize, part: &Part<'_>) {
    let Part { mesh, indices, .. } = part;
    let corners = || indices.iter().map(|&vertex| vertex as i32).collect::<Vec<_>>();
    w.node("Geometry", &[I64(Id::Geometry.of(index)), Text(&named(&mesh.name, "Geometry")), Text("Mesh")], |w| {
        w.leaf("GeometryVersion", &[I32(124)]);
        w.leaf("Vertices", &[F64s(doubles(&mesh.positions))]);
        // A face's last corner is stored inverted.
        let faces = corners().chunks_exact(3).flat_map(|face| [face[0], face[1], !face[2]]).collect();
        w.leaf("PolygonVertexIndex", &[I32s(faces)]);
        let layer = |w: &mut Writer, kind: &str, set: usize, name: &str, mapping: &str, reference: &str, values: &str, data: Vec<f64>, indices: Option<(&str, Vec<i32>)>| {
            w.node(kind, &[I32(set as i32)], |w| {
                w.leaf("Version", &[I32(101)]);
                w.leaf("Name", &[Text(name)]);
                w.leaf("MappingInformationType", &[Text(mapping)]);
                w.leaf("ReferenceInformationType", &[Text(reference)]);
                w.leaf(values, &[F64s(data)]);
                if let Some((name, indices)) = indices {
                    w.leaf(name, &[I32s(indices)]);
                }
            });
        };
        let mut layers = vec![vec!["LayerElementMaterial"]];
        if !mesh.normals.is_empty() {
            let normals: Vec<_> = mesh.normals.iter().map(|&normal| unit(normal)).collect();
            layer(w, "LayerElementNormal", 0, "", "ByVertice", "Direct", "Normals", doubles(&normals), None);
            layers[0].push("LayerElementNormal");
        }
        if !mesh.colors.is_empty() {
            let colors = mesh.colors.iter().flatten().map(|&value| f64::from(value) / 255.).collect();
            layer(w, "LayerElementColor", 0, "Color", "ByPolygonVertex", "IndexToDirect", "Colors", colors, Some(("ColorIndex", corners())));
            layers[0].push("LayerElementColor");
        }
        for (set, uvs) in std::iter::once(&mesh.uvs).chain(&mesh.more_uvs).filter(|uvs| !uvs.is_empty()).enumerate() {
            // Here V goes up.
            let uvs = uvs.iter().flat_map(|&[u, v]| [f64::from(u), 1. - f64::from(v)]).collect();
            let name = format!("UVMap{set}");
            layer(w, "LayerElementUV", set, &name, "ByPolygonVertex", "IndexToDirect", "UV", uvs, Some(("UVIndex", corners())));
            layers.resize_with(layers.len().max(set + 1), Vec::new);
            layers[set].push("LayerElementUV");
        }
        w.node("LayerElementMaterial", &[I32(0)], |w| {
            w.leaf("Version", &[I32(101)]);
            w.leaf("Name", &[Text("")]);
            w.leaf("MappingInformationType", &[Text("AllSame")]);
            w.leaf("ReferenceInformationType", &[Text("IndexToDirect")]);
            w.leaf("Materials", &[I32s(vec![0])]);
        });
        for (set, elements) in layers.iter().enumerate() {
            w.node("Layer", &[I32(set as i32)], |w| {
                w.leaf("Version", &[I32(100)]);
                for element in elements {
                    w.node("LayerElement", &[], |w| {
                        w.leaf("Type", &[Text(element)]);
                        w.leaf("TypedIndex", &[I32(if *element == "LayerElementUV" { set as i32 } else { 0 })]);
                    });
                }
            });
        }
    });
}

const IDENTITY: Matrix = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];

/// The bones under one node, and the pose the meshes were bound to them in.
fn skeleton(w: &mut Writer, model: &PreviewModel, meshes: usize) {
    w.node("NodeAttribute", &[I64(Id::ArmatureAttribute as i64), Text(&named("Armature", "NodeAttribute")), Text("Null")], |w| {
        w.leaf("TypeFlags", &[Text("Null")]);
    });
    w.node("Model", &[I64(Id::Armature as i64), Text(&named("Armature", "Model")), Text("Null")], |w| {
        w.leaf("Version", &[I32(232)]);
        w.node("Properties70", &[], |w| w.int("DefaultAttributeIndex", 0));
    });
    for (index, bone) in model.bones.iter().enumerate() {
        w.node("NodeAttribute", &[I64(Id::BoneAttribute.of(index)), Text(&named(&bone.name, "NodeAttribute")), Text("LimbNode")], |w| {
            w.leaf("TypeFlags", &[Text("Skeleton")]);
        });
        let place = local(&model.bones, index);
        w.node("Model", &[I64(Id::Bone.of(index)), Text(&named(&bone.name, "Model")), Text("LimbNode")], |w| {
            w.leaf("Version", &[I32(232)]);
            w.node("Properties70", &[], |w| {
                w.int("DefaultAttributeIndex", 0);
                w.vector("Lcl Translation", "Lcl Translation", place.translation);
                w.vector("Lcl Rotation", "Lcl Rotation", euler(place.rotation));
                w.vector("Lcl Scaling", "Lcl Scaling", place.scale);
            });
        });
    }
    w.node("Pose", &[I64(Id::Pose as i64), Text(&named("", "Pose")), Text("BindPose")], |w| {
        w.leaf("Type", &[Text("BindPose")]);
        w.leaf("Version", &[I32(100)]);
        w.leaf("NbPoseNodes", &[I32((meshes + 1 + model.bones.len()) as i32)]);
        let mut node = |id, matrix: &Matrix| {
            w.node("PoseNode", &[], |w| {
                w.leaf("Node", &[I64(id)]);
                w.leaf("Matrix", &[F64s(matrix.to_vec())]);
            });
        };
        node(Id::Armature as i64, &IDENTITY);
        (0..meshes).for_each(|mesh| node(Id::Mesh.of(mesh), &IDENTITY));
        for (index, bone) in model.bones.iter().enumerate() {
            node(Id::Bone.of(index), &bone.global.map(f64::from));
        }
    });
}

fn skin(w: &mut Writer, model: &PreviewModel, index: usize, part: &Part<'_>) {
    w.node("Deformer", &[I64(Id::Skin.of(index)), Text(&named(&part.mesh.name, "Deformer")), Text("Skin")], |w| {
        w.leaf("Version", &[I32(101)]);
        w.leaf("Link_DeformAcuracy", &[F64(50.)]); // As the format spells it.
    });
    for (bone, vertices) in &part.clusters {
        let Bone { name, global, inverse, .. } = &model.bones[*bone];
        w.node("Deformer", &[I64(Id::cluster(index, *bone)), Text(&named(name, "SubDeformer")), Text("Cluster")], |w| {
            w.leaf("Version", &[I32(100)]);
            w.leaf("UserData", &[Text(""), Text("")]);
            w.leaf("Indexes", &[I32s(vertices.iter().map(|(vertex, _)| *vertex).collect())]);
            w.leaf("Weights", &[F64s(vertices.iter().map(|(_, weight)| *weight).collect())]);
            w.leaf("Transform", &[F64s(inverse.map(f64::from).to_vec())]);
            w.leaf("TransformLink", &[F64s(global.map(f64::from).to_vec())]);
        });
    }
}

fn images(w: &mut Writer, textures: &Textures) {
    for (index, image) in textures.images.iter().enumerate() {
        let file = format!("{}.png", image.name);
        w.node("Video", &[I64(Id::Video.of(index)), Text(&named(&image.name, "Video")), Text("Clip")], |w| {
            w.leaf("Type", &[Text("Clip")]);
            w.node("Properties70", &[], |w| w.setting("Path", "KString", "XRefUrl", "", &[Text(&file)]));
            w.leaf("UseMipMap", &[I32(0)]);
            w.leaf("Filename", &[Text(&file)]);
            w.leaf("RelativeFilename", &[Text(&file)]);
            w.leaf("Content", &[Bytes(&image.png)]);
        });
        w.node("Texture", &[I64(Id::Texture.of(index)), Text(&named(&image.name, "Texture")), Text("")], |w| {
            w.leaf("Type", &[Text("TextureVideoClip")]);
            w.leaf("Version", &[I32(202)]);
            w.leaf("TextureName", &[Text(&named(&image.name, "Texture"))]);
            w.leaf("Media", &[Text(&named(&image.name, "Video"))]);
            w.leaf("FileName", &[Text(&file)]);
            w.leaf("RelativeFilename", &[Text(&file)]);
            w.leaf("ModelUVTranslation", &[F64(0.), F64(0.)]);
            w.leaf("ModelUVScaling", &[F64(1.), F64(1.)]);
            w.leaf("Texture_Alpha_Source", &[Text("None")]);
        });
    }
}

const AXES: [&str; 3] = ["d|X", "d|Y", "d|Z"];
/// The format's units of time in a second.
const SECOND: f64 = 46_186_158_000.;

#[derive(Clone, Copy)]
enum Transform {
    Translation,
    Rotation,
    Scale,
}

impl Transform {
    fn property(self) -> &'static str {
        ["Lcl Translation", "Lcl Rotation", "Lcl Scaling"][self as usize]
    }
}

/// How one part of a bone's place changes: the frame of each key, and its three numbers.
struct Curves {
    bone: usize,
    part: Transform,
    keys: Vec<(f32, [f64; 3])>,
}

fn curves(animation: &Animation, bones: usize) -> Vec<Curves> {
    let plain = |track: &Track<3>| track.frames.iter().zip(&track.values).map(|(&frame, value)| (frame, value.map(f64::from))).collect();
    let mut found = Vec::new();
    for bone in 0..bones {
        let Some(moved) = animation.motion.channel(bone) else { continue };
        let mut add = |part, keys: Option<Vec<_>>| found.extend(keys.map(|keys| Curves { bone, part, keys }));
        add(Transform::Translation, moved.translation.as_ref().map(plain));
        add(Transform::Rotation, moved.rotation.as_ref().map(angles));
        add(Transform::Scale, moved.scale.as_ref().map(plain));
    }
    found
}

/// Rotations as angles, a key on every frame between the first and the last: angles do not run straight between two
/// rotations. Each key is the nearest to the one before of the ways to write it.
fn angles(track: &Track<4>) -> Vec<(f32, [f64; 3])> {
    let (first, last) = (track.frames[0], track.frames[track.frames.len() - 1]);
    let mut before: Option<[f64; 3]> = None;
    let mut keys = Vec::new();
    let mut frame = first;
    loop {
        let [x, y, z] = euler(track.at(frame).map(f64::from));
        let angles = match before {
            None => [x, y, z],
            Some(before) => {
                let near = |angles: [f64; 3]| std::array::from_fn(|i| angles[i] + ((before[i] - angles[i]) / 360.).round() * 360.);
                let far = |angles: &[f64; 3]| angles.iter().zip(before).map(|(a, b)| (a - b).abs()).sum::<f64>();
                let ways: [[f64; 3]; 2] = [near([x, y, z]), near([x + 180., 180. - y, z + 180.])];
                if far(&ways[1]) < far(&ways[0]) { ways[1] } else { ways[0] }
            }
        };
        before = Some(angles);
        keys.push((frame, angles));
        if frame >= last {
            return keys;
        }
        frame = (frame.floor() + 1.).min(last);
    }
}

fn stack(w: &mut Writer, index: usize, animation: &Animation, curves: &[Curves]) {
    let time = |frame: f32| (f64::from(frame) / f64::from(animation.fps) * SECOND).round() as i64;
    w.node("AnimationStack", &[I64(Id::Stack.of(index)), Text(&named(&animation.name, "AnimStack")), Text("")], |w| {
        w.node("Properties70", &[], |w| {
            for name in ["LocalStop", "ReferenceStop"] {
                w.setting(name, "KTime", "Time", "", &[I64(time(animation.end))]);
            }
        });
    });
    w.leaf("AnimationLayer", &[I64(Id::Layer.of(index)), Text(&named(&animation.name, "AnimLayer")), Text("")]);
    for Curves { bone, part, keys } in curves {
        let node = Id::curves(index, *bone, *part as usize);
        let start = keys[0].1;
        w.node("AnimationCurveNode", &[I64(node), Text(&named(["T", "R", "S"][*part as usize], "AnimCurveNode")), Text("")], |w| {
            w.node("Properties70", &[], |w| {
                for (axis, name) in AXES.into_iter().enumerate() {
                    w.setting(name, "Number", "", "A", &[F64(start[axis])]);
                }
            });
        });
        for axis in 0..3 {
            w.node("AnimationCurve", &[I64(node + 1 + axis as i64), Text(&named("", "AnimCurve")), Text("")], |w| {
                w.leaf("Default", &[F64(start[axis])]);
                w.leaf("KeyVer", &[I32(4008)]);
                w.leaf("KeyTime", &[I64s(keys.iter().map(|(frame, _)| time(*frame)).collect())]);
                w.leaf("KeyValueFloat", &[F32s(keys.iter().map(|(_, value)| value[axis] as f32).collect())]);
                // One set of attributes for all keys: straight lines between them.
                w.leaf("KeyAttrFlags", &[I32s(vec![0x6104])]);
                w.leaf("KeyAttrDataFloat", &[F32s(vec![0.; 4])]);
                w.leaf("KeyAttrRefCount", &[I32s(vec![keys.len() as i32])]);
            });
        }
    }
}

/// Degrees around X, then Y, then Z.
fn euler([x, y, z, w]: [f64; 4]) -> [f64; 3] {
    let sine = (2. * (w * y - z * x)).clamp(-1., 1.);
    let angles = if sine.abs() > 0.999_999_9 {
        // Looking straight along an axis, X and Z turn the same way: X takes the whole turn.
        [2. * x.atan2(w), sine.signum() * std::f64::consts::FRAC_PI_2, 0.]
    } else {
        [
            (2. * (w * x + y * z)).atan2(1. - 2. * (x * x + y * y)),
            sine.asin(),
            (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z)),
        ]
    };
    angles.map(f64::to_degrees)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn all the way around, whose angles would jump at a half turn, comes out in even steps.
    #[test]
    fn angles_run_on_past_a_half_turn() {
        let turn = |degrees: f32| {
            let (sin, cos) = (degrees.to_radians() / 2.).sin_cos();
            [0., sin, 0., cos]
        };
        let track = Track { frames: vec![0., 4., 8.], values: vec![turn(0.), turn(120.), turn(240.)] };
        let keys = angles(&track);
        assert_eq!(keys.iter().map(|(frame, _)| *frame).collect::<Vec<_>>(), (0..=8).map(|v| v as f32).collect::<Vec<_>>());
        assert!(keys.windows(2).all(|pair| (0..3).all(|i| (pair[1].1[i] - pair[0].1[i]).abs() < 40.)), "{keys:?}");
    }

    #[test]
    fn euler_angles_turn_the_same_way() {
        let half = |degrees: f64| (degrees.to_radians() / 2.).sin_cos();
        for [x, y, z] in [[30., 40., 50.], [-170., 80., 100.], [20., 90., 0.], [-35., -90., 0.]] {
            let ((sx, cx), (sy, cy), (sz, cz)) = (half(x), half(y), half(z));
            let turn = [
                sx * cy * cz - cx * sy * sz,
                cx * sy * cz + sx * cy * sz,
                cx * cy * sz - sx * sy * cz,
                cx * cy * cz + sx * sy * sz,
            ];
            let found = euler(turn);
            assert!(found.iter().zip([x, y, z]).all(|(a, b)| (a - b).abs() < 1e-4), "{found:?} is not {:?}", [x, y, z]);
        }
    }
}
