use std::borrow::Cow;
use std::fmt::Write;

use crate::tree::NodeId;

const MAX_COMPONENT_UNITS: usize = 255;

/// Maps components Windows cannot use as written.
pub(crate) fn component(id: NodeId, name: &str) -> Cow<'_, str> {
    if name.is_empty() {
        return Cow::Borrowed("~E");
    }
    let trailing = name.trim_end_matches(['.', ' ']).len();
    let device = is_device_name(name);
    if !device
        && trailing == name.len()
        && fits(name)
        && !name.chars().any(must_escape)
    {
        return Cow::Borrowed(name);
    }

    let mut mapped = String::with_capacity(name.len().min(MAX_COMPONENT_UNITS));
    for (index, ch) in name.char_indices() {
        if index >= trailing || (device && index == 0) || must_escape(ch) {
            for byte in ch.encode_utf8(&mut [0; 4]).bytes() {
                write!(mapped, "~{byte:02X}").expect("writing to a string");
            }
        } else {
            mapped.push(ch);
        }
    }
    if !fits(&mapped) {
        let suffix = format!("~L{id:08X}");
        let mut remaining = MAX_COMPONENT_UNITS - suffix.len();
        let mut end = 0;
        for (offset, ch) in mapped.char_indices() {
            let Some(next) = remaining.checked_sub(ch.len_utf16()) else { break };
            remaining = next;
            end = offset + ch.len_utf8();
        }
        mapped.truncate(end);
        mapped.push_str(&suffix);
    }
    Cow::Owned(mapped)
}

fn must_escape(ch: char) -> bool {
    ch <= '\u{1f}' || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn fits(name: &str) -> bool {
    name.len() <= MAX_COMPONENT_UNITS || name.encode_utf16().count() <= MAX_COMPONENT_UNITS
}

pub(super) fn can_alias(name: &str) -> bool {
    name.contains('~') || !name.is_ascii()
}

/// Compares spelling without expanding one character into several.
pub(super) fn case_key(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_uppercase();
    }
    name.chars().map(|ch| {
        let mut upper = ch.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(first), None) => first,
            _ => ch,
        }
    }).collect()
}

fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].iter().any(|device| stem.eq_ignore_ascii_case(device)) {
        return true;
    }
    match stem.split_at_checked(3) {
        Some((prefix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")) => {
            prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT")
        }
        _ => false,
    }
}
