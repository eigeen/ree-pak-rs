//! Localized text (`.msg`). Layout after REasy's message reader (https://github.com/seifhassine/REasy, MIT License,
//! Copyright (c) 2025 Battlezone).
use crate::read::{ParseError, ParseResult, Reader};

pub const MSG_MAGIC: &[u8] = b"GMSG";
/// Text is scrambled in versions past this one, but for one game's, numbered by a date.
const LAST_PLAIN: u32 = 12;
const PLAIN_BY_DATE: u32 = 0x2022_033d;
const KEY: [u8; 16] = [0xcf, 0xce, 0xfb, 0xf8, 0xec, 0x0a, 0x33, 0x66, 0x93, 0xa9, 0x1d, 0x93, 0x50, 0x39, 0x5f, 0x09];

#[derive(Debug, Clone, Default)]
pub struct MsgFile {
    /// The engine's number of each language, in the order of a message's texts.
    pub languages: Vec<u32>,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, Default)]
pub struct Message {
    /// The GUID others name it by.
    pub id: [u8; 16],
    pub name: String,
    /// One for each language.
    pub texts: Vec<String>,
}

impl MsgFile {
    pub fn read(data: Vec<u8>) -> ParseResult<Self> {
        Self::read_if(data, |_| true).map(Option::unwrap_or_default)
    }

    /// `None` when `is_wanted` does not take the file's bytes, given with their text no longer scrambled.
    pub fn read_if(mut data: Vec<u8>, is_wanted: impl FnOnce(&[u8]) -> bool) -> ParseResult<Option<Self>> {
        let file = Reader::new(&data);
        let version = file.fork_at(0)?.read_u32()?;
        if file.fork_at(4)?.read_bytes(4)? != MSG_MAGIC {
            return Err(ParseError::Unsupported("not a message file"));
        }
        let mut r = file.fork_at(16)?;
        let [messages, _parameters, languages] = [r.read_u32()?, r.read_u32()?, r.read_u32()?];
        r.skip(4)?;
        let scrambled = version > LAST_PLAIN && version != PLAIN_BY_DATE;
        let text = if scrambled { Some(r.read_u64()?) } else { None };
        r.skip(8)?;
        let languages_at = r.read_u64()?;
        r.skip(16)?;
        let table = if scrambled { 72 } else { 64 };
        if let Some(text) = text {
            file.fork_at(text)?;
            let mut before = 0;
            for (byte, key) in data[text as usize..].iter_mut().zip(KEY.iter().cycle()) {
                let stored = *byte;
                *byte = stored ^ before ^ key;
                before = stored;
            }
        }
        if !is_wanted(&data) {
            return Ok(None);
        }
        let file = Reader::new(&data);
        let mut r = file.fork_at(languages_at)?;
        let languages = (0..languages).map(|_| r.read_u32()).collect::<ParseResult<Vec<_>>>()?;
        let mut offsets = file.fork_at(table)?;
        let string = |at: u64| if at == 0 { Ok(String::new()) } else { file.read_utf16_cstr_at(at) };
        let messages = (0..messages)
            .map(|_| {
                let mut r = file.fork_at(offsets.read_u64()?)?;
                let id = r.read_bytes(16)?.try_into().expect("as many were read");
                // A sound and a hash.
                r.skip(8)?;
                let name = string(r.read_u64()?)?;
                r.skip(8)?;
                let texts = languages.iter().map(|_| string(r.read_u64()?)).collect::<ParseResult<_>>()?;
                Ok(Message { id, name, texts })
            })
            .collect::<ParseResult<_>>()?;
        Ok(Some(Self { languages, messages }))
    }
}
