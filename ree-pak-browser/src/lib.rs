//! Read-only browsing of RE Engine pak sets.
//!
//! [`discover`] turns the paths a user opens (a game directory, pak files) into an ordered pak list,
//! [`Archive::open`] merges those paks into one directory tree where later patches win, and
//! [`Archive::query`] gives sorted rows for a folder, pak or search, [`Selection`] the rows picked in it,
//! and [`Archive::export`] writes files out, streaming each one.

mod archive;
pub mod contents;
mod discover;
mod export;
pub mod file_lists;
mod inspect;
pub mod links;
pub mod model;
pub mod objects;
mod query;
pub mod output;
pub mod repack;
mod selection;
pub mod search;
pub mod sound;
mod streaming;
mod texture;
mod tree;

pub use archive::{Archive, ArchiveError, FileInfo, LoadedPak};
pub use discover::{DiscoverError, discover};
pub use export::{ExportConflict, ExportFailure, ExportFormat, ExportLayout, ExportOptions, ExportProgress, ExportReport};
pub use inspect::{Compression, Details, FileDetails, FolderDetails, Location, Override, PakSummary, Preview};
pub use query::{FolderChains, KindCount, MatchedFolders, PakCount, Query, QueryFilter, QueryResult, QuerySource, SearchSpec, TextMatch};
pub use selection::Selection;
#[cfg(feature = "encode")]
pub use texture::ReplacedTexture;
pub use texture::{Texture, TextureError};
pub use tree::{NodeId, SortKey, file_kind};

#[cfg(test)]
mod smoke;
