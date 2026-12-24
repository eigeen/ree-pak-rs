//! Skeletal animation: motion lists (`.motlist`) and single motions (`.mot`), and the poses they put bones in.
//! Layouts after REasy's motion reader (https://github.com/seifhassine/REasy, MIT License, Copyright (c) 2025
//! Battlezone) and REE-Lib's MotFile (https://github.com/kagenocookie/RE-Engine-Lib, MIT License, Copyright (c) 2025
//! shadowcookie).
mod keys;
mod rig;

pub use keys::Track;
pub use rig::{Bound, Rig};

use crate::read::{ParseError, ParseResult, Reader};

const LIST_MAGIC: &[u8] = b"mlst";
const MOTION_MAGIC: &[u8] = b"mot ";
/// The first list version that names packs with more motions before the count.
const LISTS_WITH_PACKS: u32 = 1036;
/// The first motion version with the longer header.
const LONG_MOTIONS: u32 = 458;
/// The oldest version read, the only one with 8 byte pointers in channels and tracks.
const WIDE_TRACKS: u32 = 65;

/// The motions of a file, each read when asked for.
pub struct MotionList {
    data: Vec<u8>,
    entries: Vec<MotionEntry>,
}

#[derive(Debug, Clone)]
pub struct MotionEntry {
    pub name: String,
    /// The last frame; the first is 0.
    pub end: f32,
    pub fps: f32,
    offset: u64,
}

impl MotionEntry {
    pub fn seconds(&self) -> f32 {
        self.end / self.fps
    }
}

/// What one animation does to bones.
#[derive(Debug, Clone, Default)]
pub struct Motion {
    pub channels: Vec<Channel>,
}

/// What a motion does to one bone, in the bone's parent. What it has no track for stays as at rest.
#[derive(Debug, Clone, Default)]
pub struct Channel {
    /// The hash of the bone's name.
    pub bone: u32,
    pub translation: Option<Track<3>>,
    pub rotation: Option<Track<4>>,
    pub scale: Option<Track<3>>,
}

impl MotionList {
    /// Reads a motion list, or a motion file as a list of one. Left out are entries that point to another file or hold
    /// a blend tree, and motions whose bones are not in channels.
    pub fn read(data: Vec<u8>) -> ParseResult<Self> {
        let file = Reader::new(&data);
        let magic = file.fork_at(4)?.read_bytes(4)?;
        let mut offsets = Vec::new();
        if magic == MOTION_MAGIC {
            offsets.push(0);
        } else if magic == LIST_MAGIC {
            let version = file.fork_at(0)?.read_u32()?;
            let count = file.fork_at(if version >= LISTS_WITH_PACKS { 56 } else { 48 })?.read_u32()?;
            let mut pointers = file.fork_at(file.fork_at(16)?.read_u64()?)?;
            for _ in 0..count {
                let offset = pointers.read_u64()?;
                if offset != 0 && file.tail(offset)?.fork_at(4)?.read_bytes(4)? == MOTION_MAGIC {
                    offsets.push(offset);
                }
            }
            // Several entries can share a motion.
            let mut seen = std::collections::HashSet::new();
            offsets.retain(|offset| seen.insert(*offset));
        } else {
            return Err(ParseError::Unsupported("not a motion list"));
        }
        let mut entries = Vec::new();
        for offset in offsets {
            let motion = file.tail(offset)?;
            let header = Header::read(&motion)?;
            if header.channel_count > 0 {
                entries.push(MotionEntry {
                    name: motion.read_utf16_cstr_at(header.name)?,
                    end: header.end,
                    fps: if header.fps > 0 { header.fps.into() } else { 60. },
                    offset,
                });
            }
        }
        Ok(Self { data, entries })
    }

    pub fn entries(&self) -> &[MotionEntry] {
        &self.entries
    }

    pub fn motion(&self, index: usize) -> ParseResult<Motion> {
        let entry = self.entries.get(index).ok_or(ParseError::Unsupported("no such motion"))?;
        let file = Reader::new(&self.data).tail(entry.offset)?;
        let header = Header::read(&file)?;
        let mut r = file.fork_at(header.channels)?;
        let mut channels = Vec::with_capacity(header.channel_count.into());
        for _ in 0..header.channel_count {
            r.skip(2)?;
            let parts = r.read_u8()?;
            r.skip(1)?; // the weight
            let bone = r.read_u32()?;
            let mut at = if header.version == WIDE_TRACKS {
                r.skip(8)?;
                r.read_u64()?
            } else {
                r.read_u32()?.into()
            };
            let size = if header.version == WIDE_TRACKS { 40 } else { 20 };
            let mut channel = Channel { bone, ..Default::default() };
            // The tracks a channel has follow each other.
            let mut next = |part: u8| {
                (parts & part != 0).then(|| {
                    let own = at;
                    at = at.saturating_add(size);
                    own
                })
            };
            channel.translation = next(1).map(|at| Track::read(&file, at, header.version)).transpose()?;
            channel.rotation = next(2).map(|at| Track::read(&file, at, header.version)).transpose()?;
            channel.scale = next(4).map(|at| Track::read(&file, at, header.version)).transpose()?;
            channels.push(channel);
        }
        Ok(Motion { channels })
    }
}

struct Header {
    version: u32,
    channels: u64,
    channel_count: u16,
    name: u64,
    end: f32,
    fps: u16,
}

impl Header {
    fn read(file: &Reader<'_>) -> ParseResult<Self> {
        let version = file.fork_at(0)?.read_u32()?;
        if version < WIDE_TRACKS {
            return Err(ParseError::Unsupported("motions of this version"));
        }
        let [name, end, channel_count, fps] = if version >= LONG_MOTIONS { [88, 96, 114, 120] } else { [80, 88, 106, 110] };
        Ok(Self {
            version,
            channels: file.fork_at(24)?.read_u64()?,
            channel_count: file.fork_at(channel_count)?.read_u16()?,
            name: file.fork_at(name)?.read_u64()?,
            end: file.fork_at(end)?.read_f32()?,
            fps: file.fork_at(fps)?.read_u16()?,
        })
    }
}
