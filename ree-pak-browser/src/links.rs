//! What the files of a game have in common: the GUIDs by which their values name texts, game objects and one another.
use std::{
    collections::HashMap,
    io::{self, Read},
    sync::{Arc, Mutex, PoisonError, atomic::Ordering::Relaxed},
    thread,
};

use ree_formats::msg::MsgFile;
use ree_rsz::{Fields, Guid, Objects, State, Types, Value};
use rayon::prelude::*;
use rustc_hash::FxHashSet;

use crate::{Archive, ExportProgress, NodeId, contents::is_objects_name, file_kind, objects::Text};

/// Threads that read, so that the app stays quick meanwhile.
pub(crate) const WORKERS: usize = 8;

/// Where in a file a GUID is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Place {
    /// The value with this number, see [`Objects::value`].
    Value(u32),
    /// The game object with this number, see [`Objects::node`], whose own it is.
    Node(u32),
    /// The message with this number, whose own it is.
    Message(u32),
    /// The object with this number, see [`Objects::object`], as a whole.
    Object(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Use {
    guid: [u8; 16],
    pub file: NodeId,
    pub place: Place,
    /// The number of its field in [`Links::fields`]; of no use for what is not in a field.
    field: u32,
}

/// A field with GUIDs, over all files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// The full name of the type it is in.
    pub type_name: String,
    pub name: String,
    /// It names others only: it is a list, or of game objects.
    names: bool,
    count: u32,
    distinct: u32,
}

/// How much of a field's values may be there twice, where a file has rows copied from another, for it still to give
/// its objects their numbers.
const COPIED: f64 = 0.03;

impl Field {
    /// Whether it gives its objects their numbers: no two have the same.
    fn defines(&self) -> bool {
        !self.names && self.count > 1 && self.distinct == self.count
    }

    fn nearly_defines(&self) -> bool {
        !self.names && self.count > 1 && f64::from(self.count - self.distinct) <= f64::from(self.count) * COPIED
    }
}

/// Every GUID in the scenes, prefabs, user data and messages of an archive.
pub struct Links {
    /// By GUID, then by file.
    uses: Vec<Use>,
    fields: Vec<Field>,
    /// The objects of the files were read by these.
    types: Arc<Types>,
}

/// The numbers of fields as they are come upon.
#[derive(Default)]
struct Numbers {
    fields: Vec<Field>,
    /// By the type, the field, and whether it names others only.
    by_name: [HashMap<String, HashMap<String, u32>>; 2],
}

impl Numbers {
    fn of(&mut self, type_name: &str, name: &str, names: bool) -> u32 {
        let by_name = &mut self.by_name[names as usize];
        if let Some(&known) = by_name.get(type_name).and_then(|fields| fields.get(name)) {
            return known;
        }
        let number = self.fields.len() as u32;
        self.fields.push(Field { type_name: type_name.to_owned(), name: name.to_owned(), names, count: 0, distinct: 0 });
        by_name.entry(type_name.to_owned()).or_default().insert(name.to_owned(), number);
        number
    }
}

/// A GUID in a field.
struct Found<'a> {
    guid: Guid,
    index: u32,
    type_name: &'a str,
    name: &'a str,
    names: bool,
}

const NONE: Guid = Guid([0; 16]);

/// The GUIDs of `fields`, those of structures in them too. Objects in them have their own turn.
fn guids<'a>(objects: &'a Objects, fields: Fields<'a>, found: &mut Vec<Found<'a>>) {
    let type_name = fields.type_name();
    for ((name, value), index) in fields.iter().zip(fields.indices()) {
        let mut of_value = |index, value, in_list| match value {
            Value::Guid(guid) if guid != NONE => found.push(Found { guid, index, type_name, name, names: in_list }),
            Value::GameObject(guid) if guid != NONE => found.push(Found { guid, index, type_name, name, names: true }),
            Value::Struct(fields) => guids(objects, fields, found),
            _ => {}
        };
        match value {
            Value::Array(array) if matches!(array.get(0), Some(Value::Guid(_) | Value::GameObject(_) | Value::Struct(_))) => {
                array.indices().zip(array.iter()).for_each(|(index, value)| of_value(index, value, true));
            }
            value => of_value(index, value, false),
        }
    }
}

impl Archive {
    /// Reads every scene, prefab, user data and message file for the GUIDs in them; `None` when cancelled. A file that
    /// cannot be read has none.
    pub fn links(&self, types: &Arc<Types>, progress: &ExportProgress) -> Option<Links> {
        let files: Vec<_> = (0..self.tree().nodes.len() as NodeId)
            .filter(|&id| self.tree().node(id).is_some_and(|node| !node.is_dir() && (is_objects_name(&node.name) || is_messages(&node.name))))
            .collect();
        progress.files_total.store(files.len() as u64, Relaxed);
        let numbers = Mutex::new(Numbers::default());
        let read = || {
            let uses = files.par_iter().try_fold(Vec::new, |mut uses, &file| {
                if progress.is_cancelled() {
                    return None;
                }
                let _ = self.links_of(file, types, &numbers, &mut uses);
                progress.files_done.fetch_add(1, Relaxed);
                Some(uses)
            });
            let uses = uses.try_reduce(Vec::new, |mut all, mut more| {
                if all.len() < more.len() {
                    std::mem::swap(&mut all, &mut more);
                }
                all.append(&mut more);
                Some(all)
            })?;
            let numbers = numbers.into_inner().unwrap_or_else(PoisonError::into_inner);
            Some(Links::new(uses, numbers.fields, Arc::clone(types)))
        };
        let workers = thread::available_parallelism().map_or(1, usize::from).min(WORKERS);
        // Threads of its own, which end with it.
        rayon::ThreadPoolBuilder::new().num_threads(workers).build().ok()?.install(read)
    }

    fn links_of(&self, file: NodeId, types: &Arc<Types>, numbers: &Mutex<Numbers>, uses: &mut Vec<Use>) -> io::Result<()> {
        let own = |guid: Guid, place| Use { guid: guid.0, file, place, field: 0 };
        if is_messages(&self.tree().get(file).name) {
            let messages = self.message_file(file)?.messages;
            uses.extend(messages.iter().enumerate().map(|(index, message)| own(Guid(message.id), Place::Message(index as u32))));
            return Ok(());
        }
        let objects = self.linked_objects(file, types)?;
        // One kept in the file has its fields with the object they are of.
        let read = objects.iter().filter(|object| object.state() == State::Read);
        let mut found = Vec::new();
        read.filter_map(|object| object.fields()).for_each(|fields| guids(&objects, fields, &mut found));
        uses.extend(objects.all_nodes().filter_map(|node| Some(own(node.guid().filter(|&guid| guid != NONE)?, Place::Node(node.index())))));
        if !found.is_empty() {
            let mut numbers = numbers.lock().unwrap_or_else(PoisonError::into_inner);
            uses.extend(found.iter().map(|found| {
                Use { guid: found.guid.0, file, place: Place::Value(found.index), field: numbers.of(found.type_name, found.name, found.names) }
            }));
        }
        Ok(())
    }

    pub fn message_file(&self, file: NodeId) -> io::Result<MsgFile> {
        MsgFile::read(self.whole(file)?).map_err(io::Error::other)
    }

    pub(crate) fn whole(&self, file: NodeId) -> io::Result<Vec<u8>> {
        let mut data = Vec::with_capacity(self.tree().get(file).size().min(crate::inspect::MAX_AHEAD) as usize);
        self.reader(file).map_err(io::Error::other)?.read_to_end(&mut data)?;
        Ok(data)
    }

    fn linked_objects(&self, file: NodeId, types: &Arc<Types>) -> io::Result<Objects> {
        let version = crate::contents::version(&self.tree().get(file).name).unwrap_or(u32::MAX);
        Objects::read(&self.whole(file)?, version, Arc::clone(types)).map_err(io::Error::other)
    }
}

pub(crate) fn is_messages(name: &str) -> bool {
    file_kind(name).eq_ignore_ascii_case("msg")
}

impl Links {
    fn new(mut uses: Vec<Use>, mut fields: Vec<Field>, types: Arc<Types>) -> Self {
        // Of the game objects only those named elsewhere are of use, and there are many.
        let named: FxHashSet<[u8; 16]> = uses.iter().filter(|one| matches!(one.place, Place::Value(_))).map(|one| one.guid).collect();
        uses.retain(|one| !matches!(one.place, Place::Node(_)) || named.contains(&one.guid));
        uses.par_sort_unstable();
        uses.shrink_to_fit();
        // By field, the last GUID counted in it.
        let mut last = vec![NONE.0; fields.len()];
        for one in uses.iter().filter(|one| matches!(one.place, Place::Value(_))) {
            let (field, last) = (&mut fields[one.field as usize], &mut last[one.field as usize]);
            field.count += 1;
            field.distinct += (*last != one.guid) as u32;
            *last = one.guid;
        }
        Self { uses, fields, types }
    }

    /// The lines `places` of `file` are on when its objects are text; `None` for one that is not written.
    pub fn lines(&self, archive: &Archive, file: NodeId, places: &[Place]) -> Vec<Option<u32>> {
        if places.iter().all(|place| matches!(place, Place::Message(_))) {
            return vec![None; places.len()];
        }
        let Ok(objects) = archive.linked_objects(file, &self.types) else { return vec![None; places.len()] };
        let text = Text::new(&objects);
        text.lines_of(places)
    }

    /// Everywhere `guid` is, file by file.
    pub fn uses(&self, guid: Guid) -> &[Use] {
        let start = self.uses.partition_point(|one| one.guid < guid.0);
        let rest = &self.uses[start..];
        &rest[..rest.partition_point(|one| one.guid == guid.0)]
    }

    /// Whether `guid` is at `place` of `file`.
    pub fn is_at(&self, guid: Guid, file: NodeId, place: Place) -> bool {
        self.uses(guid).binary_search_by(|one| (one.file, one.place).cmp(&(file, place))).is_ok()
    }

    /// The field a use is in, `None` for a message or a game object.
    pub fn field(&self, one: &Use) -> Option<&Field> {
        matches!(one.place, Place::Value(_)).then(|| &self.fields[one.field as usize])
    }

    /// What `guid` is the number of: a message, a game object, or the object with it in a field that never has one
    /// twice. `None` when that does not tell, as with two such fields.
    pub fn definition(&self, guid: Guid) -> Option<&Use> {
        let uses = self.uses(guid);
        let mut owners = uses.iter().filter(|one| !matches!(one.place, Place::Value(_))).peekable();
        if owners.peek().is_some() {
            return only(owners);
        }
        if uses.len() < 2 {
            return None;
        }
        let by = |defines: fn(&Field) -> bool| {
            let mut all = uses.iter().filter(|one| defines(&self.fields[one.field as usize])).peekable();
            all.peek().is_some().then(|| only(all))
        };
        by(Field::defines).or_else(|| by(Field::nearly_defines)).flatten()
    }

    /// The message `guid` is the number of, and its file.
    pub fn message(&self, guid: Guid) -> Option<(NodeId, u32)> {
        self.uses(guid).iter().find_map(|one| if let Place::Message(index) = one.place { Some((one.file, index)) } else { None })
    }

    pub fn guids(&self) -> impl Iterator<Item = Guid> {
        self.uses.chunk_by(|a, b| a.guid == b.guid).map(|same| Guid(same[0].guid))
    }

    pub fn len(&self) -> usize {
        self.uses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.uses.is_empty()
    }
}

/// The one there is, `None` when there are more.
fn only<T>(mut all: impl Iterator<Item = T>) -> Option<T> {
    let first = all.next();
    if all.next().is_some() { None } else { first }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(name: &str, names: bool) -> Field {
        Field { type_name: "app.Row".into(), name: name.into(), names, count: 0, distinct: 0 }
    }

    fn at(guid: u8, file: NodeId, place: Place, field: u32) -> Use {
        Use { guid: [guid; 16], file, place, field }
    }

    #[test]
    fn a_guid_is_defined_where_no_other_row_has_it() {
        let links = Links::new(
            vec![
                // Two rows with numbers of their own, both named by lists, the first twice.
                at(1, 7, Place::Value(3), 0),
                at(2, 7, Place::Value(9), 0),
                at(1, 8, Place::Value(1), 1),
                at(1, 8, Place::Value(2), 1),
                at(2, 9, Place::Value(1), 1),
                // A message, and a game object nothing names.
                at(3, 5, Place::Message(4), 0),
                at(3, 8, Place::Value(5), 2),
                at(4, 8, Place::Node(0), 0),
                // One among others of its field, and one in two places of the same.
                at(5, 8, Place::Value(6), 2),
                at(6, 8, Place::Value(7), 2),
                at(6, 9, Place::Value(7), 2),
            ],
            vec![field("Id", false), field("Others", true), field("Text", false)],
            Arc::new(Types::read(b"{}").unwrap()),
        );
        let definition = |guid: u8| links.definition(Guid([guid; 16])).map(|one| (one.file, one.place));
        assert_eq!(definition(1), Some((7, Place::Value(3))));
        assert_eq!(definition(2), Some((7, Place::Value(9))));
        assert_eq!(definition(3), Some((5, Place::Message(4))));
        assert_eq!((definition(5), definition(6)), (None, None));
        assert_eq!(links.uses(Guid([1; 16])).len(), 3);
        assert!(links.uses(Guid([4; 16])).is_empty(), "nothing names it");
        assert_eq!(links.message(Guid([3; 16])), Some((5, 4)));
    }
}
