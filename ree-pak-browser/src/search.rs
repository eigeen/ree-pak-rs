//! Text looked for in all messages and objects of an archive. Nearly all files are told by their bytes to be without it
//! and are not parsed.
mod words;

use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, PoisonError, atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed}},
    thread,
};

use ree_formats::msg::MsgFile;
use ree_rsz::{Fields, Guid, Names, Objects, State, Types, Value};
use rustc_hash::FxHashSet;

use crate::{
    Archive, ExportProgress, NodeId, SortKey,
    contents::is_objects_name,
    links::{Place, WORKERS, is_messages},
};
pub use words::Words;

/// A search ends with the file that brings it to as many places.
pub const MOST: usize = 10_000;
/// The places kept of one file; the others are only counted.
const MOST_IN_FILE: usize = 100;
/// Files a thread takes at a time.
const TAKEN: usize = 32;
/// Characters kept of a text.
const EXCERPT: usize = 160;

/// Where to look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    Messages,
    /// What objects have: texts, paths, GUIDs, and numbers by their names.
    Values,
    /// What fields and types are called.
    Names,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitKind {
    Message,
    Value,
    /// The name of a field, once for a file.
    Field,
    /// The name of a type, once for a file.
    Type,
}

/// A place the text is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub place: Place,
    pub kind: HitKind,
    /// Of a message or a field.
    pub name: String,
    /// The part of the message or the value with the text in it.
    pub text: String,
    /// The full name of the type it is in.
    pub type_name: String,
    /// The number of a message's language.
    pub language: Option<u32>,
    pub guid: Option<Guid>,
}

pub struct FoundFile {
    pub file: NodeId,
    /// How many places there are, those not kept too.
    pub count: usize,
    pub hits: Vec<Hit>,
}

pub struct TextSearch<'a> {
    pub words: &'a Words,
    pub scope: Scope,
    /// The languages to rather show a message in, the first before the others.
    pub languages: &'a [u32],
    /// Without them only messages are looked through.
    pub types: Option<&'a Arc<Types>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// Everything was looked through.
    Whole,
    /// There is more than [`MOST`].
    Full,
    Cancelled,
}

impl Archive {
    /// Gives `found` the files with the text in the order of their names, those with messages first, as they are come upon.
    pub fn search_text(&self, search: &TextSearch, progress: &ExportProgress, found: impl FnMut(FoundFile) + Send) -> Ended {
        let files = self.searched_files.get_or_init(|| self.files_to_search());
        let messages = files.partition_point(|&file| is_messages(&self.tree().get(file).name));
        let files = match (search.scope, search.types) {
            (Scope::Messages, _) | (Scope::All, None) => &files[..messages],
            (_, None) => &[],
            (Scope::All, _) => &files[..],
            _ => &files[messages..],
        };
        progress.files_total.store(files.len() as u64, Relaxed);
        let names = search.types.map(|types| {
            types.names(|name| search.words.are_in(name), matches!(search.scope, Scope::All | Scope::Names), matches!(search.scope, Scope::All | Scope::Values))
        });
        struct Results<F> {
            found: F,
            /// Of parts of the list come upon before the ones ahead of them.
            waiting: BTreeMap<usize, Vec<FoundFile>>,
            next: usize,
            count: usize,
        }
        let results = Mutex::new(Results { found, waiting: BTreeMap::new(), next: 0, count: 0 });
        let (taken, full) = (AtomicUsize::new(0), AtomicBool::new(false));
        let work = || loop {
            let part = taken.fetch_add(1, Relaxed);
            let Some(files) = files.chunks(TAKEN).nth(part) else { return };
            let mut here = Vec::new();
            for &file in files {
                if full.load(Relaxed) || progress.is_cancelled() {
                    return;
                }
                // One that cannot be read has nothing.
                here.extend(self.search_file(file, search, names.as_ref()).ok().flatten());
            }
            progress.files_done.fetch_add(files.len() as u64, Relaxed);
            let mut results = results.lock().unwrap_or_else(PoisonError::into_inner);
            let results = &mut *results;
            results.waiting.insert(part, here);
            while let Some(files) = results.waiting.remove(&results.next) {
                results.next += 1;
                for file in files {
                    if results.count >= MOST {
                        full.store(true, Relaxed);
                        return;
                    }
                    results.count += file.hits.len();
                    (results.found)(file);
                }
            }
        };
        let workers = thread::available_parallelism().map_or(1, usize::from).min(WORKERS);
        thread::scope(|scope| (0..workers).for_each(|_| drop(scope.spawn(work))));
        match (progress.is_cancelled(), full.into_inner()) {
            (true, _) => Ended::Cancelled,
            (_, true) => Ended::Full,
            _ => Ended::Whole,
        }
    }

    /// The files with messages, then those with objects, each in the order the listing has them in.
    fn files_to_search(&self) -> Vec<NodeId> {
        let (mut messages, mut objects) = (Vec::new(), Vec::new());
        let mut left = vec![self.root()];
        while let Some(id) = left.pop() {
            let node = self.tree().get(id);
            if node.is_dir() {
                left.extend(self.tree().sorted_nodes(self.tree().children(id), SortKey::Name, false).into_iter().rev());
            } else if is_messages(&node.name) {
                messages.push(id);
            } else if is_objects_name(&node.name) {
                objects.push(id);
            }
        }
        messages.append(&mut objects);
        messages
    }

    fn search_file(&self, file: NodeId, search: &TextSearch, names: Option<&Names>) -> io::Result<Option<FoundFile>> {
        let data = self.whole(file)?;
        let words = search.words;
        let mut found = Hits { words, count: 0, hits: Vec::new() };
        let name = &self.tree().get(file).name;
        if is_messages(name) {
            if let Some(file) = MsgFile::read_if(data, |plain| words.are_in_bytes(plain)).map_err(io::Error::other)? {
                found.messages(&file, search.languages);
            }
        } else if let (Some(types), Some(names)) = (search.types, names) {
            let version = crate::contents::version(name).unwrap_or(u32::MAX);
            let with_values = search.scope != Scope::Names;
            if names.are_in(&data, version) || with_values && words.are_in_bytes(&data) {
                let objects = Objects::read(&data, version, Arc::clone(types)).map_err(io::Error::other)?;
                found.objects(&objects, names, with_values, search.scope != Scope::Values);
            }
        }
        Ok((found.count > 0).then_some(FoundFile { file, count: found.count, hits: found.hits }))
    }
}

struct Hits<'a> {
    words: &'a Words,
    count: usize,
    hits: Vec<Hit>,
}

impl Hits<'_> {
    fn add(&mut self, hit: impl FnOnce(&Words) -> Hit) {
        self.count += 1;
        if self.hits.len() < MOST_IN_FILE {
            self.hits.push(hit(self.words));
        }
    }

    fn messages(&mut self, file: &MsgFile, wanted: &[u32]) {
        // The languages wanted, then the others.
        let mut order: Vec<usize> = (0..file.languages.len()).collect();
        order.sort_by_key(|&at| wanted.iter().position(|wanted| *wanted == file.languages[at]).unwrap_or(usize::MAX));
        for (index, message) in file.messages.iter().enumerate() {
            let words = self.words;
            let text = order.iter().copied().find(|&at| message.texts.get(at).is_some_and(|text| words.are_in(text)));
            let guid = Guid(message.id);
            if text.is_none() && !words.are_in(&message.name) && words.guid != Some(guid) {
                continue;
            }
            let language = text.or(order.first().copied());
            self.add(|words| Hit {
                place: Place::Message(index as u32),
                kind: HitKind::Message,
                name: message.name.clone(),
                text: language.and_then(|at| message.texts.get(at)).map(|text| words.excerpt(text, EXCERPT)).unwrap_or_default(),
                type_name: String::new(),
                language: language.map(|at| file.languages[at]),
                guid: Some(guid),
            });
        }
    }

    fn objects(&mut self, objects: &Objects, names: &Names, with_values: bool, with_names: bool) {
        let mut walk = Walk { hits: self, objects, names, with_values, with_names, seen: FxHashSet::default() };
        if with_values {
            for node in objects.all_nodes() {
                let place = Place::Node(node.index());
                if let Some(prefab) = node.prefab().filter(|path| walk.hits.words.are_in(path)) {
                    walk.value(place, "Prefab", "via.GameObject", prefab, None);
                }
                if let Some(guid) = node.guid().filter(|guid| walk.is_wanted(*guid)) {
                    walk.value(place, node.name().unwrap_or_default(), "via.GameObject", &guid.to_string(), Some(guid));
                }
            }
        }
        // One kept in the file has its fields with the object they are of.
        for object in objects.iter().filter(|object| object.state() == State::Read) {
            if let Some(fields) = object.fields() {
                walk.fields(fields, Some(object.index()));
            }
        }
    }
}

struct Walk<'a, 'w> {
    hits: &'a mut Hits<'w>,
    objects: &'a Objects,
    names: &'a Names,
    with_values: bool,
    with_names: bool,
    /// The types whose names were looked at, by where those are.
    seen: FxHashSet<*const u8>,
}

impl<'a> Walk<'a, '_> {
    fn is_wanted(&self, guid: Guid) -> bool {
        self.hits.words.guid == Some(guid)
    }

    fn value(&mut self, place: Place, name: &str, type_name: &str, text: &str, guid: Option<Guid>) {
        self.hits.add(|words| Hit {
            place,
            kind: HitKind::Value,
            name: name.to_owned(),
            text: words.excerpt(text, EXCERPT),
            type_name: type_name.to_owned(),
            language: None,
            guid,
        });
    }

    /// `object` is the one they are of, `None` for those of a structure in one. Objects in them have their own turn.
    fn fields(&mut self, fields: Fields<'a>, object: Option<u32>) {
        let type_name = fields.type_name();
        if self.with_names && self.seen.insert(type_name.as_ptr()) {
            self.names_of(fields, object);
        }
        if !self.with_values {
            // Only those in it can have other names.
            for (_, value) in fields.iter() {
                match value {
                    Value::Struct(fields) => self.fields(fields, None),
                    Value::Array(array) if matches!(array.get(0), Some(Value::Struct(_))) => array.iter().filter_map(Value::as_struct).for_each(|fields| self.fields(fields, None)),
                    _ => {}
                }
            }
            return;
        }
        for ((name, value), index) in fields.iter().zip(fields.indices()) {
            match value {
                Value::Array(array) => array.indices().zip(array.iter()).for_each(|(index, value)| self.one(index, name, type_name, value)),
                value => self.one(index, name, type_name, value),
            }
        }
    }

    fn one(&mut self, index: u32, name: &str, type_name: &str, value: Value<'a>) {
        let place = Place::Value(index);
        match value {
            Value::Text(text) if self.hits.words.are_in(text) => self.value(place, name, type_name, text, None),
            Value::Guid(guid) | Value::GameObject(guid) if self.is_wanted(guid) => self.value(place, name, type_name, &guid.to_string(), Some(guid)),
            Value::Object(object) => {
                if let State::File(path) = object.state()
                    && self.hits.words.are_in(path)
                {
                    self.value(place, name, type_name, path, None);
                }
            }
            Value::Struct(fields) => self.fields(fields, None),
            Value::Signed(_) | Value::Unsigned(_) => {
                if let Some(member) = self.names.enum_name(self.objects, index).filter(|member| self.hits.words.are_in(member)) {
                    self.value(place, name, type_name, &member, None);
                }
            }
            _ => {}
        }
    }

    fn names_of(&mut self, fields: Fields<'a>, object: Option<u32>) {
        let type_name = fields.type_name();
        let hit = |place, kind, name: &str| Hit { place, kind, name: name.to_owned(), text: String::new(), type_name: type_name.to_owned(), language: None, guid: None };
        let first = fields.indices().start;
        if self.hits.words.are_in(type_name) {
            // A structure is where its first field is, near enough.
            let place = object.map_or(Place::Value(first), Place::Object);
            self.hits.add(|_| hit(place, HitKind::Type, ""));
        }
        for ((name, _), index) in fields.iter().zip(fields.indices()) {
            if self.hits.words.are_in(name) {
                self.hits.add(|_| hit(Place::Value(index), HitKind::Field, name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::write_pak;

    const TYPES: &[u8] = br#"{
      "10": {"name": "app.ItemData", "crc": "a", "fields": [
        {"name": "Title", "type": "String", "size": 4, "align": 4, "array": false},
        {"name": "Rarity", "type": "S32", "original_type": "app.Rarity", "size": 4, "align": 4, "array": true},
        {"name": "Owner", "type": "Guid", "size": 16, "align": 8, "array": false}]}
    }"#;

    /// User data with one item.
    fn item(title: &str, rarity: &[u32], owner: u8) -> Vec<u8> {
        let mut data = b"USR\0".to_vec();
        let u32s = |data: &mut Vec<u8>, values: &[u32]| data.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        u32s(&mut data, &[0, 0, 0, 0, 0, 0, 0, 48, 0, 0, 0]);
        u32s(&mut data, &[0x005a_5352, 16, 1, 2, 0, 0, 64, 0, 80, 0, 80, 0, 1, 0, 0, 0]);
        u32s(&mut data, &[0, 0, 0x10, 0xa]);
        let units: Vec<u16> = title.encode_utf16().collect();
        u32s(&mut data, &[units.len() as u32]);
        data.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
        data.resize(data.len().next_multiple_of(4), 0);
        u32s(&mut data, &[rarity.len() as u32]);
        u32s(&mut data, rarity);
        data.resize(data.len().next_multiple_of(8), 0);
        data.extend([owner; 16]);
        data
    }

    #[test]
    fn values_are_found_by_what_they_show_as() {
        let dir = tempfile::tempdir().unwrap();
        let pak = dir.path().join("a.pak");
        let files = [("natives/STM/b.user.3", item("Rusty Sword", &[1, 2, 2], 1)), ("natives/STM/a.user.3", item("Shield", &[1], 2)), ("natives/STM/c.user.3", b"USR\0 broken".to_vec())];
        write_pak(&pak, &files.each_ref().map(|(name, data)| (*name, &data[..])));
        let names = ree_pak_core::filename::FileNameTable::from_list(files.each_ref().map(|(name, _)| *name)).unwrap();
        let archive = Archive::open(&[pak], Some(&names)).unwrap();
        let mut types = Types::read(TYPES).unwrap();
        types.read_enums(br#"{"app.Rarity": [{"name": "Common", "value": 1}, {"name": "Legendary", "value": 2}]}"#).unwrap();
        let types = Arc::new(types);
        let search = |words: &str, scope| {
            let mut found = Vec::new();
            let words = Words::new(words).unwrap();
            let ended = archive.search_text(&TextSearch { words: &words, scope, languages: &[], types: Some(&types) }, &ExportProgress::default(), |file| {
                let name = archive.info(file.file).unwrap().name;
                found.extend(file.hits.into_iter().map(|hit| (name[..1].to_owned(), hit.kind, hit.name, hit.text)));
            });
            assert_eq!(ended, Ended::Whole);
            found
        };
        let hit = |file: &str, kind, name: &str, text: &str| (file.to_owned(), kind, name.to_owned(), text.to_owned());
        assert_eq!(search("SWORD", Scope::All), [hit("b", HitKind::Value, "Title", "Rusty Sword")]);
        assert_eq!(search("legend", Scope::All), vec![hit("b", HitKind::Value, "Rarity", "Legendary"); 2]);
        assert_eq!(search("common", Scope::Values).len(), 2);
        assert_eq!(search("rarity", Scope::All), ["a", "b"].map(|file| hit(file, HitKind::Field, "Rarity", "")));
        assert_eq!(search("itemdata", Scope::Names), ["a", "b"].map(|file| hit(file, HitKind::Type, "", "")));
        assert_eq!(search("02020202-0202-0202-0202-020202020202", Scope::All).len(), 1);
        assert_eq!((search("rarity", Scope::Values), search("sword", Scope::Names), search("sword", Scope::Messages)), (vec![], vec![], vec![]));
    }
}
