# ree-rsz

Reads the objects (RSZ) of RE Engine scenes (`.scn`), prefabs (`.pfb`) and user data (`.user`).

```rust
use std::sync::Arc;
use ree_rsz::{Objects, Types};

let types = Arc::new(Types::read(&std::fs::read("rszdd2.json")?)?);
let objects = Objects::read(&std::fs::read("ItemData.user.3")?, 3, types)?;
for item in objects.roots().filter_map(|root| root.get("_Params")?.as_array()).flat_map(|items| items.iter()) {
    let item = item.as_object().unwrap();
    println!("{:?} costs {:?}", item.get("_Id"), item.get("_BuyPrice"));
}
```

A file does not say what the fields of its objects are. That comes from a dump of the game's types: this crate reads the
ones of [REasy](https://github.com/seifhassine/REasy/tree/master/resources/data/dumps), and brings none itself.

The names of enum members come from its lists of [enums](https://github.com/seifhassine/REasy/tree/master/resources/data/enums), by
`Types::read_enums`; `Objects::enum_name` then says what a number is called.

- An object written with another layout than its type has in the dump reads as changed: its fields can be wrong.
- An object that cannot be read leaves those after it unread, as nothing says where they start. The rest of the file stays.
- `Objects::left` tells how many bytes come after the last object. Files read as they were written leave none.

Tried on all files of Dragon's Dogma 2 and on the Monster Hunter Wilds beta. Formats before RSZ 16, with user data inside
the file, are only covered by tests on made up files. There is no writing.

## Credits

The layouts follow [RE-Engine-Lib](https://github.com/kagenocookie/RE-Engine-Lib) and
[REasy](https://github.com/seifhassine/REasy), both MIT.
