//! Binary glTF 2.0.
use std::{
    collections::HashMap,
    io::{self, Write},
};

use serde_json::{Map, Value, json};

use crate::{Animation, Textures, triangles, unit};
use ree_formats::{AlbedoAlpha, PreviewBounds, PreviewModel, math::local, motion::Track};

const FLOAT: u32 = 5126;
const U32: u32 = 5125;
const U16: u32 = 5123;
const U8: u32 = 5121;
const VERTICES: u32 = 34962;
const INDICES: u32 = 34963;

/// The numbers of the file, and the JSON lists saying where each is.
#[derive(Default)]
struct Buffer {
    data: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Buffer {
    /// Adds `count` values already in `self.data` from `start` on; returns the accessor's index.
    fn accessor(&mut self, start: usize, count: usize, kind: &str, component: u32, target: Option<u32>) -> usize {
        self.data.resize(self.data.len().next_multiple_of(4), 0);
        let mut view = json!({ "buffer": 0, "byteOffset": start, "byteLength": self.data.len() - start });
        if let Some(target) = target {
            view["target"] = target.into();
        }
        self.views.push(view);
        self.accessors.push(json!({ "bufferView": self.views.len() - 1, "componentType": component, "count": count, "type": kind }));
        self.accessors.len() - 1
    }

    fn floats<const N: usize>(&mut self, values: impl ExactSizeIterator<Item = [f32; N]>, target: Option<u32>) -> usize {
        let (start, count) = (self.data.len(), values.len());
        for value in values.flatten() {
            self.data.extend(value.to_le_bytes());
        }
        self.accessor(start, count, ["", "", "VEC2", "VEC3", "VEC4"].get(N).unwrap_or(&"MAT4"), FLOAT, target)
    }
}

/// Writes the model as a `.glb`.
pub fn write_glb(model: &PreviewModel, textures: &Textures, animations: &[Animation], out: &mut impl Write) -> io::Result<()> {
    let mut buffer = Buffer::default();
    let mut nodes = Vec::new();
    let mut meshes = Vec::new();
    let mut roots = Vec::new();
    let mut skinned = false;
    for mesh in &model.meshes {
        let indices = triangles(mesh).ok_or_else(|| io::Error::other("A face names a missing vertex"))?;
        if indices.is_empty() {
            continue;
        }
        let mut attributes = Map::new();
        let positions = buffer.floats(mesh.positions.iter().copied(), Some(VERTICES));
        let bounds = PreviewBounds::around(&mesh.positions);
        buffer.accessors[positions]["min"] = json!(bounds.min);
        buffer.accessors[positions]["max"] = json!(bounds.max);
        attributes.insert("POSITION".into(), positions.into());
        if !mesh.normals.is_empty() {
            attributes.insert("NORMAL".into(), buffer.floats(mesh.normals.iter().map(|&n| unit(n)), Some(VERTICES)).into());
        }
        if !mesh.tangents.is_empty() {
            let tangents = mesh.tangents.iter().map(|&[x, y, z, sign]| {
                let [x, y, z] = unit([x, y, z]);
                [x, y, z, sign]
            });
            attributes.insert("TANGENT".into(), buffer.floats(tangents, Some(VERTICES)).into());
        }
        let uv_sets = std::iter::once(&mesh.uvs).chain(&mesh.more_uvs).filter(|uvs| !uvs.is_empty());
        for (set, uvs) in uv_sets.enumerate() {
            attributes.insert(format!("TEXCOORD_{set}"), buffer.floats(uvs.iter().copied(), Some(VERTICES)).into());
        }
        if !mesh.colors.is_empty() {
            let start = buffer.data.len();
            buffer.data.extend(mesh.colors.iter().flatten());
            let colors = buffer.accessor(start, mesh.colors.len(), "VEC4", U8, Some(VERTICES));
            buffer.accessors[colors]["normalized"] = true.into();
            attributes.insert("COLOR_0".into(), colors.into());
        }
        let bends = mesh.skin.per_vertex > 0 && !model.bones.is_empty();
        if bends {
            let vertices: Vec<_> = (0..mesh.positions.len()).map(|vertex| mesh.skin.influences(vertex)).collect();
            let most = vertices.iter().map(Vec::len).max().unwrap_or(1);
            for set in 0..most.div_ceil(4) {
                let of = |vertex: &Vec<(u16, f32)>, i: usize| vertex.get(set * 4 + i).copied().unwrap_or_default();
                let start = buffer.data.len();
                for joint in vertices.iter().flat_map(|vertex| (0..4).map(move |i| of(vertex, i).0)) {
                    buffer.data.extend(joint.to_le_bytes());
                }
                let joints = buffer.accessor(start, vertices.len(), "VEC4", U16, Some(VERTICES));
                let weights = buffer.floats(vertices.iter().map(|vertex| std::array::from_fn::<_, 4, _>(|i| of(vertex, i).1)), Some(VERTICES));
                attributes.insert(format!("JOINTS_{set}"), joints.into());
                attributes.insert(format!("WEIGHTS_{set}"), weights.into());
            }
        }
        let start = buffer.data.len();
        for index in indices {
            buffer.data.extend(index.to_le_bytes());
        }
        let mut primitive = json!({
            "attributes": attributes,
            "indices": buffer.accessor(start, indices.len(), "SCALAR", U32, Some(INDICES)),
        });
        if mesh.material_index < model.materials.len() {
            primitive["material"] = mesh.material_index.into();
        }
        let mut node = json!({ "name": mesh.name, "mesh": meshes.len() });
        if bends {
            node["skin"] = 0.into();
            skinned = true;
        }
        meshes.push(json!({ "name": mesh.name, "primitives": [primitive] }));
        roots.push(nodes.len());
        nodes.push(node);
    }

    let mut root = json!({
        "asset": { "version": "2.0", "generator": "REE Pak Tool" },
        "scene": 0,
        "meshes": meshes,
        "materials": materials(model, textures),
    });
    if skinned {
        let first = nodes.len();
        for (index, bone) in model.bones.iter().enumerate() {
            let place = local(&model.bones, index);
            let mut node = json!({ "name": bone.name, "translation": place.translation, "rotation": place.rotation, "scale": place.scale });
            let children: Vec<_> =
                model.bones.iter().enumerate().filter(|(_, other)| other.parent == Some(index)).map(|(child, _)| first + child).collect();
            if !children.is_empty() {
                node["children"] = json!(children);
            }
            if bone.parent.is_none() {
                roots.push(nodes.len());
            }
            nodes.push(node);
        }
        // The last row of an inverse is exactly this in the format's terms, whatever rounding left in the file.
        let inverses = model.bones.iter().map(|bone| {
            let mut inverse = bone.inverse;
            for (row, value) in [(3, 0.), (7, 0.), (11, 0.), (15, 1.)] {
                inverse[row] = value;
            }
            inverse
        });
        let inverses = buffer.floats(inverses, None);
        root["skins"] = json!([{
            "name": "Armature",
            "inverseBindMatrices": inverses,
            "joints": (first..nodes.len()).collect::<Vec<_>>(),
        }]);
        if !animations.is_empty() {
            let mut times = HashMap::new();
            root["animations"] =
                animations.iter().map(|animation| moves(&mut buffer, &mut times, animation, model.bones.len(), first)).collect();
        }
    }
    root["nodes"] = nodes.into();
    root["scenes"] = json!([{ "nodes": roots }]);

    let mut length = buffer.data.len();
    if !textures.images.is_empty() {
        let mut images = Vec::new();
        for image in &textures.images {
            buffer.views.push(json!({ "buffer": 0, "byteOffset": length, "byteLength": image.png.len() }));
            images.push(json!({ "name": image.name, "mimeType": "image/png", "bufferView": buffer.views.len() - 1 }));
            length += image.png.len().next_multiple_of(4);
        }
        root["textures"] = (0..images.len()).map(|image| json!({ "source": image })).collect();
        root["images"] = images.into();
    }
    root["bufferViews"] = buffer.views.into();
    root["accessors"] = buffer.accessors.into();
    root["buffers"] = json!([{ "byteLength": length }]);

    let mut text = serde_json::to_vec(&root)?;
    text.resize(text.len().next_multiple_of(4), b' ');
    let total = 12 + 8 + text.len() + 8 + length;
    let size = |length: usize| u32::try_from(length).map_err(|_| io::Error::other("The model is too large for a glTF file"));
    out.write_all(b"glTF")?;
    for value in [2, size(total)?, size(text.len())?] {
        out.write_all(&value.to_le_bytes())?;
    }
    out.write_all(b"JSON")?;
    out.write_all(&text)?;
    out.write_all(&size(length)?.to_le_bytes())?;
    out.write_all(b"BIN\0")?;
    out.write_all(&buffer.data)?;
    for image in &textures.images {
        out.write_all(&image.png)?;
        out.write_all(&[0; 3][..image.png.len().next_multiple_of(4) - image.png.len()])?;
    }
    Ok(())
}

/// One animation. `first` is the node of the first bone; `times` holds the accessors of times already in the buffer, as
/// most of a file's tracks share theirs.
fn moves(buffer: &mut Buffer, times: &mut HashMap<Vec<u32>, usize>, animation: &Animation, bones: usize, first: usize) -> Value {
    let (mut channels, mut samplers) = (Vec::new(), Vec::new());
    for bone in 0..bones {
        let Some(moved) = animation.motion.channel(bone) else { continue };
        let mut add = |path: &str, (input, output): (usize, usize)| {
            channels.push(json!({ "sampler": samplers.len(), "target": { "node": first + bone, "path": path } }));
            samplers.push(json!({ "input": input, "output": output }));
        };
        if let Some(track) = &moved.translation {
            add("translation", sampler(buffer, times, track, animation));
        }
        if let Some(track) = &moved.rotation {
            add("rotation", sampler(buffer, times, track, animation));
        }
        if let Some(track) = &moved.scale {
            add("scale", sampler(buffer, times, track, animation));
        }
    }
    json!({ "name": animation.name, "channels": channels, "samplers": samplers })
}

/// Adds a track's times and values, up to the animation's end: the last key a file has is how it says its length.
fn sampler<const N: usize>(buffer: &mut Buffer, times: &mut HashMap<Vec<u32>, usize>, track: &Track<N>, animation: &Animation) -> (usize, usize) {
    let mut frames = track.frames.clone();
    let mut values = track.values.clone();
    if frames.last().is_none_or(|&last| last < animation.end) {
        frames.push(animation.end);
        values.push(track.at(animation.end));
    }
    let seconds: Vec<f32> = frames.iter().map(|frame| frame / animation.fps).collect();
    let input = *times.entry(seconds.iter().map(|time| time.to_bits()).collect()).or_insert_with(|| {
        let start = buffer.data.len();
        buffer.data.extend(seconds.iter().flat_map(|time| time.to_le_bytes()));
        let input = buffer.accessor(start, seconds.len(), "SCALAR", FLOAT, None);
        buffer.accessors[input]["min"] = json!([seconds[0]]);
        buffer.accessors[input]["max"] = json!([seconds[seconds.len() - 1]]);
        input
    });
    (input, buffer.floats(values.into_iter(), None))
}

fn materials(model: &PreviewModel, textures: &Textures) -> Vec<Value> {
    let texture = |index: usize| json!({ "index": index });
    model
        .materials
        .iter()
        .enumerate()
        .map(|(index, material)| {
            let own = textures.materials.get(index).copied().unwrap_or_default();
            let mut surface = json!({ "metallicFactor": if own.is_metallic { 1. } else { 0. } });
            if let Some(albedo) = own.albedo {
                surface["baseColorTexture"] = texture(albedo);
            }
            if let Some(index) = own.surface {
                surface["metallicRoughnessTexture"] = texture(index);
            }
            let mut value = json!({ "name": material.name, "pbrMetallicRoughness": surface, "doubleSided": true });
            if let Some(normal) = own.normal {
                value["normalTexture"] = texture(normal);
            }
            if material.albedo_alpha == AlbedoAlpha::Opacity && own.albedo.is_some() {
                value["alphaMode"] = "MASK".into();
            }
            value
        })
        .collect()
}
