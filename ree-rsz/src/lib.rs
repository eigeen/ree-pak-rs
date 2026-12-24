//! Reads the objects of RE Engine scenes, prefabs and user data (`.scn`, `.pfb`, `.user`), whose fields a game's
//! [`Types`] tell apart.
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::sync::Arc;
//! use ree_rsz::{Objects, Types};
//!
//! let types = Arc::new(Types::read(&std::fs::read("rszdd2.json")?)?);
//! let objects = Objects::read(&std::fs::read("ItemData.user.3")?, 3, types)?;
//! for root in objects.roots() {
//!     println!("{:?} has {:?}", root.type_name(), root.get("_Params"));
//! }
//! # Ok(())
//! # }
//! ```
//!
//! The layouts follow RE-Engine-Lib (https://github.com/kagenocookie/RE-Engine-Lib, MIT) and REasy
//! (https://github.com/seifhassine/REasy, MIT).
mod enums;
mod names;
mod objects;
mod reader;
#[cfg(test)]
mod tests;
mod types;
mod view;

pub use names::Names;
pub use objects::{Objects, holds_objects};
pub use reader::Error;
pub use types::Types;
pub use view::{Array, Fields, Guid, Node, Object, State, Value};
