//! Objects as standard JSON, for other programs to read: every value with its type's own meaning, nothing in comments.
//!
//! An object names its type in `$type`. One that several others name has an `$id` where it is written, and is
//! `{"$ref": id}` elsewhere. A number with a name is `{"name": …, "value": …}`. What could not be read has `$unread`,
//! and what was written with another layout than its type now has, by which its values can be wrong, `$changed`. A field
//! named as one before it in its object is `name#2`.
use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
};

use ree_rsz::{Array, Fields, Node, Object, Objects, State, Value};

use super::{MAX_DEPTH, TOO_DEEP, hex, number, widen};

/// Writes `objects`: the one of user data, or the list of a scene's or a prefab's folders and game objects.
pub fn write_json(objects: &Objects, out: &mut impl Write) -> io::Result<()> {
    let mut writer = Writer { objects, shared: shared(objects), written: HashSet::new(), out, depth: 0 };
    let nodes: Vec<_> = objects.nodes().collect();
    let roots: Vec<_> = objects.roots().collect();
    match (&*nodes, &*roots) {
        ([], [root]) => writer.object(*root)?,
        ([], roots) => writer.list(roots.iter().copied(), Writer::object)?,
        (nodes, _) => writer.list(nodes.iter().copied(), Writer::node)?,
    }
    writeln!(writer.out)
}

/// The objects named more than once. Those that lead back to themselves are among them.
fn shared(objects: &Objects) -> HashSet<u32> {
    let mut named: HashMap<u32, u32> = HashMap::new();
    let mut name = |value: Value| {
        if let Value::Object(object) = value {
            *named.entry(object.index()).or_default() += 1;
        }
    };
    for (_, value) in objects.iter().filter_map(Object::fields).flat_map(Fields::iter) {
        parts(value, &mut name);
    }
    if objects.nodes().len() == 0 {
        objects.roots().for_each(|root| name(Value::Object(root)));
    }
    let mut nodes: Vec<_> = objects.nodes().collect();
    while let Some(node) = nodes.pop() {
        [node.object()].into_iter().chain(node.components()).for_each(|object| name(Value::Object(object)));
        nodes.extend(node.children());
    }
    named.into_iter().filter(|&(_, count)| count > 1).map(|(index, _)| index).collect()
}

/// Calls `each` with `value`, or with what an array or a struct is made of.
fn parts<'a>(value: Value<'a>, each: &mut impl FnMut(Value<'a>)) {
    match value {
        Value::Array(array) => array.iter().for_each(|value| parts(value, each)),
        Value::Struct(fields) => fields.iter().for_each(|(_, value)| parts(value, each)),
        value => each(value),
    }
}

struct Writer<'a, W> {
    objects: &'a Objects,
    shared: HashSet<u32>,
    written: HashSet<u32>,
    out: W,
    depth: usize,
}

impl<'a, W: Write> Writer<'a, W> {
    fn line(&mut self) -> io::Result<()> {
        write!(self.out, "\n{:1$}", "", self.depth * 2)
    }

    fn text(&mut self, text: &str) -> io::Result<()> {
        Ok(serde_json::to_writer(&mut self.out, text)?)
    }

    /// The members `content` writes, each through `key`.
    fn members(&mut self, content: impl FnOnce(&mut Self, &mut bool) -> io::Result<()>) -> io::Result<()> {
        if self.depth >= MAX_DEPTH {
            return Err(io::Error::other(TOO_DEEP));
        }
        write!(self.out, "{{")?;
        self.depth += 1;
        let mut has_any = false;
        content(self, &mut has_any)?;
        self.depth -= 1;
        if has_any {
            self.line()?;
        }
        write!(self.out, "}}")
    }

    fn key(&mut self, has_any: &mut bool, key: &str) -> io::Result<()> {
        if std::mem::replace(has_any, true) {
            write!(self.out, ",")?;
        }
        self.line()?;
        self.text(key)?;
        write!(self.out, ": ")
    }

    fn list<T>(&mut self, items: impl ExactSizeIterator<Item = T>, each: impl Fn(&mut Self, T) -> io::Result<()>) -> io::Result<()> {
        if items.len() == 0 {
            return write!(self.out, "[]");
        }
        write!(self.out, "[")?;
        self.depth += 1;
        for (index, item) in items.enumerate() {
            if index > 0 {
                write!(self.out, ",")?;
            }
            self.line()?;
            each(self, item)?;
        }
        self.depth -= 1;
        self.line()?;
        write!(self.out, "]")
    }

    fn node(&mut self, node: Node<'a>) -> io::Result<()> {
        self.members(|writer, any| {
            writer.key(any, "$kind")?;
            writer.text(if node.is_folder() { "Folder" } else { "GameObject" })?;
            let texts = [("name", node.name().map(str::to_owned)), ("guid", node.guid().map(|guid| guid.to_string())), ("prefab", node.prefab().map(str::to_owned))];
            for (key, text) in texts {
                if let Some(text) = text {
                    writer.key(any, key)?;
                    writer.text(&text)?;
                }
            }
            writer.key(any, "object")?;
            writer.object(node.object())?;
            if node.components().len() > 0 {
                writer.key(any, "components")?;
                writer.list(node.components(), Self::object)?;
            }
            if node.children().len() > 0 {
                writer.key(any, "children")?;
                writer.list(node.children(), Self::node)?;
            }
            Ok(())
        })
    }

    fn object(&mut self, object: Object<'a>) -> io::Result<()> {
        match object.state() {
            State::Null => return write!(self.out, "null"),
            State::File(path) => return self.text(path),
            State::Unread | State::Read | State::Embedded => {}
        }
        let id = Some(object.index()).filter(|index| self.shared.contains(index));
        if let Some(id) = id
            && !self.written.insert(id)
        {
            return write!(self.out, "{{\"$ref\": {id}}}");
        }
        self.members(|writer, any| {
            if let Some(name) = object.type_name() {
                writer.key(any, "$type")?;
                writer.text(name)?;
            }
            if let Some(id) = id {
                writer.key(any, "$id")?;
                write!(writer.out, "{id}")?;
            }
            for (key, is_so) in [("$unread", object.state() == State::Unread), ("$changed", object.is_changed())] {
                if is_so {
                    writer.key(any, key)?;
                    write!(writer.out, "true")?;
                }
            }
            object.fields().map_or(Ok(()), |fields| writer.fields(any, fields))
        })
    }

    fn fields(&mut self, any: &mut bool, fields: Fields<'a>) -> io::Result<()> {
        for (at, ((name, value), index)) in fields.iter().zip(fields.indices()).enumerate() {
            // Some types have several fields of one name, of which a reader would keep the last.
            match fields.iter().take(at).filter(|(other, _)| *other == name).count() {
                0 => self.key(any, name)?,
                before => self.key(any, &format!("{name}#{}", before + 1))?,
            }
            self.value(index, value)?;
        }
        Ok(())
    }

    fn value(&mut self, index: u32, value: Value<'a>) -> io::Result<()> {
        match value {
            Value::Object(object) => self.object(object),
            Value::Struct(fields) => self.members(|writer, any| writer.fields(any, fields)),
            Value::Array(array) => self.array(array),
            Value::Bool(value) => write!(self.out, "{value}"),
            Value::Signed(value) => self.integer(index, value),
            Value::Unsigned(value) => self.integer(index, value),
            Value::Float(value) => self.float(widen(value)),
            Value::Double(value) => self.float(value),
            Value::Text(text) => self.text(text),
            Value::Guid(guid) | Value::GameObject(guid) => self.text(&guid.to_string()),
            Value::Color(color) => write!(self.out, "\"#{}\"", hex(&color)),
            Value::Bytes(bytes) => write!(self.out, "\"{}\"", hex(bytes)),
            Value::Floats(floats) => self.numbers(floats.iter().map(|&value| widen(value))),
            Value::Numbers(numbers) => self.numbers(numbers.iter().copied()),
        }
    }

    fn integer(&mut self, index: u32, value: impl std::fmt::Display) -> io::Result<()> {
        let Some(name) = self.objects.enum_name(index) else { return write!(self.out, "{value}") };
        write!(self.out, "{{\"name\": ")?;
        self.text(&name)?;
        write!(self.out, ", \"value\": {value}}}")
    }

    /// JSON has no infinities, and nothing for what is not a number: they are text.
    fn float(&mut self, value: f64) -> io::Result<()> {
        if value.is_finite() { write!(self.out, "{}", number(value)) } else { write!(self.out, "\"{value}\"") }
    }

    /// The parts of one value, on one line.
    fn numbers(&mut self, numbers: impl Iterator<Item = f64>) -> io::Result<()> {
        write!(self.out, "[")?;
        for (index, number) in numbers.enumerate() {
            if index > 0 {
                write!(self.out, ", ")?;
            }
            self.float(number)?;
        }
        write!(self.out, "]")
    }

    fn array(&mut self, array: Array<'a>) -> io::Result<()> {
        let objects = self.objects;
        self.list(array.indices(), |writer, index| writer.value(index, objects.value(index)))
    }
}
