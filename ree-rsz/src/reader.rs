use thiserror::Error;

/// Why a file cannot be read.
#[derive(Debug, Error)]
pub enum Error {
    #[error("not a scene, prefab or user data")]
    UnknownKind,
    #[error("no objects where they should be")]
    NoObjects,
    #[error("a place outside the file: {0:#x}")]
    OutOfBounds(u64),
    #[error("an object outside the file: {0}")]
    NoSuchObject(u64),
    #[error("nested too deep")]
    TooDeep,
    #[error("more objects than fit in the file")]
    TooMany,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Little-endian, from any place in a file.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    /// Another at `offset` of the same file.
    pub fn fork_at(&self, offset: u64) -> Result<Self> {
        let at = usize::try_from(offset).ok().filter(|&at| at <= self.data.len()).ok_or(Error::OutOfBounds(offset))?;
        Ok(Self { data: self.data, at })
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.at
    }

    /// Moves to the next multiple of `size` in the file.
    pub fn align(&mut self, size: usize) -> Result<()> {
        self.skip(self.at.next_multiple_of(size) - self.at)
    }

    pub fn skip(&mut self, count: usize) -> Result<()> {
        self.bytes(count).map(drop)
    }

    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let bytes = self.data[self.at..].get(..count).ok_or(Error::OutOfBounds(self.at as u64))?;
        self.at += count;
        Ok(bytes)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, _) = self.data[self.at..].split_first_chunk().ok_or(Error::OutOfBounds(self.at as u64))?;
        self.at += N;
        Ok(*bytes)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn i16(&mut self) -> Result<i16> {
        self.array().map(i16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Result<i32> {
        self.array().map(i32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_le_bytes)
    }

    /// The UTF-16 text at `offset`, up to its zero.
    pub fn text_at(&self, offset: u64) -> Result<String> {
        let units = self.data[self.fork_at(offset)?.at..].as_chunks::<2>().0;
        let end = units.iter().position(|unit| *unit == [0; 2]).ok_or(Error::OutOfBounds(offset))?;
        Ok(utf16(&units[..end]))
    }
}

pub fn utf16(units: &[[u8; 2]]) -> String {
    char::decode_utf16(units.iter().map(|&unit| u16::from_le_bytes(unit))).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}
