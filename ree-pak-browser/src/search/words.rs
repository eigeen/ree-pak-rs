//! The text looked for, as it is in memory and as files have it.
use regex::{Regex, bytes};
use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};
use ree_rsz::Guid;
use std::fmt::Write;

/// Characters shown before the words.
const LEAD: usize = 10;

/// What a run of blanks can be made of. Long texts are broken into lines where a phrase goes on.
const BLANKS: &str = " \t\r\n\u{a0}\u{3000}";

/// Text in any case, any run of blanks standing for any other. The two patterns take the same.
pub struct Words {
    text: Regex,
    /// Of bytes of UTF-16, or of UTF-8 as a few strings are.
    bytes: bytes::Regex,
    /// When it is all of a GUID.
    pub guid: Option<Guid>,
}

impl Words {
    /// `None` when there is nothing but blanks.
    pub fn new(text: &str) -> Option<Self> {
        let words: Vec<&str> = text.split(|c| BLANKS.contains(c)).filter(|word| !word.is_empty()).collect();
        if words.is_empty() {
            return None;
        }
        let blanks = format!("[{BLANKS}]+");
        let pattern = words.iter().map(|word| regex::escape(word)).collect::<Vec<_>>().join(&blanks);
        let in_bytes = |encode: fn(char, &mut String)| {
            let any = |chars: &mut dyn Iterator<Item = char>| {
                let forms = chars.map(|c| {
                    let mut form = String::new();
                    encode(c, &mut form);
                    form
                });
                format!("(?:{})", forms.collect::<Vec<_>>().join("|"))
            };
            let words = words.iter().map(|word| word.chars().map(|c| any(&mut cases(c).into_iter())).collect::<String>());
            words.collect::<Vec<_>>().join(&format!("{}+", any(&mut BLANKS.chars())))
        };
        let utf16 = in_bytes(|c, out| c.encode_utf16(&mut [0; 2]).iter().flat_map(|unit| unit.to_le_bytes()).for_each(|byte| escape(byte, out)));
        let utf8 = in_bytes(|c, out| c.encode_utf8(&mut [0; 4]).bytes().for_each(|byte| escape(byte, out)));
        // No longer than a person types, so neither pattern is too large but for a whole text pasted.
        Some(Self {
            text: Regex::new(&format!("(?i){pattern}")).ok()?,
            bytes: bytes::RegexBuilder::new(&format!("{utf16}|{utf8}")).unicode(false).build().ok()?,
            guid: Guid::parse(text.trim()),
        })
    }

    pub fn are_in(&self, text: &str) -> bool {
        self.text.is_match(text)
    }

    /// Whether they are somewhere in a file's bytes.
    pub fn are_in_bytes(&self, data: &[u8]) -> bool {
        self.bytes.is_match(data) || self.guid.is_some_and(|guid| memchr::memmem::find(data, &guid.0).is_some())
    }

    /// `text` on one line, cut to about `room` characters around the words.
    pub fn excerpt(&self, text: &str, room: usize) -> String {
        let found = self.text.find(text).map_or(0, |found| found.start());
        // Only a little before it: lists show no more than the start.
        let start = text[..found].char_indices().rev().nth(LEAD).map_or(0, |(at, _)| at);
        let mut out = String::from(if start > 0 { "…" } else { "" });
        let mut left = room;
        let mut was_blank = start == 0;
        for c in text[start..].chars() {
            let is_blank = BLANKS.contains(c);
            if !(is_blank && was_blank) {
                if left == 0 {
                    out.truncate(out.trim_end().len());
                    out.push('…');
                    return out;
                }
                out.push(if is_blank { ' ' } else { c });
                left -= 1;
            }
            was_blank = is_blank;
        }
        out.truncate(out.trim_end().len());
        out
    }
}

fn escape(byte: u8, out: &mut String) {
    let _ = write!(out, r"\x{byte:02x}");
}

/// `c` in every case, as the pattern of text takes it.
fn cases(c: char) -> Vec<char> {
    let mut class = ClassUnicode::new([ClassUnicodeRange::new(c, c)]);
    // Fails only without the tables of cases, which are there.
    let _ = class.try_case_fold_simple();
    class.iter().flat_map(|range| range.start()..=range.end()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn bytes_and_text_take_the_same() {
        for (words, text, is_there) in [
            ("dragon", "The DRAGON's", true),
            ("dragon", "The drago", false),
            ("the dragon", "slay the\r\ndragon", true),
            ("the dragon", "thedragon", false),
            ("  龙之信条 ", "《龙之信条》", true),
            ("ÉPÉE", "une épée", true),
            ("k", "\u{212a}", true),
            ("a.c", "abc", false),
            ("𝄞", "a 𝄞 b", true),
        ] {
            let looked_for = Words::new(words).unwrap();
            assert_eq!(looked_for.are_in(text), is_there, "{words} in {text}");
            assert_eq!(looked_for.are_in_bytes(&utf16(text)), is_there, "{words} in the UTF-16 of {text}");
            assert_eq!(looked_for.are_in_bytes(text.as_bytes()), is_there, "{words} in the UTF-8 of {text}");
        }
        assert!(Words::new(" \u{3000}").is_none());
        let guid = Words::new("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        assert!(guid.are_in_bytes(&[&[9][..], &guid.guid.unwrap().0].concat()));
    }

    #[test]
    fn an_excerpt_shows_the_words_on_one_line() {
        let words = Words::new("dragon").unwrap();
        assert_eq!(words.excerpt("Slay\r\n the Dragon", 40), "Slay the Dragon");
        let far = words.excerpt(&format!("{}Dragon{}", "a ".repeat(100), " b".repeat(100)), 40);
        assert!(far.starts_with('…') && far.ends_with('…') && far.contains("Dragon"), "{far}");
        assert!(far.chars().count() <= 42, "{far}");
    }
}
