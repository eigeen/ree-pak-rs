//! Which files can have a field, a type or an enum's member with some name, told by the types their objects are of: the
//! names themselves are not in the files.
use std::{borrow::Cow, collections::HashSet};

use crate::{
    objects::{Objects, RSZ_MAGIC, block_of},
    reader::{Reader, Result},
    types::{Kind, Types},
};

/// What of a game's types goes by a name looked for.
pub struct Names {
    /// The numbers of the types whose objects can have it.
    ids: HashSet<u32>,
    /// By an enum's index, whether a member does.
    enums: Vec<bool>,
}

impl Types {
    /// What goes by a name `is_wanted` takes: types and their fields when `fields` is set, members of enums when `members` is.
    pub fn names(&self, is_wanted: impl Fn(&str) -> bool, fields: bool, members: bool) -> Names {
        let enums: Vec<bool> = self.enums().iter().map(|one| members && one.members().any(&is_wanted)).collect();
        // Structures bring their own fields with them.
        let mut known = vec![None; self.len()];
        let ids = self.ids().filter(|&(_, index)| self.has(index, &|name| fields && is_wanted(name), &enums, &mut known));
        Names { ids: ids.map(|(id, _)| id).collect(), enums }
    }

    fn has(&self, index: u32, is_wanted: &dyn Fn(&str) -> bool, enums: &[bool], known: &mut [Option<bool>]) -> bool {
        if let Some(known) = known[index as usize] {
            return known;
        }
        // For one that is, by mistake, in itself.
        known[index as usize] = Some(false);
        let one = self.get(index);
        let has = is_wanted(&one.name) || one.fields.iter().any(|field| {
            is_wanted(&field.name)
                || field.enumeration.is_some_and(|of| enums[of as usize])
                || matches!(field.kind, Kind::Struct(of) if self.has(of, is_wanted, enums, known))
        });
        known[index as usize] = Some(has);
        has
    }
}

impl Names {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Whether the file `data` has an object that can have one of them. Reads no more than the list of its objects.
    pub fn are_in(&self, data: &[u8], version: u32) -> bool {
        !self.is_empty() && self.find_in(data, version).unwrap_or(false)
    }

    fn find_in(&self, data: &[u8], version: u32) -> Result<bool> {
        let file = Reader::new(data);
        let start = block_of(data, version)?;
        let mut header = file.fork_at(start)?;
        if header.u32()? != RSZ_MAGIC {
            return Ok(false);
        }
        let version = header.u32()?;
        header.skip(4)?;
        let count = header.u32()?;
        let user_data = if version > 3 { header.u64()? } else { 0 };
        // Blocks in this one have lists of their own.
        if version < 16 && user_data > 0 {
            return Ok(true);
        }
        let mut infos = file.fork_at(start.saturating_add(header.u64()?))?;
        for _ in 0..count {
            if self.ids.contains(&infos.u32()?) {
                return Ok(true);
            }
            infos.skip(if version > 3 { 4 } else { 12 })?;
        }
        Ok(false)
    }

    /// What the value with this number is called, when its enum has a member looked for.
    pub fn enum_name<'a>(&self, objects: &'a Objects, index: u32) -> Option<Cow<'a, str>> {
        if !self.enums[objects.enum_index(index)? as usize] {
            return None;
        }
        objects.enum_name(index)
    }
}
