//! Objects as text to read, select and copy: JSON with comments, one line for a value.
mod json;

use std::{
    collections::{HashMap, HashSet},
    fmt::{Display, Write},
};

use crate::links;
use ree_formats::is_path;
use ree_rsz::{Array, Fields, Guid, Node, Object, Objects, State, Value};

pub use json::write_json;

/// How long a line with many numbers gets.
const WIDTH: usize = 100;
const INDENT: usize = 2;
/// How deep what is written is in one another at most: only a broken file, or a long chain of objects, gets there.
const MAX_DEPTH: usize = 200;

/// What a line stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// It closes what an earlier one opened.
    End,
    /// A folder or a game object.
    Node(u32),
    Object(u32),
    Value(u32),
    /// The prefab a game object is made from.
    Prefab(u32),
}

/// Lines that fold into the first of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fold {
    pub start: u32,
    /// The last one.
    pub end: u32,
    /// Whether it is a component: of a game object one first wants to know which it has.
    pub is_component: bool,
}

/// A line to be careful about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Doubt {
    pub line: u32,
    /// It could not be read; otherwise it was written with another layout than its type now has.
    pub is_unread: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    /// A field's name, or a game object's.
    Name,
    /// A type's name, in a comment.
    Type,
    /// A number by its name.
    Enum,
    Guid,
    File,
    /// Names an object of the file that is written on another line.
    Object,
}

/// Text on a line that means more than its syntax tells, in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub line: u32,
    pub start: u32,
    pub end: u32,
    pub kind: MarkKind,
}

/// The objects of a file as text.
pub struct Text {
    pub text: String,
    /// In the order of the text.
    pub marks: Vec<Mark>,
    pub folds: Vec<Fold>,
    pub doubts: Vec<Doubt>,
    /// Where each line starts, and what it stands for.
    lines: Vec<(usize, Place)>,
    /// By an object, the line it is written on; the same for folders and game objects.
    written: HashMap<u32, u32>,
    nodes: HashMap<u32, u32>,
}

/// More about a line than it says.
#[derive(Debug, Default, PartialEq)]
pub struct Details {
    /// The value as such, without quotes; `None` for what has parts.
    pub value: Option<String>,
    /// The full name of the object's type, or of the enum the number is of.
    pub type_name: Option<String>,
    /// The number, when the line has its name.
    pub number: Option<String>,
    /// The file it names.
    pub path: Option<String>,
    pub guid: Option<Guid>,
    pub color: Option<[u8; 4]>,
    /// The line with the object, which this one only names.
    pub written_at: Option<u32>,
    /// What in the line leads to the file or the object.
    pub link: Option<Mark>,
}

/// How many objects were written with another layout than their type now has, and how many could not be read.
pub fn doubts(objects: &Objects) -> (usize, usize) {
    let count = |test: fn(&Object) -> bool| objects.iter().filter(test).count();
    (count(|object| object.is_changed()), count(|object| object.state() == State::Unread))
}

impl Text {
    pub fn new(objects: &Objects) -> Self {
        let text = Self { text: String::new(), folds: Vec::new(), marks: Vec::new(), doubts: Vec::new(), lines: Vec::new(), written: HashMap::new(), nodes: HashMap::new() };
        let mut writer = Writer { objects, to: text, depth: 0 };
        if objects.nodes().len() > 0 {
            objects.nodes().for_each(|node| writer.node(node));
        } else {
            objects.roots().for_each(|object| writer.object(Place::Object(object.index()), "", None, object, false));
        }
        writer.to
    }

    /// What `mark` is on, without quotes.
    pub fn marked(&self, mark: &Mark) -> String {
        let line = self.text[self.lines[mark.line as usize].0..].lines().next().unwrap_or_default();
        let units: Vec<u16> = line.encode_utf16().skip(mark.start as usize).take((mark.end - mark.start) as usize).collect();
        let text = String::from_utf16_lossy(&units);
        serde_json::from_str(&text).unwrap_or(text)
    }

    /// Where the GUID on `line` is, for what has one of its own or names one.
    pub fn place(&self, line: u32) -> Option<links::Place> {
        match self.lines.get(line as usize)?.1 {
            Place::Node(index) => Some(links::Place::Node(index)),
            Place::Value(index) => Some(links::Place::Value(index)),
            _ => None,
        }
    }

    /// The line `place` is on; `None` for an object nothing leads to, which is not written.
    pub fn line_of(&self, place: links::Place) -> Option<u32> {
        self.lines_of(&[place])[0]
    }

    pub fn lines_of(&self, places: &[links::Place]) -> Vec<Option<u32>> {
        let wanted: HashSet<u32> = places.iter().filter_map(|place| if let links::Place::Value(index) = place { Some(*index) } else { None }).collect();
        let values = self.lines.iter().zip(0..).filter_map(|(&(_, place), line)| match place {
            Place::Value(index) if wanted.contains(&index) => Some((index, line)),
            _ => None,
        });
        let values: HashMap<u32, u32> = values.collect();
        let line = |place: &links::Place| match place {
            links::Place::Node(index) => self.nodes.get(index).copied(),
            links::Place::Value(index) => values.get(index).copied(),
            links::Place::Object(index) => self.written.get(index).copied(),
            links::Place::Message(_) => None,
        };
        places.iter().map(line).collect()
    }

    /// Whether there is a GUID in it that others can have too.
    pub fn has_guids(&self) -> bool {
        !self.nodes.is_empty() || self.marks.iter().any(|mark| mark.kind == MarkKind::Guid)
    }

    /// The GUID `mark` is on.
    pub fn guid(&self, objects: &Objects, mark: &Mark) -> Option<Guid> {
        match self.lines[mark.line as usize].1 {
            Place::Value(index) if mark.kind == MarkKind::Guid => match objects.value(index) {
                Value::Guid(guid) | Value::GameObject(guid) => Some(guid),
                _ => None,
            },
            _ => None,
        }
    }

    /// What there is to know about `line`. `objects` are the ones this is the text of.
    pub fn details(&self, objects: &Objects, line: u32) -> Option<Details> {
        let place = self.lines.get(line as usize)?.1;
        let mut details = Details::default();
        let mut of_object = |object: Object| {
            details.type_name = object.type_name().map(str::to_owned);
            if let State::File(path) = object.state() {
                details.path = Some(path.to_owned());
            }
            details.written_at = self.written.get(&object.index()).copied().filter(|&at| at != line);
        };
        match place {
            Place::End => return None,
            Place::Node(index) => details.guid = objects.node(index).guid(),
            Place::Prefab(index) => details.path = objects.node(index).prefab().map(str::to_owned),
            Place::Object(index) => of_object(objects.object(index)),
            Place::Value(index) => match objects.value(index) {
                Value::Object(object) => of_object(object),
                Value::Struct(fields) => details.type_name = Some(fields.type_name().to_owned()),
                Value::Text(text) if is_path(text) => details.path = Some(text.to_owned()),
                Value::Guid(guid) => details.guid = Some(guid),
                Value::GameObject(guid) => {
                    details.guid = Some(guid);
                    details.written_at = objects.game_object(guid).and_then(|node| self.nodes.get(&node.index())).copied();
                }
                Value::Color(color) => details.color = Some(color),
                value @ (Value::Signed(_) | Value::Unsigned(_)) => {
                    details.type_name = objects.enum_type(index).map(str::to_owned);
                    details.value = objects.enum_name(index).map(|name| name.into_owned());
                    details.number = details.value.as_ref().and_then(|_| plain(value));
                }
                _ => {}
            },
        }
        if details.value.is_none() {
            details.value = details.path.clone().or(details.guid.map(|guid| guid.to_string())).or_else(|| match place {
                Place::Value(index) => match objects.value(index) {
                    Value::Text(text) => Some(text.to_owned()),
                    value => plain(value).map(|text| text.trim_matches('"').to_owned()),
                },
                _ => None,
            });
        }
        let first = self.marks.partition_point(|mark| mark.line < line);
        let marks = self.marks[first..].iter().take_while(|mark| mark.line == line);
        details.link = marks.copied().find(|mark| matches!(mark.kind, MarkKind::File | MarkKind::Object | MarkKind::Guid));
        Some(details)
    }
}

const TOO_DEEP: &str = "nested too deep";

struct Writer<'a> {
    objects: &'a Objects,
    to: Text,
    depth: usize,
}

/// The comment of a line: which element of an array it is, of what type, and what else there is to say.
#[derive(Default)]
struct Note<'a> {
    index: Option<usize>,
    type_name: &'a str,
    more: String,
}

impl Note<'_> {
    fn new(more: impl ToString) -> Self {
        Self { more: more.to_string(), ..Self::default() }
    }
}

impl<'a> Writer<'a> {
    /// A line with `name` before `value`, which `kind` says more about, and `note` as a comment.
    fn line(&mut self, place: Place, name: &str, value: &str, kind: Option<MarkKind>, note: &Note) {
        let Text { text, lines, marks, .. } = &mut self.to;
        let (line, line_start) = (lines.len() as u32, text.len());
        let mut mark = |text: &str, start: usize, kind| {
            let units = |range: &str| range.encode_utf16().count() as u32;
            let before = units(&text[line_start..start]);
            marks.push(Mark { line, start: before, end: before + units(&text[start..]), kind });
        };
        lines.push((text.len(), place));
        text.extend(std::iter::repeat_n(' ', self.depth * INDENT));
        let name_start = text.len();
        if is_word(name) {
            text.push_str(name);
        } else if !name.is_empty() {
            text.push_str(&quoted(name));
        }
        if !name.is_empty() {
            mark(text, name_start, MarkKind::Name);
            text.push_str(": ");
        }
        text.push_str(value);
        if let Some(kind) = kind {
            mark(text, text.len() - value.len(), kind);
        }
        let opens = value.ends_with(['{', '[']) && !matches!(place, Place::End);
        if self.depth > 0 && !opens {
            text.push(',');
        }
        let mut before = " // ";
        if let Some(index) = note.index {
            let _ = write!(text, "{before}{index}");
            before = " ";
        }
        if !note.type_name.is_empty() {
            text.push_str(before);
            text.push_str(note.type_name);
            mark(text, text.len() - note.type_name.len(), MarkKind::Type);
            before = ", ";
        }
        if !note.more.is_empty() {
            text.push_str(before);
            text.push_str(&note.more);
        }
        text.push('\n');
    }

    /// Lines `content` writes between brackets.
    fn block(&mut self, place: Place, name: &str, brackets: [&str; 2], note: &Note, is_component: bool, content: impl FnOnce(&mut Self)) {
        let start = self.to.lines.len() as u32;
        self.line(place, name, brackets[0], None, note);
        self.depth += 1;
        content(self);
        self.depth -= 1;
        self.line(Place::End, "", brackets[1], None, &Note::default());
        self.to.folds.push(Fold { start, end: self.to.lines.len() as u32 - 1, is_component });
    }

    fn node(&mut self, node: Node<'a>) {
        let place = Place::Node(node.index());
        let kind = if node.is_folder() { "Folder" } else { "GameObject" };
        if self.depth >= MAX_DEPTH {
            return self.line(place, node.name().unwrap_or("?"), "{…}", None, &Note { type_name: kind, more: TOO_DEEP.into(), ..Note::default() });
        }
        self.to.nodes.insert(node.index(), self.to.lines.len() as u32);
        self.block(place, node.name().unwrap_or("?"), ["{", "}"], &Note { type_name: kind, ..Note::default() }, false, |writer| {
            if let Some(prefab) = node.prefab() {
                writer.line(Place::Prefab(node.index()), "Prefab", &quoted(prefab), Some(MarkKind::File), &Note::default());
            }
            for object in [node.object()].into_iter().chain(node.components()) {
                writer.object(Place::Object(object.index()), object.type_name().map_or("?", short), None, object, true);
            }
            node.children().for_each(|child| writer.node(child));
        });
    }

    /// `index` for an element of an array.
    fn object(&mut self, place: Place, name: &str, index: Option<usize>, object: Object<'a>, is_component: bool) {
        let line = self.to.lines.len() as u32;
        let type_name = object.type_name().map_or("", short);
        // A component goes by its type already.
        let mut note = Note { index, type_name: if name == type_name { "" } else { type_name }, more: String::new() };
        if object.is_changed() || object.state() == State::Unread {
            self.to.doubts.push(Doubt { line, is_unread: object.state() == State::Unread });
        }
        match object.state() {
            State::Null | State::Unread => self.line(place, name, "null", None, &note),
            State::File(path) => self.line(place, name, &quoted(path), Some(MarkKind::File), &note),
            State::Read | State::Embedded => {
                // Objects can name one another in a circle.
                if let Some(at) = self.to.written.get(&object.index()) {
                    note.more = format!("line {}", at + 1);
                    return self.line(place, name, "{…}", Some(MarkKind::Object), &note);
                }
                if self.depth >= MAX_DEPTH {
                    note.more = TOO_DEEP.into();
                    return self.line(place, name, "{…}", None, &note);
                }
                self.to.written.insert(object.index(), line);
                self.fields(place, name, &note, object.fields(), is_component);
            }
        }
    }

    fn fields(&mut self, place: Place, name: &str, note: &Note, fields: Option<Fields<'a>>, is_component: bool) {
        let Some(fields) = fields.filter(|fields| !fields.indices().is_empty()) else {
            return self.line(place, name, "{}", None, note);
        };
        self.block(place, name, ["{", "}"], note, is_component, |writer| {
            for ((name, value), index) in fields.iter().zip(fields.indices()) {
                writer.value(index, name, None, value);
            }
        });
    }

    fn value(&mut self, index: u32, name: &str, element: Option<usize>, value: Value<'a>) {
        let place = Place::Value(index);
        match value {
            Value::Object(object) => self.object(place, name, element, object, false),
            Value::Struct(fields) => self.fields(place, name, &Note { index: element, type_name: short(fields.type_name()), more: String::new() }, Some(fields), false),
            Value::Array(array) => self.array(place, name, array),
            Value::GameObject(guid) => match self.objects.game_object(guid).and_then(|node| node.name()) {
                Some(object) => self.line(place, name, &quoted(object), Some(MarkKind::Object), &Note::new(guid)),
                None => self.line(place, name, &quoted(&guid.to_string()), Some(MarkKind::Guid), &Note::default()),
            },
            _ => {
                let text = plain(value).unwrap_or_default();
                let kind = match value {
                    Value::Guid(_) => Some(MarkKind::Guid),
                    Value::Text(text) if is_path(text) => Some(MarkKind::File),
                    _ => None,
                };
                match self.objects.enum_name(index) {
                    Some(member) => self.line(place, name, &quoted(&member), Some(MarkKind::Enum), &Note::new(text)),
                    None => self.line(place, name, &text, kind, &Note::default()),
                }
            }
        }
    }

    fn array(&mut self, place: Place, name: &str, array: Array<'a>) {
        if array.is_empty() {
            return self.line(place, name, "[]", None, &Note::default());
        }
        let is_number = |value: &Value| matches!(value, Value::Bool(_) | Value::Signed(_) | Value::Unsigned(_) | Value::Float(_) | Value::Double(_));
        let first = array.indices().start;
        if !array.get(0).is_some_and(|value| is_number(&value)) || self.objects.enum_name(first).is_some() {
            return self.block(place, name, ["[", "]"], &Note::new(array.len()), false, |writer| {
                for (at, (index, value)) in array.indices().zip(array.iter()).enumerate() {
                    writer.value(index, "", Some(at), value);
                }
            });
        }
        // As many numbers to a line as there is room for.
        let mut rows = vec![String::new()];
        for number in array.iter().filter_map(plain) {
            let row = rows.last_mut().unwrap();
            if row.is_empty() {
                *row = number;
            } else if row.len() + number.len() + 2 <= WIDTH {
                let _ = write!(row, ", {number}");
            } else {
                rows.push(number);
            }
        }
        match &*rows {
            [row] => self.line(place, name, &format!("[{row}]"), None, &Note::default()),
            rows => self.block(place, name, ["[", "]"], &Note::new(array.len()), false, |writer| {
                rows.iter().for_each(|row| writer.line(place, "", row, None, &Note::default()));
            }),
        }
    }
}

/// A value on its own, `None` for what has parts.
fn plain(value: Value) -> Option<String> {
    Some(match value {
        Value::Bool(value) => value.to_string(),
        Value::Signed(value) => value.to_string(),
        Value::Unsigned(value) => value.to_string(),
        Value::Float(value) => number(widen(value)),
        Value::Double(value) => number(value),
        Value::Text(text) => quoted(text),
        Value::Guid(guid) | Value::GameObject(guid) => quoted(&guid.to_string()),
        Value::Color(color) => format!("\"#{}\"", hex(&color)),
        Value::Floats(floats) => list(floats.iter().map(|&value| number(widen(value)))),
        Value::Numbers(numbers) => list(numbers.iter().map(|&value| number(value))),
        Value::Bytes(bytes) => format!("\"{}\"", hex(bytes)),
        Value::Object(_) | Value::Array(_) | Value::Struct(_) => return None,
    })
}

fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether a name needs no quotes.
fn is_word(name: &str) -> bool {
    !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn list(parts: impl Iterator<Item = impl Display>) -> String {
    let parts: Vec<_> = parts.map(|part| part.to_string()).collect();
    format!("[{}]", parts.join(", "))
}

/// A type's name without its namespace.
pub fn short(name: &str) -> &str {
    let end = name.find(['<', '`', '[']).unwrap_or(name.len());
    name[..end].rfind('.').map_or(name, |dot| &name[dot + 1..])
}

/// The number `value` is written as, not the closest to it: 0.1 stays 0.1.
fn widen(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(value.into())
}

/// Short enough to read: far from 1 with an exponent.
fn number(value: f64) -> String {
    if value != 0.0 && value.is_finite() && !(1e-5..1e12).contains(&value.abs()) { format!("{value:e}") } else { value.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ree_rsz::Types;
    use std::sync::Arc;

    const TYPES: &str = r#"{
      "10": {"name": "via.GameObject", "crc": "a", "fields": [{"name": "v0", "type": "String", "size": 4, "align": 4, "array": false}]},
      "20": {"name": "app.Shape", "crc": "b", "fields": [
        {"name": "Weight", "type": "F32", "size": 4, "align": 4, "array": false},
        {"name": "Center", "type": "Vec3", "size": 16, "align": 16, "array": false},
        {"name": "Levels", "type": "S32", "original_type": "app.Level", "size": 4, "align": 4, "array": true}]},
      "30": {"name": "app.Link", "crc": "c", "fields": [{"name": "Next", "type": "Object", "size": 4, "align": 4, "array": false}]}
    }"#;

    #[test]
    fn a_long_chain_of_objects_ends_where_it_is_too_deep() {
        const COUNT: u32 = 20_000;
        let fields_at = 64 + (COUNT + 1) * 8;
        let mut data = b"USR\0".to_vec();
        let u32s = |data: &mut Vec<u8>, values: &[u32]| data.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        u32s(&mut data, &[0, 0, 0, 0, 0, 0, 0, 48, 0, 0, 0]);
        u32s(&mut data, &[0x005a_5352, 16, 1, COUNT + 1, 0, 0, 64, 0, fields_at, 0, fields_at, 0, 1, 0, 0, 0]);
        u32s(&mut data, &[0, 0]);
        (0..COUNT).for_each(|_| u32s(&mut data, &[0x30, 0xc]));
        (1..=COUNT).for_each(|index| u32s(&mut data, &[if index < COUNT { index + 1 } else { 0 }]));
        let objects = Objects::read(&data, 2, Arc::new(Types::read(TYPES.as_bytes()).unwrap())).unwrap();
        assert_eq!(doubts(&objects), (0, 0));
        let text = Text::new(&objects).text;
        assert_eq!((text.matches("{…}").count(), text.lines().count()), (1, MAX_DEPTH * 2 + 1));
        assert!(write_json(&objects, &mut std::io::sink()).is_err());
    }

    /// A prefab: the game object `House` with a component, and `Door` under it.
    fn prefab() -> Objects {
        let mut data = b"PFB\0".to_vec();
        let u32s = |data: &mut Vec<u8>, values: &[u32]| data.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        let name = |data: &mut Vec<u8>, name: &str| {
            data.resize(data.len().next_multiple_of(4), 0);
            data.extend((name.len() as u32).to_le_bytes());
            data.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        };
        // Where the objects are, then the game objects by their place in the table: parent, components.
        u32s(&mut data, &[2, 0, 0, 0, 0, 0, 0, 64, 0]);
        u32s(&mut data, &[0, u32::MAX, 1, 2, 0, 0]);
        // Three objects after the one that stands for none, their types at 64 and their fields at 96.
        u32s(&mut data, &[0x005a_5352, 16, 3, 4, 0, 0, 64, 0, 96, 0, 96, 0, 1, 2, 3, 0]);
        u32s(&mut data, &[0, 0, 0x10, 0xa, 0x20, 0xb, 0x10, 0xa]);
        name(&mut data, "House");
        data.resize(data.len().next_multiple_of(4), 0);
        data.extend(0.1f32.to_le_bytes());
        data.resize(data.len().next_multiple_of(16), 0);
        data.extend([1e-7f32, -2.0, 3.5, 0.0].map(f32::to_le_bytes).as_flattened());
        u32s(&mut data, &[3, 7, 8, 9]);
        name(&mut data, "Door");
        let mut types = Types::read(TYPES.as_bytes()).unwrap();
        types.read_enums(br#"{"app.Level": [{"name": "Upper", "value": 7}]}"#).unwrap();
        Objects::read(&data, 16, Arc::new(types)).unwrap()
    }

    #[test]
    fn a_prefab_is_written_as_text() {
        let objects = prefab();
        let text = Text::new(&objects);
        let expected = r#"House: { // GameObject
  GameObject: {
    v0: "House",
  },
  Shape: {
    Weight: 0.1,
    Center: [1e-7, -2, 3.5],
    Levels: [ // 3
      "Upper", // 7
      8,
      9,
    ],
  },
  Door: { // GameObject
    GameObject: {
      v0: "Door",
    },
  },
}
"#;
        assert_eq!(text.text, expected);
        let folds: Vec<_> = text.folds.iter().map(|fold| (fold.start, fold.end, fold.is_component)).collect();
        assert_eq!(folds, [(1, 3, true), (7, 11, false), (4, 12, true), (14, 16, true), (13, 17, false), (0, 18, false)]);

        let details = |line| text.details(&objects, line);
        let names: Vec<_> = text.marks.iter().filter(|mark| mark.kind == MarkKind::Name).map(|mark| (mark.line, mark.start, mark.end)).collect();
        assert_eq!(names[..4], [(0, 0, 5), (1, 2, 12), (2, 4, 6), (4, 2, 7)]);
        let marked = |mark: &Mark| (text.marked(mark), mark.kind);
        let types = ("GameObject".to_owned(), MarkKind::Type);
        assert_eq!(text.marks.iter().filter(|mark| mark.kind != MarkKind::Name).map(marked).collect::<Vec<_>>(), [types.clone(), ("Upper".to_owned(), MarkKind::Enum), types]);
        let upper = details(8).unwrap();
        assert_eq!((upper.type_name.as_deref(), upper.value.as_deref(), upper.number.as_deref()), (Some("app.Level"), Some("Upper"), Some("7")));
        assert_eq!(details(9).unwrap(), Details { type_name: Some("app.Level".into()), value: Some("8".into()), ..Details::default() });
        assert_eq!(details(4).unwrap().type_name.as_deref(), Some("app.Shape"));
        assert_eq!((details(11), details(99)), (None, None));
    }

    #[test]
    fn a_prefab_is_written_as_standard_json() {
        let mut out = Vec::new();
        write_json(&prefab(), &mut out).unwrap();
        let expected = serde_json::json!([{
            "$kind": "GameObject",
            "name": "House",
            "object": {"$type": "via.GameObject", "v0": "House"},
            "components": [{
                "$type": "app.Shape",
                "Weight": 0.1,
                "Center": [1e-7, -2.0, 3.5],
                "Levels": [{"name": "Upper", "value": 7}, 8, 9],
            }],
            "children": [{"$kind": "GameObject", "name": "Door", "object": {"$type": "via.GameObject", "v0": "Door"}}],
        }]);
        let text = String::from_utf8(out).unwrap();
        // As numbers compare: -2 is written for -2.0.
        let floats = text.replace("-2,", "-2.0,");
        assert_eq!(serde_json::from_str::<serde_json::Value>(&floats).unwrap(), expected, "{text}");
    }
}
