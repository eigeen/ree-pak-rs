use std::io::Read;

use byteorder::{LE, ReadBytesExt};

use crate::error::Result;
use crate::pak::ChunkCompressionType;

/// Chunk table (feature flag `FeatureFlags::CHUNK_TABLE`).
///
/// Some entries store `offset` as a chunk index (see `PakEntry::offset_is_chunk_index()`), and their `offset`
/// is an index into this table
/// (instead of a byte offset in the pak file). Each chunk expands to `block_size` bytes:
/// - `meta >> 10`: compressed byte length for this chunk
/// - low 10 bits: high bits of the chunk start offset (`start = low32 + (meta & 0x3FF) << 32`)
///
/// Compression is inferred from the byte length: `compressed_len == block_size` means stored (uncompressed),
/// otherwise zstd.
#[derive(Debug, Clone)]
pub struct ChunkTable {
    block_size: u32,
    chunks: Vec<ChunkDesc>,
}

#[derive(Debug, Clone)]
pub struct ChunkDesc {
    start: u64,
    meta: u32,
}

impl ChunkTable {
    pub fn block_size(&self) -> u32 {
        self.block_size
    }

    pub fn chunks(&self) -> &[ChunkDesc] {
        &self.chunks
    }
}

impl ChunkDesc {
    pub fn start(&self) -> u64 {
        self.start
    }

    pub fn meta(&self) -> u32 {
        self.meta
    }

    pub fn compression_type(&self, block_size: u32) -> ChunkCompressionType {
        if self.compressed_len() == block_size {
            ChunkCompressionType::None
        } else {
            ChunkCompressionType::Zstd
        }
    }

    pub fn offset_high(&self) -> u32 {
        self.meta & 0x03FF
    }

    pub fn compressed_len(&self) -> u32 {
        self.meta >> 10
    }
}

pub fn read_chunk_table<R>(reader: &mut R) -> Result<ChunkTable>
where
    R: Read,
{
    let block_size = reader.read_u32::<LE>()?;
    let count = reader.read_u32::<LE>()?;

    // The count of a damaged file is not to be trusted with memory.
    let mut chunks = Vec::with_capacity(count.min(1 << 16) as usize);
    for _ in 0..count {
        let start_low = reader.read_u32::<LE>()?;
        let meta = reader.read_u32::<LE>()?;
        let start = (u64::from(meta & 0x03FF) << 32) | u64::from(start_low);
        chunks.push(ChunkDesc { start, meta });
    }

    Ok(ChunkTable { block_size, chunks })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn chunk_start_uses_meta_low_bits_as_offset_high() {
        // Not monotonic on purpose: the second chunk lives below 4 GiB after one above it.
        let mut bytes = Vec::new();
        for value in [0x10000u32, 2, 0x100, (0x10000 << 10) | 1, 0x200, 0x10000 << 10] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }

        let table = read_chunk_table(&mut Cursor::new(bytes)).unwrap();

        let starts: Vec<u64> = table.chunks().iter().map(ChunkDesc::start).collect();
        assert_eq!(starts, [0x1_0000_0100, 0x200]);
        assert_eq!(table.chunks()[0].compressed_len(), 0x10000);
    }
}
