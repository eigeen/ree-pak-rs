//! A mesh's bones, ready to be posed.
use super::Motion;
use crate::{
    Bone,
    math::{Local, Matrix, local, multiply},
};

pub struct Rig {
    hashes: Vec<u32>,
    parents: Vec<Option<usize>>,
    rest: Vec<Local>,
    inverses: Vec<Matrix>,
}

/// A motion matched to a rig: the channel that moves each bone.
pub struct Bound {
    motion: Motion,
    channels: Vec<Option<usize>>,
}

impl Bound {
    /// How many of the rig's bones the motion moves.
    pub fn matched(&self) -> usize {
        self.channels.iter().flatten().count()
    }

    pub fn channel(&self, bone: usize) -> Option<&super::Channel> {
        Some(&self.motion.channels[self.channels[bone]?])
    }
}

impl Rig {
    pub fn new(bones: &[Bone]) -> Self {
        Self {
            hashes: bones.iter().map(|bone| name_hash(&bone.name)).collect(),
            parents: bones.iter().map(|bone| bone.parent).collect(),
            rest: (0..bones.len()).map(|bone| local(bones, bone)).collect(),
            inverses: bones.iter().map(|bone| bone.inverse.map(f64::from)).collect(),
        }
    }

    /// How many bones it has.
    pub fn bones(&self) -> usize {
        self.rest.len()
    }

    pub fn bind(&self, motion: Motion) -> Bound {
        let channels = self.hashes.iter().map(|hash| motion.channels.iter().position(|channel| channel.bone == *hash)).collect();
        Bound { motion, channels }
    }

    /// How each bone moves the vertices it holds away from rest at `frame`, column by column. With `in_place`, the
    /// skeleton's root stays where it rests, so a walk does not leave.
    pub fn pose(&self, bound: &Bound, frame: f32, in_place: bool) -> Vec<[f32; 16]> {
        let mut globals: Vec<Matrix> = Vec::with_capacity(self.rest.len());
        for (bone, rest) in self.rest.iter().enumerate() {
            let mut place = *rest;
            if let Some(channel) = bound.channel(bone).filter(|_| !in_place || self.parents[bone].is_some()) {
                if let Some(track) = &channel.translation {
                    place.translation = track.at(frame).map(f64::from);
                }
                if let Some(track) = &channel.rotation {
                    place.rotation = track.at(frame).map(f64::from);
                }
                if let Some(track) = &channel.scale {
                    place.scale = track.at(frame).map(f64::from);
                }
            }
            let place = place.matrix();
            globals.push(match self.parents[bone] {
                Some(parent) => multiply(&globals[parent], &place),
                None => place,
            });
        }
        globals.iter().zip(&self.inverses).map(|(global, inverse)| multiply(global, inverse).map(|v| v as f32)).collect()
    }
}

/// The hash the engine knows a bone by: 32 bit MurmurHash3 of the name in UTF-16.
fn name_hash(name: &str) -> u32 {
    let bytes: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mix = |word: u32| word.wrapping_mul(0xcc9e_2d51).rotate_left(15).wrapping_mul(0x1b87_3593);
    let (words, rest) = bytes.as_chunks::<4>();
    let mut hash = words.iter().fold(u32::MAX, |hash, &word| {
        (hash ^ mix(u32::from_le_bytes(word))).rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64)
    });
    hash ^= mix(rest.iter().rev().fold(0, |word, &byte| word << 8 | u32::from(byte)));
    hash ^= bytes.len() as u32;
    for (shift, factor) in [(16, 0x85eb_ca6b), (13, 0xc2b2_ae35), (16, 1)] {
        hash = (hash ^ (hash >> shift)).wrapping_mul(factor);
    }
    hash
}
