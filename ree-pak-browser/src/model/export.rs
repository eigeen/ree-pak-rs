//! A model as one glTF or FBX file, its textures inside, with motions when asked for.
use super::{Image, MotionPick, Resource, Resources};
use crate::{Archive, ExportProgress, NodeId, output::check};
use image::{ExtendedColorType, GrayImage, ImageEncoder, codecs::png::PngEncoder, imageops};
use ree_export::{Animation, MaterialTextures, TextureImage, Textures, write_fbx, write_glb};
use ree_formats::{AlbedoAlpha, Detail, NormalChannels, PreviewModel, motion::Rig};
use rustc_hash::FxHashMap;
use std::{
    borrow::Cow,
    io::{self, Write},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFormat {
    Glb,
    Fbx,
}

/// What a file's textures are made into, each on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Picture {
    Color,
    /// With the alpha, for a surface that has holes.
    ColorAndOpacity,
    Normal(NormalChannels),
    /// Kept for the pictures made of these two.
    Roughness(NormalChannels),
    Metal(AlbedoAlpha),
}

/// One channel of a texture.
struct Plane {
    name: String,
    values: GrayImage,
}

impl Archive {
    /// Writes model `id` to `out`; returns the textures that are missing from the file, with why.
    pub(crate) fn write_model(
        &self,
        id: NodeId,
        format: ModelFormat,
        motions: Option<MotionPick>,
        out: &mut impl Write,
        p: &ExportProgress,
    ) -> io::Result<Vec<String>> {
        let (model, mut resources) = self.geometry(id, Detail::Full, p)?;
        let animations = match motions {
            Some(pick) => self.animations(&model, pick, p)?,
            None => Vec::new(),
        };
        let mesh = self.path(id).to_ascii_lowercase();
        let mut missing = Vec::new();
        let textures = resources.pictures(&mesh, &model, format, &mut missing)?;
        check(p)?;
        match format {
            ModelFormat::Glb => write_glb(&model, &textures, &animations, out)?,
            ModelFormat::Fbx => write_fbx(&model, &textures, &animations, out)?,
        }
        Ok(missing)
    }

    /// The motions that move any of the model's bones.
    fn animations(&self, model: &PreviewModel, pick: MotionPick, p: &ExportProgress) -> io::Result<Vec<Animation>> {
        let list = self.motion_list(pick.file, p)?;
        let rig = Rig::new(&model.bones);
        let mut animations = Vec::new();
        for (index, entry) in list.entries().iter().enumerate() {
            check(p)?;
            if pick.index.is_some_and(|only| only as usize != index) {
                continue;
            }
            let motion = rig.bind(list.motion(index).map_err(io::Error::other)?);
            if motion.matched() > 0 {
                animations.push(Animation { name: entry.name.clone(), end: entry.end, fps: entry.fps, motion });
            }
        }
        if animations.is_empty() {
            return Err(io::Error::other("The animation has none of the model's bones"));
        }
        Ok(animations)
    }
}

impl Resources<'_> {
    /// Decodes the textures of the materials in use, each file once and only one held at a time; of those with
    /// roughness or metal in a channel, that channel stays until its picture is made.
    fn pictures(&mut self, mesh: &str, model: &PreviewModel, format: ModelFormat, missing: &mut Vec<String>) -> io::Result<Textures> {
        let mut textures = Textures { images: Vec::new(), materials: vec![MaterialTextures::default(); model.materials.len()] };
        // What each texture file is wanted as, and by which materials.
        let mut wanted: Vec<(Resource, Vec<(Picture, usize)>)> = Vec::new();
        let mut places = FxHashMap::default();
        for (index, material) in model.materials.iter().enumerate() {
            if !model.meshes.iter().any(|mesh| mesh.material_index == index) {
                continue;
            }
            let color = if material.albedo_alpha == AlbedoAlpha::Opacity { Picture::ColorAndOpacity } else { Picture::Color };
            let metal = matches!(material.albedo_alpha, AlbedoAlpha::Metal | AlbedoAlpha::Dielectric).then_some(Picture::Metal(material.albedo_alpha));
            // FBX has no agreed place for roughness.
            let roughness = (format == ModelFormat::Glb).then_some(Picture::Roughness(material.normal_channels));
            for (path, pictures) in [
                (&material.albedo_texture_path, [Some(color), metal]),
                (&material.normal_texture_path, [Some(Picture::Normal(material.normal_channels)), roughness]),
            ] {
                let Some(path) = path else { continue };
                let Some(texture) = self.texture(mesh, path, true) else {
                    missing.push(format!("Texture not found: {path}"));
                    continue;
                };
                let place = *places.entry(texture.node).or_insert_with(|| {
                    wanted.push((texture, Vec::new()));
                    wanted.len() - 1
                });
                wanted[place].1.extend(pictures.into_iter().flatten().map(|picture| (picture, index)));
            }
        }
        let mut planes = Vec::new();
        let mut surfaces = vec![(None, None); model.materials.len()];
        for (texture, uses) in wanted {
            check(self.p)?;
            let image = match self.decode(texture, true) {
                Ok(image) => image,
                Err(error) => {
                    missing.push(format!("{}: {error}", self.a.path(texture.node)));
                    continue;
                }
            };
            let mut made = FxHashMap::default();
            for (picture, material) in uses {
                let index = match made.get(&picture) {
                    Some(&index) => index,
                    None => {
                        let index = match picture {
                            Picture::Roughness(_) | Picture::Metal(_) => plane(&image, picture).map(|plane| {
                                planes.push(plane);
                                planes.len() - 1
                            }),
                            _ => {
                                textures.images.push(TextureImage { name: name(&image.path).to_owned(), png: encode(&image, picture)? });
                                Some(textures.images.len() - 1)
                            }
                        };
                        made.insert(picture, index);
                        index
                    }
                };
                let own = &mut textures.materials[material];
                match picture {
                    Picture::Color | Picture::ColorAndOpacity => own.albedo = index,
                    Picture::Normal(_) => own.normal = index,
                    Picture::Roughness(_) => surfaces[material].0 = index,
                    Picture::Metal(_) => surfaces[material].1 = index,
                }
            }
        }
        let mut made = FxHashMap::default();
        for (own, surface) in textures.materials.iter_mut().zip(surfaces) {
            check(self.p)?;
            if surface == (None, None) {
                continue;
            }
            let index = match made.get(&surface) {
                Some(&index) => index,
                None => {
                    let [roughness, metal] = [surface.0, surface.1].map(|index| index.map(|index| &planes[index]));
                    textures.images.push(match format {
                        ModelFormat::Glb => surface_picture(roughness, metal)?,
                        ModelFormat::Fbx => metal.expect("FBX asks for metal only").picture()?,
                    });
                    made.insert(surface, textures.images.len() - 1);
                    textures.images.len() - 1
                }
            };
            own.is_metallic = surface.1.is_some();
            match format {
                ModelFormat::Glb => own.surface = Some(index),
                ModelFormat::Fbx => own.metal = Some(index),
            }
        }
        Ok(textures)
    }
}

/// The texture's own name.
fn name(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let end = file.to_ascii_lowercase().find(".tex.").unwrap_or(file.len());
    &file[..end]
}

/// The channel of `image` that `picture` names; `None` for a surface without any metal.
fn plane(image: &Image, picture: Picture) -> Option<Plane> {
    let pixels = image.rgba.as_chunks::<4>().0;
    let (values, suffix): (Vec<u8>, _) = match picture {
        Picture::Roughness(NormalChannels::Xy) => (pixels.iter().map(|pixel| pixel[3]).collect(), "roughness"),
        Picture::Roughness(NormalChannels::Yx) => (pixels.iter().map(|pixel| pixel[0]).collect(), "roughness"),
        Picture::Metal(AlbedoAlpha::Dielectric) => (pixels.iter().map(|pixel| 255 - pixel[3]).collect(), "metallic"),
        _ => (pixels.iter().map(|pixel| pixel[3]).collect(), "metallic"),
    };
    if matches!(picture, Picture::Metal(_)) && values.iter().all(|&value| value == 0) {
        return None;
    }
    let values = GrayImage::from_raw(image.width, image.height, values).expect("one value for each pixel");
    Some(Plane { name: format!("{}_{suffix}", name(&image.path)), values })
}

impl Plane {
    fn picture(&self) -> io::Result<TextureImage> {
        let (width, height) = self.values.dimensions();
        Ok(TextureImage { name: self.name.clone(), png: png(&self.values, width, height, ExtendedColorType::L8)? })
    }
}

/// Roughness and metalness in one picture, as glTF wants them. Rough without a texture for it, as the engine's is.
fn surface_picture(roughness: Option<&Plane>, metal: Option<&Plane>) -> io::Result<TextureImage> {
    let named = roughness.or(metal).expect("a surface has one of the two");
    let (width, height) = named.values.dimensions();
    let metal = metal.map(|metal| match metal.values.dimensions() == (width, height) {
        true => Cow::Borrowed(&metal.values),
        false => Cow::Owned(imageops::resize(&metal.values, width, height, imageops::FilterType::Triangle)),
    });
    let value = |plane: Option<&GrayImage>, pixel: usize, other: u8| plane.map_or(other, |plane| plane.as_raw()[pixel]);
    let rgb: Vec<u8> = (0..width as usize * height as usize)
        .flat_map(|pixel| [255, value(roughness.map(|plane| &plane.values), pixel, 255), value(metal.as_deref(), pixel, 0)])
        .collect();
    Ok(TextureImage { name: named.name.clone(), png: png(&rgb, width, height, ExtendedColorType::Rgb8)? })
}

fn encode(image: &Image, picture: Picture) -> io::Result<Vec<u8>> {
    let pixels = image.rgba.as_chunks::<4>().0;
    let rgb = |pick: fn(&[u8; 4]) -> [u8; 3]| png(&pixels.iter().flat_map(pick).collect::<Vec<u8>>(), image.width, image.height, ExtendedColorType::Rgb8);
    match picture {
        Picture::Normal(NormalChannels::Xy) => rgb(|&[x, y, ..]| [x, y, height(x, y)]),
        Picture::Normal(NormalChannels::Yx) => rgb(|&[_, y, _, x]| [x, y, height(x, y)]),
        Picture::ColorAndOpacity => png(&image.rgba, image.width, image.height, ExtendedColorType::Rgba8),
        _ => rgb(|&[r, g, b, _]| [r, g, b]),
    }
}

fn png(data: &[u8], width: u32, height: u32, color: ExtendedColorType) -> io::Result<Vec<u8>> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(data, width, height, color).map_err(io::Error::other)?;
    Ok(png)
}

/// The Z that makes a normal of length 1 with X and Y.
fn height(x: u8, y: u8) -> u8 {
    let [x, y] = [x, y].map(|v| f32::from(v) / 127.5 - 1.);
    ((1. - x * x - y * y).max(0.).sqrt() * 127.5 + 127.5).round() as u8
}
