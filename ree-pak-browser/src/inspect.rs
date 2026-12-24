use std::io::{self, Read};
use std::path::PathBuf;

use ree_pak_core::pak::{CompressionType, EncryptionType, PakEntry};
use ree_pak_core::read::entry::determine_extension_from_bytes;

use crate::tree::NodeKind;
use crate::{Archive, ArchiveError, NodeId};

#[cfg(test)]
mod tests;

/// The most memory to take for a file before its bytes are there.
pub(crate) const MAX_AHEAD: u64 = 64 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PakSummary {
    pub index: u32,
    pub path: PathBuf,
    pub name: String,
    pub entries: u64,
    pub provides: u64,
    pub overridden: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Deflate,
    Zstd,
    Unknown,
}

impl From<&PakEntry> for Compression {
    fn from(entry: &PakEntry) -> Self {
        match CompressionType::from_u8(entry.known_attr().compression_bits()) {
            Some(CompressionType::None) => Self::None,
            Some(CompressionType::Deflate) => Self::Deflate,
            Some(CompressionType::Zstd) => Self::Zstd,
            None => Self::Unknown,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Override {
    pub pak: u32,
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileDetails {
    pub path: String,
    pub named: bool,
    pub hash: u64,
    pub size: u64,
    pub compressed_size: u64,
    pub compression: Compression,
    pub encrypted: bool,
    pub checksum: u64,
    pub pak: u32,
    pub location: Location,
    pub overrides: Vec<Override>,
}

/// Where an entry's data starts: a byte offset in the pak, or a chunk of a chunked pak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    Offset(u64),
    Chunk(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct FolderDetails {
    pub path: String,
    pub file_count: u64,
    pub size: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Details {
    File(FileDetails),
    Folder(FolderDetails),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Preview {
    pub detected_kind: Option<&'static str>,
    pub text: Option<String>,
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

impl Archive {
    pub fn details(&self, id: NodeId) -> Option<Details> {
        let node = self.tree().node(id)?;
        let path = self.path(id);
        let (slot, size, named) = match node.kind {
            NodeKind::Dir { file_count, size, .. } => {
                return Some(Details::Folder(FolderDetails { path, file_count, size }));
            }
            NodeKind::File { slot, size, named } => (slot, size, named),
        };
        let pak = &self.paks()[slot.pak as usize];
        let entry = &pak.entries()[slot.entry as usize];
        let hash = entry.hash();
        let overrides = self
            .earlier_entries(slot.pak, hash)
            .map(|(pak, version)| Override {
                pak,
                size: crate::archive::payload_size(version),
            })
            .collect();
        Some(Details::File(FileDetails {
            path,
            named,
            hash,
            size,
            compressed_size: if pak.is_legacy() { size } else { entry.compressed_size() },
            compression: Compression::from(entry),
            encrypted: entry.encryption_type() != EncryptionType::None,
            checksum: entry.checksum(),
            pak: slot.pak,
            location: entry
                .chunk_index()
                .map_or_else(|| Location::Offset(entry.offset_raw()), Location::Chunk),
            overrides,
        }))
    }

    pub fn preview(&self, id: NodeId, max_bytes: u32) -> Result<Preview, ArchiveError> {
        let (bytes, truncated) = self.read_start(id, u64::from(max_bytes))?;
        Ok(Preview {
            detected_kind: determine_extension_from_bytes(&bytes),
            text: preview_text(&bytes, truncated),
            bytes,
            truncated,
        })
    }

    /// The first `limit` decompressed bytes of file `id`, and whether it holds more.
    pub(crate) fn read_start(&self, id: NodeId, limit: u64) -> Result<(Vec<u8>, bool), ArchiveError> {
        let slot = self
            .tree()
            .node(id)
            .and_then(|node| node.slot())
            .ok_or(ArchiveError::NotAFile(id))?;
        let pak = &self.paks()[slot.pak as usize];
        let entry = &pak.entries()[slot.entry as usize];
        let read_error = |source| ArchiveError::Read {
            path: self.path(id),
            source,
        };

        // The core decrypts encrypted entries all at once: a read of their start would hold the whole file.
        if entry.encryption_type() != EncryptionType::None {
            return Err(read_error(io::Error::new(
                io::ErrorKind::Unsupported,
                "preview is unavailable for encrypted files",
            )));
        }
        if Compression::from(entry) == Compression::Unknown {
            return Err(read_error(io::Error::new(
                io::ErrorKind::Unsupported,
                "unknown compression method",
            )));
        }
        let size = crate::archive::payload_size(entry);
        let limit = size.min(limit);
        // What the pak says of the size may be wrong.
        let mut bytes = Vec::with_capacity(limit.min(MAX_AHEAD) as usize);
        if limit != 0 {
            if let Some(reader) = pak.legacy_reader(entry.offset_raw()).map_err(read_error)? {
                reader.take(limit).read_to_end(&mut bytes).map_err(read_error)?;
            } else {
                self.reader(id)?.take(limit).read_to_end(&mut bytes).map_err(read_error)?;
            }
            if (bytes.len() as u64) < limit {
                return Err(read_error(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "file ended before the preview was filled",
                )));
            }
        }
        Ok((bytes, size > limit))
    }
}

fn preview_text(bytes: &[u8], truncated: bool) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return utf16(rest, u16::from_le_bytes, truncated);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return utf16(rest, u16::from_be_bytes, truncated);
    }
    if looks_like_utf16_le(bytes) {
        return utf16(bytes, u16::from_le_bytes, truncated);
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => std::str::from_utf8(&bytes[..error.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    text_like(text).then(|| text.to_owned())
}

fn looks_like_utf16_le(bytes: &[u8]) -> bool {
    let pairs = bytes.len() / 2;
    if pairs < 4 {
        return false;
    }
    let high_zero = bytes.chunks_exact(2).filter(|pair| pair[1] == 0).count();
    let low_zero = bytes.chunks_exact(2).filter(|pair| pair[0] == 0).count();
    high_zero >= pairs - pairs / 4 && low_zero <= pairs / 4
}

fn utf16(bytes: &[u8], decode: fn([u8; 2]) -> u16, truncated: bool) -> Option<String> {
    if !truncated && !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut units: Vec<_> = bytes.chunks_exact(2).map(|chunk| decode([chunk[0], chunk[1]])).collect();
    if truncated && units.last().is_some_and(|last| (0xd800..=0xdbff).contains(last)) {
        units.pop();
    }
    let text = String::from_utf16(&units).ok()?;
    text_like(&text).then_some(text)
}

fn text_like(text: &str) -> bool {
    let mut controls = 0;
    let mut chars = 0;
    for ch in text.chars() {
        if ch == '\0' {
            return false;
        }
        chars += 1;
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            controls += 1;
        }
    }
    controls <= chars / 50
}
