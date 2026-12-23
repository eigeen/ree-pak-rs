use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use memmap2::Mmap;

use crate::error::{PakError, Result};
use crate::pak::{ChunkCompressionType, EntryOffset, FeatureFlags, PakEntry, PakMetadata};
use crate::read::chunk_table::ChunkTable;
use crate::read::{self, PakReadOptions, entry::PakEntryReader};

/// The most of an entry's stored bytes to buffer.
const ENTRY_BUFFER_SIZE: u64 = 128 * 1024;

/// A pak reader that can be cheaply cloned for independent seeking/reading.
///
/// [`PakFile`] uses `try_clone()` to open multiple entries concurrently (e.g. parallel extraction),
/// so the underlying reader must support independent cursors.
///
/// - `std::fs::File` does **not** provide independent cursors when cloned at the OS-handle level (`try_clone` shares
///   the underlying file pointer). [`CloneableFile`] avoids that by reading at positions of its own, [`MmapFile`] by
///   mapping the file into memory.
/// - In-memory readers like `std::io::Cursor<Vec<u8>>` are `Clone`, and therefore implement [`PakReader`]
///   via the blanket impl below.
pub trait PakReader: Read + Seek + Send + Sync {
    /// Clone this reader so the clone can seek/read independently.
    fn try_clone(&self) -> std::io::Result<Self>
    where
        Self: Sized;
}

impl<T> PakReader for T
where
    T: Read + Seek + Clone + Send + Sync,
{
    fn try_clone(&self) -> std::io::Result<Self> {
        Ok(self.clone())
    }
}

/// A read-only `File` mapped into memory.
///
/// Clones share the mapping but keep an independent cursor.
#[derive(Debug)]
pub struct MmapFile {
    mmap: Arc<Mmap>,
    pos: u64,
}

impl MmapFile {
    /// Map an opened file into memory (read-only).
    pub fn new(file: &File) -> std::io::Result<Self> {
        // SAFETY: The mapping is treated as immutable. If the underlying file is concurrently modified,
        // the OS may expose inconsistent data; callers must ensure the pak file is not mutated while mapped.
        let mmap = unsafe { Mmap::map(file)? };
        Ok(Self {
            mmap: Arc::new(mmap),
            pos: 0,
        })
    }

    fn len(&self) -> u64 {
        self.mmap.len() as u64
    }
}

impl Read for MmapFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = self.len();
        if self.pos >= len || buf.is_empty() {
            return Ok(0);
        }

        let start = self.pos as usize;
        let available = self.mmap.len().saturating_sub(start);
        let want = buf.len().min(available);
        buf[..want].copy_from_slice(&self.mmap[start..start + want]);
        self.pos = self.pos.saturating_add(want as u64);
        Ok(want)
    }
}

impl Seek for MmapFile {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let len = self.len() as i128;
        let new_pos: i128 = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => len + delta as i128,
        };

        if new_pos < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }

        self.pos = new_pos as u64;
        Ok(self.pos)
    }
}

impl PakReader for MmapFile {
    fn try_clone(&self) -> std::io::Result<Self> {
        Ok(Self {
            mmap: Arc::clone(&self.mmap),
            pos: self.pos,
        })
    }
}

/// A `File` that implements [`PakReader`]: clones share the file but keep an independent cursor.
///
/// Every read names its own position (`pread`, or `ReadFile` with an offset), so threads read at once without a lock.
/// Where the system has no such reads, threads take turns at moving the file's own position.
/// Unlike [`MmapFile`], what was read does not stay in the process's memory, however large the pak is.
///
/// This is the default reader type for [`PakFile`], so `PakFile::from_file(File)` “just works”.
#[derive(Debug, Clone)]
pub struct CloneableFile {
    file: Arc<system::SharedFile>,
    len: u64,
    pos: u64,
}

impl CloneableFile {
    /// Wrap a `std::fs::File`.
    pub fn new(file: File) -> std::io::Result<Self> {
        let len = file.metadata()?.len();
        Ok(Self {
            file: Arc::new(system::SharedFile::new(file)),
            len,
            pos: 0,
        })
    }
}

#[cfg(not(any(unix, windows)))]
use locked as system;

#[cfg(unix)]
mod system {
    use std::fs::File;
    use std::os::unix::fs::FileExt;

    #[derive(Debug)]
    pub struct SharedFile(File);

    impl SharedFile {
        pub fn new(file: File) -> Self {
            Self(file)
        }

        pub fn read_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<usize> {
            self.0.read_at(buf, pos)
        }
    }
}

#[cfg(windows)]
mod system {
    use std::fs::File;
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Windows lets one read at a time through a handle, whatever its position: threads get handles of their own,
    /// opened when they first read. Where none can be opened, as on some network drives, they share the first.
    #[derive(Debug)]
    pub struct SharedFile {
        file: File,
        by_thread: [OnceLock<Option<File>>; 16],
    }

    impl SharedFile {
        pub fn new(file: File) -> Self {
            Self {
                file,
                by_thread: Default::default(),
            }
        }

        pub fn read_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<usize> {
            static THREADS: AtomicUsize = AtomicUsize::new(0);
            thread_local!(static THREAD: usize = THREADS.fetch_add(1, Ordering::Relaxed));

            let own = &self.by_thread[THREAD.with(|thread| thread % self.by_thread.len())];
            let own = own.get_or_init(|| reopen(&self.file).ok());
            own.as_ref().unwrap_or(&self.file).seek_read(buf, pos)
        }
    }

    /// Another handle to read `file`, even when its path leads elsewhere by now.
    fn reopen(file: &File) -> std::io::Result<File> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ReOpenFile(file: RawHandle, access: u32, share: u32, flags: u32) -> RawHandle;
        }
        const GENERIC_READ: u32 = 0x8000_0000;
        const SHARE_ALL: u32 = 1 | 2 | 4;
        const INVALID: RawHandle = -1isize as RawHandle;

        // SAFETY: the handle is open while `file` is borrowed, and the new one belongs to the returned `File` only.
        unsafe {
            let handle = ReOpenFile(file.as_raw_handle(), GENERIC_READ, SHARE_ALL, 0);
            if handle == INVALID {
                return Err(std::io::Error::last_os_error());
            }
            Ok(File::from_raw_handle(handle))
        }
    }
}

/// For systems without reads at a position.
#[cfg(any(test, not(any(unix, windows))))]
mod locked {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    #[derive(Debug)]
    pub struct SharedFile(parking_lot::Mutex<File>);

    impl SharedFile {
        pub fn new(file: File) -> Self {
            Self(parking_lot::Mutex::new(file))
        }

        pub fn read_at(&self, buf: &mut [u8], pos: u64) -> std::io::Result<usize> {
            let mut file = self.0.lock();
            file.seek(SeekFrom::Start(pos))?;
            file.read(buf)
        }
    }
}

impl Read for CloneableFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read_at(buf, self.pos)?;
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for CloneableFile {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        self.pos = new_pos.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid seek to a position out of range")
        })?;
        Ok(self.pos)
    }
}

/// High-level, parallel-friendly pak file handle.
///
/// ## Design notes
///
/// - Construction reads and caches [`PakMetadata`] (header + entry table).
/// - If the pak header contains [`FeatureFlags::CHUNK_TABLE`], the chunk table is loaded and stored.
/// - Entry reads are performed via fresh clones of the underlying reader (`R: PakReader`),
///   enabling parallel extraction without sharing a single `&mut R`.
///
/// Use [`PakFile::open_entry`] to obtain a [`PakEntryReader`] that transparently decrypts and decompresses
/// the entry payload.
pub struct PakFile<R: PakReader = CloneableFile> {
    reader: R,
    metadata: PakMetadata,
    chunk_table: Option<Arc<ChunkTable>>,
    file_size: Option<u64>,
}

impl PakFile<CloneableFile> {
    /// Create a [`PakFile`] from a `std::fs::File`.
    pub fn from_file(file: File) -> Result<Self> {
        Self::from_reader(CloneableFile::new(file)?)
    }

    /// Create a [`PakFile`] from a `std::fs::File` using custom options.
    pub fn from_file_with_options(file: File, options: PakReadOptions) -> Result<Self> {
        Self::from_reader_with_options(CloneableFile::new(file)?, options)
    }

    /// Create a [`PakFile`] by memory-mapping the file (read-only).
    pub fn from_file_mmap(file: &File) -> Result<PakFile<MmapFile>> {
        PakFile::from_reader(MmapFile::new(file)?)
    }
}

impl<R> PakFile<R>
where
    R: PakReader,
{
    /// Create a [`PakFile`] from a custom reader.
    ///
    /// This reads metadata from the start of the stream and keeps `reader` for later entry access.
    /// The reader will be cloned internally to perform independent seeks.
    pub fn from_reader(reader: R) -> Result<Self> {
        Self::from_reader_with_options(reader, PakReadOptions::default())
    }

    /// Create a [`PakFile`] from a custom reader using custom options.
    pub fn from_reader_with_options(reader: R, options: PakReadOptions) -> Result<Self> {
        let file_size = {
            let mut r = reader.try_clone()?;
            r.seek(SeekFrom::End(0)).ok()
        };

        let (metadata, chunk_table) = {
            let mut r = reader.try_clone()?;
            r.seek(SeekFrom::Start(0))?;
            let mut buf = BufReader::new(r);
            let metadata = read::read_metadata_with_options(&mut buf, options)?;
            let chunk_table = if metadata.header().feature().contains(FeatureFlags::CHUNK_TABLE) {
                Some(Arc::new(read::chunk_table::read_chunk_table(&mut buf)?))
            } else {
                None
            };
            (metadata, chunk_table)
        };

        Ok(Self {
            reader,
            metadata,
            chunk_table,
            file_size,
        })
    }

    /// Return the cached pak metadata (header + entry table).
    pub fn metadata(&self) -> &PakMetadata {
        &self.metadata
    }

    /// Open an entry for reading (decrypt + decompress).
    ///
    /// This API supports both kinds of entry offsets:
    /// - byte offsets (`EntryOffset::FileOffset`)
    /// - chunk-index offsets (`EntryOffset::ChunkIndex`, requires a loaded chunk table)
    ///
    /// The returned reader implements `Read` and will stream the decompressed bytes.
    /// For encrypted entries, the compressed bytes are fully buffered in memory in order to decrypt.
    pub fn open_entry(&self, entry: &PakEntry) -> Result<PakEntryReader<Box<dyn BufRead + Send + '_>>> {
        let raw: Box<dyn BufRead + Send + '_> = match entry.offset() {
            EntryOffset::ChunkIndex(chunk_index) => {
                let table = self.chunk_table.as_ref().ok_or(PakError::MissingChunkTable)?;
                let start_chunk = usize::try_from(chunk_index).map_err(|_| PakError::InvalidChunkIndex(chunk_index))?;
                // Chunked entries are compressed per-chunk (or stored raw) and expanded by `ChunkedRead`.
                // The entry's `compressed_size` is not the byte length produced by the chunk reader.
                let total_len = if entry.uncompressed_size() != 0 {
                    entry.uncompressed_size()
                } else {
                    entry.compressed_size()
                };
                let r = self.reader.try_clone()?;
                Box::new(BufReader::new(ChunkedRead::new(
                    r,
                    self.file_size,
                    Arc::clone(table),
                    start_chunk,
                    total_len,
                )?))
            }
            EntryOffset::FileOffset(file_offset) => {
                if let Some(file_size) = self.file_size {
                    let end = file_offset.saturating_add(entry.compressed_size());
                    if end > file_size {
                        return Err(PakError::InvalidEntryRange {
                            offset: file_offset,
                            size: entry.compressed_size(),
                            file_size,
                        });
                    }
                }
                let mut r = self.reader.try_clone()?;
                r.seek(SeekFrom::Start(file_offset))?;
                let take = r.take(entry.compressed_size());
                // Every refill can be a system call.
                let capacity = entry.compressed_size().clamp(512, ENTRY_BUFFER_SIZE) as usize;
                Box::new(BufReader::with_capacity(capacity, take))
            }
        };

        PakEntryReader::new_boxed(raw, entry.clone())
    }
}

struct ChunkedRead<R> {
    reader: R,
    file_size: Option<u64>,
    table: Arc<ChunkTable>,
    next_chunk_index: usize,
    remaining: u64,
    buf: Vec<u8>,
    buf_pos: usize,
}

#[derive(Debug, thiserror::Error)]
#[error("failed to decode chunk {chunk_index} (compression={compression:?}, start={start}, end={end}): {kind}")]
struct ChunkDecodeError {
    chunk_index: usize,
    compression: ChunkCompressionType,
    start: u64,
    end: u64,
    #[source]
    kind: ChunkDecodeErrorKind,
}

#[derive(Debug, thiserror::Error)]
enum ChunkDecodeErrorKind {
    #[error("chunk range out of bounds (file_size={file_size})")]
    OutOfBounds { file_size: u64 },
    #[error("failed to read chunk bytes")]
    Read(#[source] std::io::Error),
    #[error("zstd decode failed")]
    Zstd(#[source] std::io::Error),
    #[error("unexpected chunk output size (got={got}, expected={expected})")]
    OutputSize { got: usize, expected: usize },
}

impl<R> ChunkedRead<R>
where
    R: Read + Seek,
{
    fn new(
        reader: R,
        file_size: Option<u64>,
        table: Arc<ChunkTable>,
        start_chunk: usize,
        total_len: u64,
    ) -> Result<Self> {
        let block_size = table.block_size() as u64;
        if block_size == 0 {
            return Err(PakError::InvalidChunkTable("block_size is 0".to_string()));
        }
        if start_chunk >= table.chunks().len() {
            return Err(PakError::InvalidChunkIndex(start_chunk as u64));
        }

        // Best-effort bounds check: ensure we have enough chunks to cover the declared length.
        if total_len > 0 {
            let needed = total_len.div_ceil(block_size);
            let end = start_chunk.saturating_add(needed as usize);
            if end > table.chunks().len() {
                return Err(PakError::InvalidChunkIndex(end as u64));
            }
        }

        Ok(Self {
            reader,
            file_size,
            table,
            next_chunk_index: start_chunk,
            remaining: total_len,
            buf: Vec::new(),
            buf_pos: 0,
        })
    }

    fn refill(&mut self) -> std::io::Result<()> {
        if self.remaining == 0 {
            self.buf.clear();
            self.buf_pos = 0;
            return Ok(());
        }

        let chunk_index = self.next_chunk_index;
        let desc = self
            .table
            .chunks()
            .get(chunk_index)
            .ok_or_else(|| std::io::Error::other(format!("chunk index out of range: {chunk_index}")))?
            .clone();
        self.next_chunk_index += 1;

        let block_size = self.table.block_size() as usize;
        let block_size_u32 = self.table.block_size();
        let compression = desc.compression_type(block_size_u32);
        let comp_len = desc.compressed_len() as usize;
        let start = desc.start();
        let end = start.saturating_add(comp_len as u64);

        if let Some(file_size) = self.file_size
            && end > file_size
        {
            return Err(std::io::Error::other(ChunkDecodeError {
                chunk_index,
                compression,
                start,
                end,
                kind: ChunkDecodeErrorKind::OutOfBounds { file_size },
            }));
        }

        self.reader.seek(SeekFrom::Start(start))?;
        let mut comp_bytes = vec![0u8; comp_len];
        self.reader.read_exact(&mut comp_bytes).map_err(|e| {
            std::io::Error::new(
                e.kind(),
                ChunkDecodeError {
                    chunk_index,
                    compression,
                    start,
                    end,
                    kind: ChunkDecodeErrorKind::Read(e),
                },
            )
        })?;

        let out = match compression {
            ChunkCompressionType::None => comp_bytes,
            ChunkCompressionType::Zstd => {
                // Chunked extraction expects exactly one fixed-size block output. Use a capped decode
                // to avoid unbounded allocations on corrupted input.
                let decoder = zstd::Decoder::new(std::io::Cursor::new(comp_bytes)).map_err(|e| {
                    std::io::Error::new(
                        e.kind(),
                        ChunkDecodeError {
                            chunk_index,
                            compression,
                            start,
                            end,
                            kind: ChunkDecodeErrorKind::Zstd(e),
                        },
                    )
                })?;

                let mut out = Vec::with_capacity(block_size.min(1 << 20));
                decoder.take(block_size as u64 + 1).read_to_end(&mut out).map_err(|e| {
                    std::io::Error::new(
                        e.kind(),
                        ChunkDecodeError {
                            chunk_index,
                            compression,
                            start,
                            end,
                            kind: ChunkDecodeErrorKind::Zstd(e),
                        },
                    )
                })?;
                out
            }
        };

        if out.len() != block_size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                ChunkDecodeError {
                    chunk_index,
                    compression,
                    start,
                    end,
                    kind: ChunkDecodeErrorKind::OutputSize {
                        got: out.len(),
                        expected: block_size,
                    },
                },
            ));
        }

        self.buf = out;
        self.buf_pos = 0;
        Ok(())
    }
}

impl<R> Read for ChunkedRead<R>
where
    R: Read + Seek,
{
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }

        if self.buf_pos >= self.buf.len() {
            self.refill()?;
            if self.buf.is_empty() {
                return Ok(0);
            }
        }

        let available = self.buf.len().saturating_sub(self.buf_pos);
        let want = out.len().min(available).min(self.remaining as usize);
        out[..want].copy_from_slice(&self.buf[self.buf_pos..self.buf_pos + want]);
        self.buf_pos += want;
        self.remaining -= want as u64;
        Ok(want)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_read_one_file_at_places_of_their_own() {
        let path = temp_path("threads");
        let bytes: Vec<u8> = (0..1u32 << 18).flat_map(u32::to_le_bytes).collect();
        std::fs::write(&path, &bytes).unwrap();
        let read_everywhere = |read_at: &(dyn Fn(&mut [u8], u64) -> std::io::Result<usize> + Sync)| {
            std::thread::scope(|scope| {
                for thread in 0..20 {
                    let bytes = &bytes;
                    scope.spawn(move || {
                        for step in 0..200 {
                            let start = (thread * 7919 + step * 104_729) % (bytes.len() - 5000);
                            let mut read = vec![0; 5000];
                            assert_eq!(read_at(&mut read, start as u64).unwrap(), read.len());
                            assert!(read == bytes[start..start + 5000], "at {start}");
                        }
                    });
                }
            });
        };
        let file = CloneableFile::new(File::open(&path).unwrap()).unwrap();
        read_everywhere(&|buf, pos| {
            let mut file = file.clone();
            file.seek(SeekFrom::Start(pos))?;
            file.read(buf)
        });
        let locked = locked::SharedFile::new(File::open(&path).unwrap());
        read_everywhere(&|buf, pos| locked.read_at(buf, pos));
        let mut file = file;
        assert_eq!(file.seek(SeekFrom::End(-4)).unwrap(), bytes.len() as u64 - 4);
        assert_eq!(file.read(&mut [0; 16]).unwrap(), 4);
        assert_eq!(file.read(&mut [0; 16]).unwrap(), 0);
        assert!(file.seek(SeekFrom::Current(-i64::MAX)).is_err());
        drop(file);
        let _ = std::fs::remove_file(path);
    }
    use std::io::{SeekFrom, Write as _};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        p.push(format!("ree_pak_core_{tag}_{}_{}.bin", std::process::id(), nanos));
        p
    }

    #[test]
    fn opens_v1_stored_entry_without_reading_past_it() {
        use crate::spec::{EntryV1, Header};

        let payload = b"stored V1 entry";
        let header = Header {
            magic: *b"KPKA",
            major_version: 2,
            minor_version: 0,
            feature: 0,
            total_files: 1,
            hash: 0,
        };
        let entry = EntryV1 {
            offset: (Header::SIZE + EntryV1::SIZE) as u64,
            uncompressed_size: payload.len() as u64,
            hash_name_lower: 0,
            hash_name_upper: 0,
        };
        let data = [header.into_bytes().as_slice(), &entry.into_bytes(), payload, b"trailing bytes"].concat();
        let pak = PakFile::from_reader(std::io::Cursor::new(data)).unwrap();
        let mut actual = Vec::new();
        pak.open_entry(&pak.metadata().entries()[0]).unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(actual, payload);
    }

    #[test]
    fn cloneable_file_independent_cursor() {
        let path = temp_path("cloneablefile_cursor");

        {
            let mut f = File::create(&path).unwrap();
            let bytes: Vec<u8> = (0u8..=255).collect();
            f.write_all(&bytes).unwrap();
        }

        let base = CloneableFile::new(File::open(&path).unwrap()).unwrap();
        let mut a = base.try_clone().unwrap();
        let mut b = base.try_clone().unwrap();

        a.seek(SeekFrom::Start(10)).unwrap();
        b.seek(SeekFrom::Start(20)).unwrap();

        let mut one = [0u8; 1];
        a.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 10);
        a.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 11);

        b.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 20);
        b.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 21);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn mmap_file_independent_cursor() {
        let path = temp_path("mmapfile_cursor");

        {
            let mut f = File::create(&path).unwrap();
            let bytes: Vec<u8> = (0u8..=255).collect();
            f.write_all(&bytes).unwrap();
        }

        let file = File::open(&path).unwrap();
        let base = MmapFile::new(&file).unwrap();
        let mut a = base.try_clone().unwrap();
        let mut b = base.try_clone().unwrap();

        a.seek(SeekFrom::Start(10)).unwrap();
        b.seek(SeekFrom::Start(20)).unwrap();

        let mut one = [0u8; 1];
        a.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 10);
        a.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 11);

        b.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 20);
        b.read_exact(&mut one).unwrap();
        assert_eq!(one[0], 21);

        let _ = std::fs::remove_file(&path);
    }
}
