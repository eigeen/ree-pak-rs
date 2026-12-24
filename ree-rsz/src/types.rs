//! What the fields of each type are, from the dumps [REasy](https://github.com/seifhassine/REasy) keeps for each game
//! (`resources/data/dumps/rsz*.json`, MIT). Files hold objects without their layout: nothing in them reads without this.
use std::{borrow::Cow, collections::HashMap, fmt};

use crate::enums::{Enum, read_members};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};

/// The types of one game.
pub struct Types {
    types: Vec<Type>,
    by_id: HashMap<u32, u32>,
    enums: Vec<Enum>,
}

pub(crate) struct Type {
    pub name: Box<str>,
    /// Changes with the layout: an object with another was written by another version of the game.
    pub crc: u32,
    pub fields: Box<[Field]>,
}

pub(crate) struct Field {
    pub name: Box<str>,
    pub kind: Kind,
    pub size: usize,
    pub align: usize,
    pub array: bool,
    /// Which enum its numbers are of.
    pub enumeration: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Bool,
    Signed,
    Unsigned,
    Float,
    /// UTF-16 with its length before it.
    Text,
    /// The same in bytes.
    Ascii,
    Guid,
    /// The GUID of a game object.
    GameObject,
    Color,
    /// The index of another object.
    Object,
    /// The fields of a type in place, by its index in the list.
    Struct(u32),
    /// Numbers of one kind, those at these places among them.
    Numbers(Scalar, &'static [u8]),
    /// Bytes nothing more is known about.
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Scalar {
    F32,
    F64,
    I32,
    U32,
    /// Fixed point, 16 bits after it.
    Fixed,
}

const ALL: [u8; 20] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19];

impl Types {
    /// Reads a dump.
    pub fn read(json: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(json)
    }

    /// Reads what the values of enums are called, for [`Objects::enum_name`](crate::Objects::enum_name).
    pub fn read_enums(&mut self, json: &[u8]) -> Result<(), serde_json::Error> {
        read_members(json, &mut self.enums)
    }

    pub(crate) fn index(&self, id: u32) -> Option<u32> {
        self.by_id.get(&id).copied()
    }

    pub(crate) fn get(&self, index: u32) -> &Type {
        &self.types[index as usize]
    }

    pub(crate) fn len(&self) -> usize {
        self.types.len()
    }

    /// The numbers files know types by, with their indices.
    pub(crate) fn ids(&self) -> impl Iterator<Item = (u32, u32)> {
        self.by_id.iter().map(|(&id, &index)| (id, index))
    }

    pub(crate) fn enums(&self) -> &[Enum] {
        &self.enums
    }

    pub(crate) fn enumeration(&self, index: u32) -> &Enum {
        &self.enums[index as usize]
    }
}

#[derive(Deserialize)]
struct RawType<'a> {
    #[serde(borrow, default)]
    name: Cow<'a, str>,
    #[serde(borrow, default)]
    crc: Cow<'a, str>,
    #[serde(borrow, default)]
    fields: Vec<RawField<'a>>,
}

#[derive(Deserialize)]
struct RawField<'a> {
    #[serde(borrow, default)]
    name: Cow<'a, str>,
    #[serde(borrow, rename = "type")]
    kind: Cow<'a, str>,
    #[serde(borrow, default)]
    original_type: Cow<'a, str>,
    size: usize,
    align: usize,
    array: bool,
}

impl<'de> Deserialize<'de> for Types {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Dump;
        impl<'de> Visitor<'de> for Dump {
            type Value = Types;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("types by their hexadecimal number")
            }

            // One type at a time: the text is far larger than what is kept of it.
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Types, A::Error> {
                let mut types = Vec::new();
                let mut by_id = HashMap::new();
                let mut by_name = HashMap::new();
                let mut structs = Vec::new();
                let mut enums = Vec::new();
                let mut enums_by_name = HashMap::new();
                while let Some(key) = map.next_key::<Cow<str>>()? {
                    let Ok(id) = u32::from_str_radix(&key, 16) else {
                        map.next_value::<IgnoredAny>()?;
                        continue;
                    };
                    let raw: RawType = map.next_value()?;
                    let index = types.len() as u32;
                    let fields = raw.fields.into_iter().enumerate().map(|(at, field)| {
                        let kind = field.kind.trim();
                        let (original, kind) = (field.original_type, Kind::of(kind));
                        if field.kind.trim() == "Struct" {
                            structs.push((index, at, original.clone().into_owned()));
                        }
                        // A number declared as something else than one is of an enum.
                        let is_enum = matches!(kind, Kind::Signed | Kind::Unsigned) && !original.is_empty() && !original.starts_with("System.");
                        let enumeration = is_enum.then(|| {
                            *enums_by_name.entry(original.into_owned()).or_insert_with_key(|name| {
                                enums.push(Enum::new(name, field.size));
                                enums.len() as u32 - 1
                            })
                        });
                        Field {
                            name: readable(&field.name).into(),
                            kind,
                            size: field.size,
                            align: field.align.max(1),
                            array: field.array,
                            enumeration,
                        }
                    });
                    types.push(Type {
                        name: raw.name.as_ref().into(),
                        crc: u32::from_str_radix(&raw.crc, 16).unwrap_or(0),
                        fields: fields.collect(),
                    });
                    by_id.insert(id, index);
                    by_name.entry(raw.name.into_owned()).or_insert(index);
                }
                for (index, field, name) in structs {
                    if let Some(&target) = by_name.get(&name) {
                        types[index as usize].fields[field].kind = Kind::Struct(target);
                    }
                }
                Ok(Types { types, by_id, enums })
            }
        }
        deserializer.deserialize_map(Dump)
    }
}

/// `Name` of `<Name>k__BackingField`, as the compiler calls what is behind a property.
fn readable(name: &str) -> &str {
    name.strip_prefix('<').and_then(|name| name.strip_suffix(">k__BackingField")).unwrap_or(name)
}

impl Kind {
    fn of(name: &str) -> Self {
        use Scalar::*;
        let numbers = |scalar, count: usize| Self::Numbers(scalar, &ALL[..count]);
        match name {
            "Bool" => Self::Bool,
            "S8" | "S16" | "S32" | "S64" | "Enum" => Self::Signed,
            "U8" | "U16" | "U32" | "U64" | "C8" | "C16" => Self::Unsigned,
            "F16" | "F32" | "F64" => Self::Float,
            "String" | "Resource" => Self::Text,
            "RuntimeType" => Self::Ascii,
            "Guid" => Self::Guid,
            "GameObjectRef" | "Uri" => Self::GameObject,
            "Color" => Self::Color,
            "Object" | "UserData" => Self::Object,
            "Vec2" | "Float2" | "Point" | "Size" | "Range" => numbers(F32, 2),
            "Vec3" | "Float3" => numbers(F32, 3),
            "Vec4" | "Float4" | "Quaternion" | "Rect" | "Sphere" | "Plane" | "KeyFrame" => numbers(F32, 4),
            "Mat4" => numbers(F32, 16),
            "OBB" => numbers(F32, 20),
            // Points are padded to four numbers.
            "AABB" => Self::Numbers(F32, &[0, 1, 2, 4, 5, 6]),
            "Capsule" => Self::Numbers(F32, &[0, 1, 2, 4, 5, 6, 8]),
            "Position" => numbers(F64, 3),
            "Int2" | "RangeI" => numbers(I32, 2),
            "Int3" => numbers(I32, 3),
            "Int4" => numbers(I32, 4),
            "Uint2" => numbers(U32, 2),
            "Uint3" => numbers(U32, 3),
            "Uint4" => numbers(U32, 4),
            "Sfix" => numbers(Fixed, 1),
            "Sfix2" => numbers(Fixed, 2),
            "Sfix3" => numbers(Fixed, 3),
            "Sfix4" => numbers(Fixed, 4),
            _ => Self::Raw,
        }
    }
}
