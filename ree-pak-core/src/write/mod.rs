//! Writing pak files.
//!
//! [`PakWriter::add`] writes a whole entry. [`PakWriter::start`] is the way below it, for contents that come in pieces
//! or are compressed already. [`PakWriter::finish`] writes the header and the entry table; without it the output starts
//! with zeros, which nothing takes for a pak.
//!
//! Contents are streamed. Only the entry table is held in memory.
//!
//! ```rust,no_run
//! use std::{fs::File, io::BufWriter};
//! use ree_pak_core::{pak::CompressionType, write::PakWriter};
//!
//! # fn main() -> Result<(), ree_pak_core::write::PakWriteError> {
//! let mut writer = PakWriter::new(BufWriter::new(File::create("mod.pak")?), 1)?;
//! let source = File::open("a.user.3")?;
//! writer.add("natives/STM/a.user.3", CompressionType::None, source)?;
//! writer.finish()?;
//! # Ok(())
//! # }
//! ```

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::{
    pak::{CompressionType, EntryOffset, PakEntry, PakHeader},
    spec,
    utf16_hash::Utf16HashExt,
};

type Result<T> = std::result::Result<T, PakWriteError>;

/// Errors produced by [`PakWriter`].
#[derive(Debug, thiserror::Error)]
pub enum PakWriteError {
    #[error("IO error: {0}")]
    IO(#[from] io::Error),
    #[error("the pak has room for {0} entries only")]
    Full(u32),
    /// Paths that differ in case only have the same hash.
    #[error("two entries have the same path (hash {0:016X})")]
    Duplicate(u64),
}

/// How an entry is stored. A [`CompressionType`] alone does for most.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntryOptions {
    pub compression: CompressionType,
    /// The attributes of the entry this one replaces, see [`PakEntry::all_attr`]. Those that say how the content is
    /// stored are left out.
    pub attributes: u64,
    pub checksum: u64,
}

impl From<CompressionType> for EntryOptions {
    fn from(compression: CompressionType) -> Self {
        Self {
            compression,
            ..Default::default()
        }
    }
}

/// Writes a pak to the start of a `Write + Seek` target, best a buffered one.
#[derive(Debug)]
pub struct PakWriter<W> {
    inner: W,
    /// Asking a `BufWriter` for the position would flush it for every entry.
    position: u64,
    /// The game's paks have their entries in the order of the hash.
    entries: BTreeMap<u64, PakEntry>,
    capacity: u32,
}

impl<W: Write + Seek> PakWriter<W> {
    /// Leaves room for a table of up to `capacity` entries, as it comes before the contents.
    pub fn new(mut inner: W, capacity: u32) -> Result<Self> {
        let position = spec::Header::SIZE as u64 + u64::from(capacity) * spec::EntryV2::SIZE as u64;
        inner.seek(SeekFrom::Start(position))?;
        Ok(Self {
            inner,
            position,
            entries: BTreeMap::new(),
            capacity,
        })
    }

    /// Writes an entry with all that `content` has, compressed as `options` say. `path` is the path inside the pak, or
    /// its hash.
    ///
    /// After an error the pak does not have the entry and takes further ones.
    pub fn add(
        &mut self,
        path: impl Utf16HashExt,
        options: impl Into<EntryOptions>,
        mut content: impl Read,
    ) -> Result<()> {
        let options = options.into();
        let mut entry = self.start(path, options)?;
        let size = match options.compression {
            CompressionType::None => io::copy(&mut content, &mut entry)?,
            CompressionType::Deflate => {
                let mut encoder = flate2::write::DeflateEncoder::new(&mut entry, flate2::Compression::default());
                let size = io::copy(&mut content, &mut encoder)?;
                encoder.finish()?;
                size
            }
            CompressionType::Zstd => {
                let mut encoder = zstd::Encoder::new(&mut entry, zstd::DEFAULT_COMPRESSION_LEVEL)?;
                let size = io::copy(&mut content, &mut encoder)?;
                encoder.finish()?;
                size
            }
        };
        entry.finish_with_size(size);
        Ok(())
    }

    /// Starts an entry that stores the bytes written to it as they are. With a compression in `options` they have to be
    /// compressed already, such as by many threads at once or in another pak.
    pub fn start(&mut self, path: impl Utf16HashExt, options: impl Into<EntryOptions>) -> Result<EntryWriter<'_, W>> {
        let hash = path.hash_mixed();
        if self.entries.contains_key(&hash) {
            return Err(PakWriteError::Duplicate(hash));
        }
        if self.entries.len() >= self.capacity as usize {
            return Err(PakWriteError::Full(self.capacity));
        }
        Ok(EntryWriter {
            hash,
            offset: self.position,
            options: options.into(),
            pak: self,
        })
    }

    /// Writes the header and the entry table, and gives the flushed target back.
    pub fn finish(mut self) -> Result<W> {
        let header = PakHeader {
            major_version: 4,
            total_files: self.entries.len() as u32,
            ..Default::default()
        };
        let mut head = header.into_bytes().to_vec();
        head.extend(std::mem::take(&mut self.entries).into_values().flat_map(PakEntry::into_bytes_v2));
        self.inner.seek(SeekFrom::Start(0))?;
        self.inner.write_all(&head)?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

/// An entry being written, see [`PakWriter::start`]. The pak has it once it is finished; dropped before, its bytes are
/// left unused.
#[derive(Debug)]
#[must_use = "the pak has the entry once it is finished"]
pub struct EntryWriter<'a, W> {
    pak: &'a mut PakWriter<W>,
    hash: u64,
    offset: u64,
    options: EntryOptions,
}

impl<W> EntryWriter<'_, W> {
    /// Finishes an entry whose content is what was written.
    pub fn finish(self) {
        let size = self.pak.position - self.offset;
        self.finish_with_size(size);
    }

    /// Finishes an entry whose content has another size than what was written, as when it is compressed.
    pub fn finish_with_size(self, uncompressed_size: u64) {
        let entry = PakEntry {
            hash_name_lower: self.hash.hash_lower_case(),
            hash_name_upper: self.hash.hash_upper_case(),
            offset: EntryOffset::FileOffset(self.offset),
            compressed_size: self.pak.position - self.offset,
            uncompressed_size,
            compression_type: self.options.compression,
            checksum: self.options.checksum,
            all_attr: self.options.attributes,
            ..Default::default()
        };
        self.pak.entries.insert(self.hash, entry);
    }
}

impl<W: Write> Write for EntryWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.pak.inner.write(buf)?;
        self.pak.position += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pak.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use crate::read::{self, archive::PakMetadataReader};

    use super::*;

    /// The hash, sizes and content of each entry, in the order of the table.
    fn read_back(pak: Cursor<Vec<u8>>) -> Vec<(u64, u64, u64, Vec<u8>)> {
        let mut pak = Cursor::new(pak.into_inner());
        let metadata = read::read_metadata(&mut pak).unwrap();
        let mut reader = PakMetadataReader::new(pak, &metadata);
        let entries = metadata.entries().iter().map(|entry| {
            let mut content = vec![];
            reader.owned_entry_reader(entry.clone()).unwrap().read_to_end(&mut content).unwrap();
            (entry.hash(), entry.compressed_size(), entry.uncompressed_size(), content)
        });
        entries.collect()
    }

    #[test]
    fn entries_read_back_in_the_order_of_the_hash() {
        let text = b"hello world ".repeat(100);
        let compressions = [CompressionType::None, CompressionType::Deflate, CompressionType::Zstd];
        // More room than entries, an empty entry, and hashes out of order.
        let mut writer = PakWriter::new(Cursor::new(vec![]), 9).unwrap();
        for (hash, compression) in [3u64 << 32, 1 << 32, 2].into_iter().zip(compressions) {
            writer.add(hash, compression, &text[..]).unwrap();
        }
        writer.add("natives/STM/empty", CompressionType::None, io::empty()).unwrap();
        let entries = read_back(writer.finish().unwrap());

        assert!(entries.is_sorted_by_key(|entry| entry.0));
        let empty = "natives/STM/empty".hash_mixed();
        assert_eq!(entries.iter().find(|entry| entry.0 == empty).unwrap().3, b"");
        for (hash, stored, size, content) in entries.into_iter().filter(|entry| entry.0 != empty) {
            assert_eq!((size, content.as_slice()), (1200, text.as_slice()), "{hash:X}");
            assert_eq!(stored == size, hash == 3 << 32, "{hash:X}");
        }
    }

    #[test]
    fn an_entry_moves_to_another_pak_as_it_is_stored() {
        let text = b"hello world ".repeat(100);
        let mut writer = PakWriter::new(Cursor::new(vec![]), 1).unwrap();
        let options = EntryOptions {
            compression: CompressionType::Zstd,
            attributes: 0x400,
            checksum: 7,
        };
        writer.add("a", options, &text[..]).unwrap();
        let first = writer.finish().unwrap().into_inner();
        let entry = read::read_metadata(&mut Cursor::new(&first)).unwrap().entries()[0].clone();
        let start = entry.offset_raw() as usize;
        let stored = &first[start..start + entry.compressed_size() as usize];

        // Attributes of an entry in a chunk or encrypted do not come along.
        let options = EntryOptions {
            compression: entry.compression_type(),
            attributes: entry.all_attr() | 1 << 24 | 1 << 16,
            checksum: entry.checksum(),
        };
        let mut writer = PakWriter::new(Cursor::new(vec![]), 1).unwrap();
        let mut moved = writer.start(entry.hash(), options).unwrap();
        moved.write_all(stored).unwrap();
        moved.finish_with_size(entry.uncompressed_size());
        assert_eq!(writer.finish().unwrap().into_inner(), first);
        assert_eq!(read_back(Cursor::new(first))[0].3, text);
    }

    #[test]
    fn an_entry_left_unfinished_or_refused_leaves_the_others_whole() {
        let mut writer = PakWriter::new(Cursor::new(vec![]), 2).unwrap();
        writer.add("natives/a", CompressionType::None, &b"first"[..]).unwrap();
        writer.start("natives/b", CompressionType::None).unwrap().write_all(b"half").unwrap();
        let same = writer.add("NATIVES/A", CompressionType::None, &b"again"[..]);
        assert!(matches!(same, Err(PakWriteError::Duplicate(_))));
        writer.add("natives/b", CompressionType::None, &b"second"[..]).unwrap();
        let more = writer.add("natives/c", CompressionType::None, &b"third"[..]);
        assert!(matches!(more, Err(PakWriteError::Full(2))));

        let mut contents: Vec<_> = read_back(writer.finish().unwrap()).into_iter().map(|entry| entry.3).collect();
        contents.sort();
        assert_eq!(contents, [b"first".to_vec(), b"second".to_vec()]);
    }

    #[test]
    fn an_unfinished_pak_is_not_read() {
        let mut target = Cursor::new(vec![]);
        PakWriter::new(&mut target, 1).unwrap().add("a", CompressionType::None, &b"x"[..]).unwrap();
        assert!(read::read_metadata(&mut Cursor::new(target.into_inner())).is_err());
    }
}
