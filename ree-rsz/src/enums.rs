//! What the values of enums are called, from the lists [REasy](https://github.com/seifhassine/REasy) keeps for each game
//! (`resources/data/enums/*.json`, MIT).
use std::{borrow::Cow, collections::HashMap, fmt};

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::Number;

/// An enum some field is of.
pub(crate) struct Enum {
    pub name: Box<str>,
    /// How many bytes its values take.
    size: usize,
    /// Its members by their values, the bits past the size left out.
    members: Vec<(u64, Box<str>)>,
    /// Its values are sums of members.
    is_flags: bool,
}

impl Enum {
    pub fn new(name: &str, size: usize) -> Self {
        Self { name: name.into(), size, members: Vec::new(), is_flags: false }
    }

    pub fn members(&self) -> impl Iterator<Item = &str> {
        self.members.iter().map(|(_, name)| &**name)
    }

    fn cut(&self, value: u64) -> u64 {
        if self.size < 8 { value & ((1 << (8 * self.size)) - 1) } else { value }
    }

    /// The member with this value, or those that make it up; `None` when some of it is none's.
    pub fn name_of(&self, value: u64) -> Option<Cow<'_, str>> {
        let value = self.cut(value);
        if let Ok(at) = self.members.binary_search_by_key(&value, |member| member.0) {
            return Some(Cow::Borrowed(&self.members[at].1));
        }
        if !self.is_flags {
            return None;
        }
        // The largest first: one can stand for others together.
        let (mut left, mut names) = (value, Vec::new());
        for (bits, name) in self.members.iter().rev() {
            if *bits != 0 && left & bits == *bits {
                left &= !bits;
                names.push(&**name);
            }
        }
        names.reverse();
        (left == 0 && !names.is_empty()).then(|| Cow::Owned(names.join(" | ")))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawEnum<'a> {
    #[serde(borrow)]
    Plain(Vec<RawMember<'a>>),
    Marked {
        #[serde(default)]
        flags: bool,
        #[serde(borrow)]
        values: Vec<RawMember<'a>>,
    },
}

#[derive(Deserialize)]
struct RawMember<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    value: Number,
}

/// Gives the members listed in `json` to those of `enums` it has.
pub(crate) fn read_members(json: &[u8], enums: &mut [Enum]) -> Result<(), serde_json::Error> {
    struct Lists<'e>(HashMap<Box<str>, &'e mut Enum>);
    impl<'de> Visitor<'de> for Lists<'_> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("the members of enums by their names")
        }

        // Most of the enums are of no field: theirs are passed over.
        fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
            while let Some(name) = map.next_key::<Cow<str>>()? {
                let Some(one) = self.0.get_mut(&*name) else {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                };
                let (is_flags, members) = match map.next_value()? {
                    RawEnum::Plain(members) => (false, members),
                    RawEnum::Marked { flags, values } => (flags, values),
                };
                let value = |number: &Number| number.as_u64().or_else(|| number.as_i64().map(|value| value as u64));
                let members = members.iter().filter_map(|member| Some((one.cut(value(&member.value)?), member.name.as_ref().into())));
                one.members = members.collect();
                one.is_flags = is_flags;
                // Of several names for a value the first listed stays.
                one.members.sort_by_key(|member| member.0);
                one.members.dedup_by_key(|member| member.0);
            }
            Ok(())
        }
    }
    let by_name = enums.iter_mut().map(|one| (one.name.clone(), one)).collect();
    serde_json::Deserializer::from_slice(json).deserialize_map(Lists(by_name))
}
