use std::sync::Arc;

use crate::{
    objects::{RSZ_MAGIC, SCENE_MAGIC, USER_MAGIC},
    *,
};

const TYPES: &str = r#"{
  "0": {"fields": []},
  "10": {"name": "via.GameObject", "crc": "a", "fields": [
    {"name": "v0", "type": "String", "original_type": "", "size": 4, "align": 4, "array": false}]},
  "20": {"name": "app.Shape", "crc": "b", "fields": [
    {"name": "<Flag>k__BackingField", "type": "Bool", "original_type": "", "size": 1, "align": 1, "array": false},
    {"name": "Center", "type": "Vec3", "original_type": "", "size": 16, "align": 16, "array": false},
    {"name": "Levels", "type": "S16", "original_type": "", "size": 2, "align": 2, "array": true},
    {"name": "Next", "type": "Object", "original_type": "app.Shape", "size": 4, "align": 4, "array": false},
    {"name": "Spans", "type": "Struct", "original_type": "app.Span", "size": 1, "align": 1, "array": true}]},
  "30": {"name": "app.Span", "crc": "c", "fields": [
    {"name": "Mesh", "type": "Resource", "original_type": "", "size": 4, "align": 4, "array": false},
    {"name": "Weight", "type": "F32", "original_type": "", "size": 4, "align": 4, "array": false}]},
  "50": {"name": "app.Actor", "crc": "e", "fields": [
    {"name": "Kind", "type": "S32", "original_type": "app.Kind", "size": 4, "align": 4, "array": false},
    {"name": "Marks", "type": "U16", "original_type": "app.Marks", "size": 2, "align": 2, "array": true},
    {"name": "Count", "type": "S32", "original_type": "System.Int32", "size": 4, "align": 4, "array": false}]},
  "40": {"name": "app.Settings", "crc": "d", "fields": []}
}"#;

/// What a file has from some place on, by how far past a multiple of 16 that is.
#[derive(Default)]
struct Bytes(Vec<u8>, usize);

impl Bytes {
    fn at(past: usize) -> Self {
        Self(Vec::new(), past)
    }
    fn u32(mut self, values: &[u32]) -> Self {
        self.0.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        self
    }
    fn u64(mut self, values: &[u64]) -> Self {
        self.0.extend(values.iter().flat_map(|value| value.to_le_bytes()));
        self
    }
    fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend(bytes);
        self
    }
    fn align(mut self, size: usize) -> Self {
        self.0.resize((self.0.len() + self.1).next_multiple_of(size) - self.1, 0);
        self
    }
    fn units(self, text: &str) -> Self {
        text.encode_utf16().chain([0]).fold(self, |bytes, unit| bytes.raw(&unit.to_le_bytes()))
    }
    fn text(self, text: &str) -> Self {
        self.align(4).u32(&[text.len() as u32 + 1]).units(text)
    }
}

/// Blocks start at any even byte, their fields aligned in the file all the same.
const PAST: usize = 6;

fn user(block: Vec<u8>) -> Vec<u8> {
    let start = 48 + PAST;
    Bytes::default().raw(USER_MAGIC).u32(&[0; 3]).u64(&[0, 0, start as u64]).align(48).raw(&[0; PAST]).raw(&block).0
}

/// A block of objects: its table, each one's type and layout, user data by instance and what stands for it, the fields.
fn block(version: u32, table: &[u32], instances: &[[u32; 2]], user_data: Option<(u32, Bytes)>, data: Bytes) -> Vec<u8> {
    let start = 48 + table.len().next_multiple_of(4) * 4;
    let users = (start + instances.len() * 8).next_multiple_of(16);
    let entry = if version >= 16 { 16 } else { 24 };
    let count = user_data.iter().count() as u64;
    let payload = user_data.iter().fold(Bytes::default(), |bytes, (instance, payload)| {
        let at = (users + 32) as u64;
        let bytes = bytes.u32(&[*instance, 0x40]);
        if entry == 16 { bytes.u64(&[at]) } else { bytes.u32(&[0, payload.0.len() as u32]).u64(&[at]) }.align(32).raw(&payload.0)
    });
    let fields = (users + payload.0.len()).next_multiple_of(16);
    let head = Bytes::default()
        .u32(&[RSZ_MAGIC, version, table.len() as u32, instances.len() as u32])
        .u64(&[count, start as u64, fields as u64, users as u64])
        .u32(table);
    let head = head.align(16).u32(instances.as_flattened()).align(16).raw(&payload.0).align(16);
    head.raw(&data.0).0
}

fn read(data: &[u8], version: u32) -> Objects {
    Objects::read(data, version, Arc::new(Types::read(TYPES.as_bytes()).unwrap())).unwrap()
}

fn shape(bytes: Bytes, next: u32) -> Bytes {
    let center = [0.1f32, -2.0, 3.5, 0.0].map(f32::to_le_bytes);
    let bytes = bytes.raw(&[1]).align(16).raw(center.as_flattened());
    let bytes = bytes.u32(&[2]).raw(&(-5i16).to_le_bytes()).raw(&7i16.to_le_bytes()).u32(&[next, 1]);
    bytes.text("a/b.mesh").align(4).raw(&0.25f32.to_le_bytes())
}

#[test]
fn fields_are_read_where_their_types_put_them() {
    let data = shape(shape(Bytes::at(PAST), 2), 0);
    let file = Bytes::default().units("x/y.user");
    let objects = read(&user(block(16, &[3], &[[0, 0], [0x20, 0xb], [0x40, 0], [0x20, 0xbad]], Some((2, file)), data)), 2);
    let root = objects.roots().next().unwrap();
    assert_eq!((root.type_name(), root.is_changed(), root.state()), (Some("app.Shape"), true, State::Read));
    assert_eq!(root.get("Next").unwrap().as_object().unwrap().state(), State::Null);
    assert_eq!(objects.left(), 0);

    let first = objects.object(1);
    assert!(!first.is_changed());
    assert_eq!(first.get("Flag").unwrap().as_bool(), Some(true));
    assert!(matches!(first.get("Center"), Some(Value::Floats([0.1, -2.0, 3.5]))));
    let levels = first.get("Levels").unwrap().as_array().unwrap();
    assert_eq!(levels.iter().filter_map(Value::as_i64).collect::<Vec<_>>(), [-5, 7]);
    assert_eq!(first.get("Next").unwrap().as_object().unwrap().state(), State::File("x/y.user"));
    let span = first.get("Spans").unwrap().as_array().unwrap().get(0).unwrap().as_struct().unwrap();
    assert_eq!((span.type_name(), span.get("Mesh").unwrap().as_str()), ("app.Span", Some("a/b.mesh")));
    assert_eq!(span.get("Weight").unwrap().as_f64(), Some(0.25));
    assert!(span.get("Height").is_none());
}

#[test]
fn numbers_of_enums_have_the_names_of_their_members() {
    // Lists write the numbers of an enum with a sign or without.
    let enums = r#"{
      "app.Unused": [{"name": "A", "value": 0}],
      "app.Kind": [{"name": "Old", "value": 5}, {"name": "None", "value": 4294967295}, {"name": "New", "value": 5}],
      "app.Marks": {"flags": true, "values": [{"name": "Hot", "value": 1}, {"name": "Wet", "value": 2}, {"name": "Both", "value": 3}, {"name": "Top", "value": -32768}]}
    }"#;
    let mut types = Types::read(TYPES.as_bytes()).unwrap();
    types.read_enums(enums.as_bytes()).unwrap();
    let marks = [3u16, 0x8001, 5, 0].map(u16::to_le_bytes);
    let data = Bytes::at(PAST).align(4).u32(&[u32::MAX, 4]).raw(marks.as_flattened()).align(4).u32(&[5]);
    let data = data.u32(&[5, 0, 5]);
    let objects = Objects::read(&user(block(16, &[1], &[[0, 0], [0x50, 0xe], [0x50, 0xe]], None, data)), 2, Arc::new(types)).unwrap();
    let names = |object: u32| {
        let indices = objects.object(object).fields().unwrap().indices();
        indices.map(|index| (objects.enum_type(index), objects.enum_name(index).map(String::from))).collect::<Vec<_>>()
    };
    assert_eq!(names(1), [(Some("app.Kind"), Some("None".into())), (None, None), (None, None)]);
    assert_eq!(names(2)[0].1.as_deref(), Some("Old"));
    let marks = objects.object(1).get("Marks").unwrap().as_array().unwrap().indices();
    let marks: Vec<_> = marks.map(|index| objects.enum_name(index).map(String::from)).collect();
    // Of 5, 4 is no member; nothing is called 0.
    assert_eq!(marks, [Some("Both".into()), Some("Hot | Top".into()), None, None]);
}

#[test]
fn objects_after_one_of_an_unknown_type_are_unread_and_the_others_stay() {
    let data = shape(Bytes::at(PAST), 0);
    let objects = read(&user(block(16, &[3], &[[0, 0], [0x20, 0xb], [0x99, 1], [0x20, 0xb]], None, data)), 2);
    let states: Vec<_> = objects.iter().map(Object::state).collect();
    assert_eq!(states, [State::Null, State::Read, State::Unread, State::Unread]);
    assert!(objects.object(3).fields().is_none());
}

#[test]
fn user_data_inside_a_file_reads_in_place() {
    let inner = block(8, &[1], &[[0, 0], [0x20, 0xb]], None, shape(Bytes::at(PAST), 0));
    let objects = read(&user(block(8, &[1], &[[0, 0], [0x20, 0xb], [0x40, 0]], Some((2, Bytes(inner, 0))), shape(Bytes::at(PAST), 2))), 2);
    let next = objects.object(1).get("Next").unwrap().as_object().unwrap();
    assert_eq!(next.state(), State::Embedded);
    assert!(matches!(next.get("Center"), Some(Value::Floats([0.1, -2.0, 3.5]))));
}

#[test]
fn a_scene_has_its_objects_under_their_folders() {
    for version in [19, 20] {
        let name = |bytes: Bytes, name: &str| bytes.text(name);
        // A folder, a game object with a component in it, and another under that one.
        let data = name(shape(name(name(Bytes::default(), "Town"), "House"), 0), "Door");
        let block = block(16, &[1, 2, 3, 4], &[[0, 0], [0x10, 0xa], [0x10, 0xa], [0x20, 0xb], [0x10, 0xa]], None, data);
        let object = |bytes: Bytes, id: u32, parent: u32, components: u16, prefab: i16| {
            let bytes = bytes.raw(&[id as u8; 16]).u32(&[id, parent]).raw(&components.to_le_bytes());
            if version > 19 { bytes.raw(&[0; 2]).u32(&[prefab as u32]) } else { bytes.raw(&prefab.to_le_bytes()).u32(&[0]) }
        };
        let counts = if version > 19 { [1, 0] } else { [0, 1] };
        let head = Bytes::default().raw(SCENE_MAGIC).u32(&[2, 0, 1]).u32(&counts).u64(&[128, 0, 136, 0, 176]);
        let file = object(object(head, 1, 0, 1, 0), 3, 1, 0, -1).u32(&[0, u32::MAX, 144, 0]).units("p/house.pfb");
        assert!(file.0.len() <= 176);
        let mut file = file.0;
        file.resize(176, 0);
        let objects = read(&[file, block].concat(), version);

        let folder = objects.nodes().next().unwrap();
        assert_eq!((folder.is_folder(), folder.name(), folder.guid()), (true, Some("Town"), None));
        let house = folder.children().next().unwrap();
        assert_eq!((house.is_folder(), house.name(), house.prefab()), (false, Some("House"), Some("p/house.pfb")));
        assert_eq!(house.components().map(Object::type_name).collect::<Vec<_>>(), [Some("app.Shape")]);
        let door = house.children().next().unwrap();
        assert_eq!((door.name(), door.prefab(), door.components().len()), (Some("Door"), None, 0));
        assert_eq!(objects.game_object(Guid([3; 16])).unwrap().index(), door.index());
    }
}

#[test]
fn a_guid_is_read_as_it_shows() {
    let guid = Guid(std::array::from_fn(|index| index as u8));
    assert_eq!(guid.to_string(), "03020100-0504-0706-0809-0a0b0c0d0e0f");
    assert_eq!(Guid::parse(&guid.to_string()), Some(guid));
    assert_eq!(Guid::parse("03020100-0504"), None);
}
