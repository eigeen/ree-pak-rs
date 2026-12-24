//! What a file holds, as its reader walks through it.
use std::{borrow::Cow, fmt, ops::Range};

use crate::enums::Enum;
use crate::objects::{Body, Instance, MAX_DEPTH, NodeData, Objects, Stored};

/// An object of a file: a component, user data, or a part of one.
#[derive(Clone, Copy)]
pub struct Object<'a> {
    pub(crate) file: &'a Objects,
    pub(crate) index: u32,
}

/// What a file has of an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State<'a> {
    /// It stands for none.
    Null,
    Read,
    /// It is user data in the file at this path.
    File(&'a str),
    /// It is user data kept in this file; its fields are those of that.
    Embedded,
    /// It could not be read, or one before it, so where it starts is unknown.
    Unread,
}

impl<'a> Object<'a> {
    /// Its number, by which [`Objects::object`] gives it again.
    pub fn index(self) -> u32 {
        self.index
    }

    /// `None` when the types have none with its number.
    pub fn type_name(self) -> Option<&'a str> {
        self.instance().kind.map(|kind| &*self.file.types.get(kind).name)
    }

    pub fn state(self) -> State<'a> {
        match &self.instance().body {
            Body::Null => State::Null,
            Body::Fields(_) => State::Read,
            Body::File(path) => State::File(path),
            Body::Embedded(_) => State::Embedded,
            Body::Unread => State::Unread,
        }
    }

    /// Whether it was written with another layout than its type has: its fields can be wrong.
    pub fn is_changed(self) -> bool {
        self.instance().changed
    }

    /// `None` unless it was read.
    pub fn fields(self) -> Option<Fields<'a>> {
        let mut instance = self.instance();
        for _ in 0..=MAX_DEPTH {
            match &instance.body {
                &Body::Embedded(Some(index)) => instance = &self.file.instances[index as usize],
                Body::Fields(range) => return Some(Fields { file: self.file, kind: instance.kind?, range: (range.start, range.end) }),
                _ => break,
            }
        }
        None
    }

    /// The value of the field with this name.
    pub fn get(self, name: &str) -> Option<Value<'a>> {
        self.fields()?.get(name)
    }

    fn instance(self) -> &'a Instance {
        &self.file.instances[self.index as usize]
    }
}

/// The fields of an object, or of a structure in one.
#[derive(Clone, Copy)]
pub struct Fields<'a> {
    file: &'a Objects,
    kind: u32,
    range: (u32, u32),
}

impl<'a> Fields<'a> {
    pub fn type_name(self) -> &'a str {
        &self.file.types.get(self.kind).name
    }

    /// Names and values, in the order of the type.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = (&'a str, Value<'a>)> + ExactSizeIterator {
        let fields = &self.file.types.get(self.kind).fields;
        fields.iter().zip(self.indices()).map(move |(field, index)| (&*field.name, self.file.value(index)))
    }

    pub fn get(self, name: &str) -> Option<Value<'a>> {
        self.iter().find(|(field, _)| *field == name).map(|(_, value)| value)
    }

    /// The numbers of the values, by which [`Objects::value`] gives them again.
    pub fn indices(self) -> Range<u32> {
        self.range.0..self.range.1
    }
}

/// The elements of a field that is a list.
#[derive(Clone, Copy)]
pub struct Array<'a> {
    file: &'a Objects,
    range: (u32, u32),
}

impl<'a> Array<'a> {
    pub fn iter(self) -> impl DoubleEndedIterator<Item = Value<'a>> + ExactSizeIterator {
        self.indices().map(move |index| self.file.value(index))
    }

    pub fn get(self, at: usize) -> Option<Value<'a>> {
        self.indices().nth(at).map(|index| self.file.value(index))
    }

    pub fn len(self) -> usize {
        self.indices().len()
    }

    pub fn is_empty(self) -> bool {
        self.indices().is_empty()
    }

    /// The numbers of the elements, by which [`Objects::value`] gives them again.
    pub fn indices(self) -> Range<u32> {
        self.range.0..self.range.1
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Value<'a> {
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    /// Also of 16 bits in the file.
    Float(f32),
    Double(f64),
    /// Text, or the path of a file.
    Text(&'a str),
    Guid(Guid),
    /// The game object with this GUID: see [`Objects::game_object`].
    GameObject(Guid),
    /// Red, green, blue and alpha.
    Color([u8; 4]),
    /// The parts of a vector, a matrix or a shape, without padding.
    Floats(&'a [f32]),
    /// The same of other kinds of numbers.
    Numbers(&'a [f64]),
    /// What nothing more is known about.
    Bytes(&'a [u8]),
    Object(Object<'a>),
    Struct(Fields<'a>),
    Array(Array<'a>),
}

impl<'a> Value<'a> {
    pub fn as_bool(self) -> Option<bool> {
        if let Self::Bool(value) = self { Some(value) } else { None }
    }

    /// A whole number.
    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::Signed(value) => Some(value),
            Self::Unsigned(value) => value.try_into().ok(),
            _ => None,
        }
    }

    /// A number with a fraction.
    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(value.into()),
            Self::Double(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_str(self) -> Option<&'a str> {
        if let Self::Text(text) = self { Some(text) } else { None }
    }

    pub fn as_object(self) -> Option<Object<'a>> {
        if let Self::Object(object) = self { Some(object) } else { None }
    }

    pub fn as_struct(self) -> Option<Fields<'a>> {
        if let Self::Struct(fields) = self { Some(fields) } else { None }
    }

    pub fn as_array(self) -> Option<Array<'a>> {
        if let Self::Array(array) = self { Some(array) } else { None }
    }
}

/// A folder of a scene, or a game object.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    pub(crate) file: &'a Objects,
    pub(crate) index: u32,
}

impl<'a> Node<'a> {
    /// Its number, by which [`Objects::node`] gives it again.
    pub fn index(self) -> u32 {
        self.index
    }

    pub fn is_folder(self) -> bool {
        self.data().is_folder
    }

    /// `None` when its object was not read.
    pub fn name(self) -> Option<&'a str> {
        // The first field of both kinds.
        self.object().fields()?.iter().next()?.1.as_str()
    }

    /// What it is itself: a `via.Folder` or a `via.GameObject`.
    pub fn object(self) -> Object<'a> {
        Object { file: self.file, index: self.data().instance }
    }

    pub fn components(self) -> impl DoubleEndedIterator<Item = Object<'a>> + ExactSizeIterator {
        self.data().components.iter().map(move |&index| Object { file: self.file, index })
    }

    /// The folders and game objects under it.
    pub fn children(self) -> impl DoubleEndedIterator<Item = Node<'a>> + ExactSizeIterator {
        self.data().children.iter().map(move |&index| Node { file: self.file, index })
    }

    /// The path of the prefab it was made from.
    pub fn prefab(self) -> Option<&'a str> {
        self.data().prefab.as_deref()
    }

    /// Only game objects of scenes have one.
    pub fn guid(self) -> Option<Guid> {
        self.data().guid
    }

    fn data(self) -> &'a NodeData {
        &self.file.nodes[self.index as usize]
    }
}

/// Shows as Windows writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Guid(pub [u8; 16]);

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let [a, b, c, d, e, g, h, i, rest @ ..] = self.0;
        write!(f, "{:08x}-{:04x}-{:04x}-", u32::from_le_bytes([a, b, c, d]), u16::from_le_bytes([e, g]), u16::from_le_bytes([h, i]))?;
        write!(f, "{:02x}{:02x}-", rest[0], rest[1])?;
        rest[2..].iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl Guid {
    /// Reads what it shows as.
    pub fn parse(text: &str) -> Option<Self> {
        let digits: Vec<u8> = text.bytes().filter(|&byte| byte != b'-').collect();
        let (pairs, []) = digits.as_chunks::<2>() else { return None };
        let bytes = pairs.iter().map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect::<Option<Vec<_>>>()?;
        let mut bytes: [u8; 16] = bytes.try_into().ok()?;
        bytes[..4].reverse();
        bytes[4..6].reverse();
        bytes[6..8].reverse();
        Some(Self(bytes))
    }
}

/// Without its fields: objects can name one another in a circle.
impl fmt::Debug for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Object({}, {:?}, {:?})", self.index, self.type_name(), self.state())
    }
}

impl fmt::Debug for Fields<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl fmt::Debug for Array<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Node({}, {:?})", self.index, self.name())
    }
}

impl Objects {
    /// The objects the file starts from: what user data is, or the objects of a scene's folders, game objects and
    /// components.
    pub fn roots(&self) -> impl DoubleEndedIterator<Item = Object<'_>> + ExactSizeIterator {
        self.table.iter().map(|&index| Object { file: self, index })
    }

    /// The folders and game objects of a scene or a prefab that are under no other.
    pub fn nodes(&self) -> impl DoubleEndedIterator<Item = Node<'_>> + ExactSizeIterator {
        self.tops.iter().map(|&index| Node { file: self, index })
    }

    /// Every folder and game object, the ones under others too.
    pub fn all_nodes(&self) -> impl DoubleEndedIterator<Item = Node<'_>> + ExactSizeIterator {
        (0..self.nodes.len() as u32).map(|index| Node { file: self, index })
    }

    /// Every object, the ones in others too.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Object<'_>> + ExactSizeIterator {
        (0..self.instances.len() as u32).map(|index| Object { file: self, index })
    }

    /// The object a [`Value::GameObject`] means, when it is in this file.
    pub fn game_object(&self, guid: Guid) -> Option<Node<'_>> {
        let index = self.nodes.iter().position(|node| node.guid == Some(guid))?;
        Some(Node { file: self, index: index as u32 })
    }

    /// The object with a number from [`Object::index`]. Panics when there is none with it.
    pub fn object(&self, index: u32) -> Object<'_> {
        assert!((index as usize) < self.instances.len(), "no object {index}");
        Object { file: self, index }
    }

    /// The node with a number from [`Node::index`]. Panics when there is none with it.
    pub fn node(&self, index: u32) -> Node<'_> {
        assert!((index as usize) < self.nodes.len(), "no node {index}");
        Node { file: self, index }
    }

    /// The value with a number from [`Fields::indices`] or [`Array::indices`]. Panics when there is none with it.
    pub fn value(&self, index: u32) -> Value<'_> {
        match &self.values[index as usize] {
            &Stored::Bool(value) => Value::Bool(value),
            &Stored::Signed(value, _) => Value::Signed(value),
            &Stored::Unsigned(value, _) => Value::Unsigned(value),
            &Stored::Float(value) => Value::Float(value),
            &Stored::Double(value) => Value::Double(value),
            Stored::Text(text) => Value::Text(text),
            &Stored::Guid(guid) => Value::Guid(guid),
            &Stored::GameObject(guid) => Value::GameObject(guid),
            &Stored::Color(color) => Value::Color(color),
            Stored::Floats(floats) => Value::Floats(floats),
            Stored::Numbers(numbers) => Value::Numbers(numbers),
            Stored::Bytes(bytes) => Value::Bytes(bytes),
            &Stored::Object(index) => Value::Object(Object { file: self, index }),
            Stored::Struct(kind, range) => Value::Struct(Fields { file: self, kind: *kind, range: (range.start, range.end) }),
            Stored::Array(range) => Value::Array(Array { file: self, range: (range.start, range.end) }),
        }
    }

    /// The name of the enum the value with this number is of.
    pub fn enum_type(&self, index: u32) -> Option<&str> {
        Some(&self.enumeration(index)?.0.name)
    }

    /// What the value with this number is called in its enum, flags as `A | B`. Takes [`Types::read_enums`](crate::Types::read_enums).
    pub fn enum_name(&self, index: u32) -> Option<Cow<'_, str>> {
        let (of, value) = self.enumeration(index)?;
        of.name_of(value)
    }

    fn enumeration(&self, index: u32) -> Option<(&Enum, u64)> {
        let value = match self.values[index as usize] {
            Stored::Signed(value, _) => value as u64,
            Stored::Unsigned(value, _) => value,
            _ => return None,
        };
        Some((self.types.enumeration(self.enum_index(index)?), value))
    }

    /// Which of the types' enums the value with this number is of.
    pub(crate) fn enum_index(&self, index: u32) -> Option<u32> {
        if let Stored::Signed(_, of) | Stored::Unsigned(_, of) = self.values[index as usize] { of } else { None }
    }

    /// How many objects there are.
    pub fn len(&self) -> usize {
        self.instances.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    /// The bytes after the last object. None are left when every object was read as it was written.
    pub fn left(&self) -> usize {
        self.left
    }
}
