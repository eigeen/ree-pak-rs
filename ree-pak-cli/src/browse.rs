//! Commands on a whole game: its paks with their patches merged, as the game sees them.
mod game;
mod output;

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use clap::{Args, Subcommand, ValueEnum};
use color_eyre::eyre::{self, OptionExt};
use ree_pak_browser::{
    Details, ExportFormat, ExportLayout, ExportOptions, ExportProgress, NodeId, Query, QueryFilter, QuerySource, SearchSpec,
    SortKey, Texture,
    contents::Contents,
    objects::{doubts, write_json},
    search::{Ended, Scope, TextSearch, Words},
};
use image::RgbaImage;
use serde_json::{Value, json};

use game::{Game, GameArgs};
use output::{LANGUAGES, contents_json, language_name, pretty, size};

/// Bytes of a text file `read` prints.
const MAX_TEXT: u32 = 4 * 1024 * 1024;

#[derive(Debug, Subcommand)]
pub enum BrowseCommand {
    /// Download or update the name list and the object types of a game; other commands do so when they are missing
    Prepare(PrepareCommand),
    /// List a folder of the game
    Ls(LsCommand),
    /// Find files by path
    Find(FindCommand),
    /// Search the messages and the objects of all files
    Search(SearchCommand),
    /// Show where a file comes from, its size and the paks it overrides
    Info(InfoCommand),
    /// Print what a file holds as JSON: messages, materials, motions, objects, or the files it names
    Read(ReadCommand),
    /// Write files or folders to disk, as they are or converted
    Export(ExportCommand),
    /// Write a texture as a PNG of a limited size, to look at
    Preview(PreviewCommand),
    /// Make the files of a mod that shows another picture in place of a texture
    ReplaceTexture(ReplaceTextureCommand),
}

#[derive(Debug, Args)]
pub struct PrepareCommand {
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Args)]
pub struct LsCommand {
    /// Folder, the root by default
    #[arg(default_value = "")]
    path: String,
    #[command(flatten)]
    game: GameArgs,
    #[command(flatten)]
    listing: ListingArgs,
}

#[derive(Debug, Args)]
pub struct FindCommand {
    /// Part of the path, in any case
    text: String,
    /// Take TEXT as a regular expression
    #[arg(long)]
    regex: bool,
    /// Only below this folder
    #[arg(long = "in", value_name = "FOLDER")]
    within: Option<String>,
    /// Only files of these kinds, e.g. tex,mesh
    #[arg(long, value_delimiter = ',')]
    kind: Vec<String>,
    #[command(flatten)]
    game: GameArgs,
    #[command(flatten)]
    listing: ListingArgs,
}

#[derive(Debug, Args)]
struct ListingArgs {
    /// Rows printed
    #[arg(long, default_value_t = 200)]
    limit: usize,
    /// Print JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub struct SearchCommand {
    /// Text, a GUID or a name, in any case
    text: String,
    /// What to search
    #[arg(long, value_enum, default_value_t)]
    scope: SearchScope,
    /// Languages to rather show messages in
    #[arg(long, value_delimiter = ',', default_value = "en")]
    language: Vec<String>,
    /// Places kept of one file
    #[arg(long, default_value_t = 5)]
    per_file: usize,
    #[command(flatten)]
    game: GameArgs,
    #[command(flatten)]
    listing: ListingArgs,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
enum SearchScope {
    #[default]
    All,
    Messages,
    /// What objects hold: texts, paths, GUIDs and numbers by their names
    Values,
    /// What fields and types are called
    Names,
}

#[derive(Debug, Args)]
pub struct InfoCommand {
    path: String,
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Args)]
pub struct ReadCommand {
    path: String,
    /// Languages of messages, all by default, e.g. en,zh-Hans
    #[arg(long, value_delimiter = ',')]
    language: Vec<String>,
    /// Write to this file instead of the standard output
    #[arg(short, long)]
    output: Option<PathBuf>,
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Args)]
pub struct ExportCommand {
    /// Files or folders of the game
    #[arg(required = true)]
    paths: Vec<String>,
    /// Folder to write into
    #[arg(short, long)]
    output: PathBuf,
    /// What to write the files as
    #[arg(short, long, value_enum, default_value_t)]
    format: OutputFormat,
    /// Keep the folders the files have in the game (natives/STM/...)
    #[arg(long)]
    full_path: bool,
    /// Also write the high resolution parts kept under streaming/, or the other way around
    #[arg(long)]
    with_streaming: bool,
    /// Replace existing files
    #[arg(long)]
    overwrite: bool,
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Args)]
pub struct PreviewCommand {
    path: String,
    /// PNG to write
    #[arg(short, long)]
    output: PathBuf,
    /// Most pixels a side
    #[arg(long, default_value_t = 1024)]
    max_size: u32,
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Args)]
pub struct ReplaceTextureCommand {
    /// The texture in the game
    path: String,
    /// Picture to show: PNG, JPEG, WebP, TGA or BMP. It is fitted to the size of the texture, and the
    /// texture keeps its own alpha when the picture has none
    picture: PathBuf,
    /// Folder of the mod; files go below it as natives/STM/...
    #[arg(short, long)]
    output: PathBuf,
    #[command(flatten)]
    game: GameArgs,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    /// As the game holds them
    #[default]
    Raw,
    /// Textures only
    Png,
    /// Textures; other files are copied
    Dds,
    /// Models only, with textures and skeleton
    Glb,
    /// Models only, with textures and skeleton
    Fbx,
    /// Scenes, prefabs and user data only
    Json,
}

pub fn run(command: &BrowseCommand) -> eyre::Result<()> {
    match command {
        BrowseCommand::Prepare(command) => print_json(&command.game.prepare()?),
        BrowseCommand::Ls(command) => ls(command),
        BrowseCommand::Find(command) => find(command),
        BrowseCommand::Search(command) => search(command),
        BrowseCommand::Info(command) => info(command),
        BrowseCommand::Read(command) => read(command),
        BrowseCommand::Export(command) => export(command),
        BrowseCommand::Preview(command) => preview(command),
        BrowseCommand::ReplaceTexture(command) => replace_texture(command),
    }
}

fn ls(command: &LsCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let folder = game.folder(&command.path)?;
    let found = game.archive.query(&Query::new(QuerySource::Folder(folder), None), SortKey::Name, false)?;
    print_rows(&game, &found.nodes, &command.listing)
}

fn find(command: &FindCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let within = command.within.as_deref().map(|folder| game.folder(folder)).transpose()?;
    let source = QuerySource::Search(SearchSpec { text: command.text.clone(), regex: command.regex, case_sensitive: false, within });
    let filter = QueryFilter { kinds: command.kind.clone(), ..QueryFilter::default() };
    let found = game.archive.query(&Query::new(source, Some(filter)), SortKey::Name, false)?;
    print_rows(&game, &found.nodes, &command.listing)
}

fn print_rows(game: &Game, nodes: &[NodeId], listing: &ListingArgs) -> eyre::Result<()> {
    let shown = &nodes[..nodes.len().min(listing.limit)];
    if listing.json {
        let files: Vec<Value> = shown.iter().filter_map(|&node| {
            let info = game.archive.info(node)?;
            let mut row = json!({"path": game.archive.path(node), "size": info.size});
            if info.is_dir {
                row["files"] = json!(info.file_count);
            }
            Some(row)
        }).collect();
        return print_json(&json!({"total": nodes.len(), "files": files}));
    }
    let mut out = std::io::stdout().lock();
    for &node in shown {
        let Some(info) = game.archive.info(node) else { continue };
        let slash = if info.is_dir { "/" } else { "" };
        writeln!(out, "{:>10}  {}{slash}", size(info.size), game.archive.path(node))?;
    }
    if shown.len() < nodes.len() {
        writeln!(out, "… {} of {}; narrow the search or raise --limit", shown.len(), nodes.len())?;
    }
    Ok(())
}

fn search(command: &SearchCommand) -> eyre::Result<()> {
    let words = Words::new(&command.text).ok_or_eyre("nothing to search for")?;
    let languages = languages(&command.language)?;
    let game = command.game.open()?;
    let types = if command.scope == SearchScope::Messages { None } else { game.types() };
    let search = TextSearch {
        words: &words,
        scope: match command.scope {
            SearchScope::All => Scope::All,
            SearchScope::Messages => Scope::Messages,
            SearchScope::Values => Scope::Values,
            SearchScope::Names => Scope::Names,
        },
        languages: &languages,
        types: types.as_ref(),
    };
    let progress = ExportProgress::default();
    let mut files = Vec::new();
    let mut total = 0;
    let ended = game.archive.search_text(&search, &progress, |found| {
        total += found.count;
        let hits: Vec<Value> = found.hits.iter().take(command.per_file).map(|hit| {
            let mut row = json!({"name": hit.name, "text": hit.text});
            if !hit.type_name.is_empty() {
                row["type"] = json!(hit.type_name);
            }
            if let Some(language) = hit.language {
                row["language"] = json!(language_name(language));
            }
            if let Some(guid) = hit.guid {
                row["guid"] = json!(guid.to_string());
            }
            row
        }).collect();
        files.push(json!({"path": game.archive.path(found.file), "count": found.count, "hits": hits}));
        if files.len() >= command.listing.limit {
            progress.cancel();
        }
    });
    let complete = ended == Ended::Whole;
    if command.listing.json {
        return print_json(&json!({"complete": complete, "places": total, "files": files}));
    }
    let mut out = std::io::stdout().lock();
    for file in &files {
        writeln!(out, "{} ({})", file["path"].as_str().unwrap_or_default(), file["count"])?;
        for hit in file["hits"].as_array().into_iter().flatten() {
            let text = |key: &str| hit[key].as_str().unwrap_or_default().replace(['\r', '\n'], " ");
            writeln!(out, "    {} {}: {}", text("type"), text("name"), text("text"))?;
        }
    }
    if !complete {
        writeln!(out, "… there is more; narrow the search or raise --limit")?;
    }
    Ok(())
}

fn info(command: &InfoCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let node = game.resolve(&command.path)?;
    let pak = |index: u32| game.archive.paks()[index as usize].path.display().to_string();
    let details = match game.archive.details(node).ok_or_eyre("no such file")? {
        Details::Folder(folder) => json!({"path": folder.path, "files": folder.file_count, "size": folder.size}),
        Details::File(file) => json!({
            "path": file.path,
            "named": file.named,
            "hash": format!("{:016x}", file.hash),
            "size": file.size,
            "compressedSize": file.compressed_size,
            "encrypted": file.encrypted,
            "pak": pak(file.pak),
            "overrides": file.overrides.iter().map(|other| json!({"pak": pak(other.pak), "size": other.size})).collect::<Vec<_>>(),
        }),
    };
    print_json(&details)
}

fn read(command: &ReadCommand) -> eyre::Result<()> {
    let languages = languages(&command.language)?;
    let game = command.game.open()?;
    let node = game.file(&command.path)?;
    let mut out: Box<dyn Write> = match &command.output {
        Some(path) => Box::new(std::io::BufWriter::new(std::fs::File::create(path)?)),
        None => Box::new(std::io::BufWriter::new(std::io::stdout().lock())),
    };
    match game.archive.contents(node, || game.types())? {
        Contents::Objects(Some(objects), _) => {
            write_json(&objects, &mut out)?;
            let (unread, changed) = doubts(&objects);
            if unread + changed > 0 {
                eprintln!("{unread} objects could not be read, {changed} were written with another layout than the types say");
            }
        }
        Contents::References(files) if files.is_empty() => {
            let preview = game.archive.preview(node, MAX_TEXT)?;
            let text = preview.text.ok_or_eyre("nothing here can be read; `export` writes the file as it is")?;
            out.write_all(text.as_bytes())?;
            if preview.truncated {
                eprintln!("only the start is shown; `export` writes the whole file");
            }
        }
        contents => {
            writeln!(out, "{}", pretty(&contents_json(&contents, &languages)))?;
        }
    }
    out.flush()?;
    Ok(())
}

fn export(command: &ExportCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let nodes = command.paths.iter().map(|path| game.resolve(path)).collect::<eyre::Result<Vec<_>>>()?;
    let mut options = ExportOptions {
        layout: if command.full_path { ExportLayout::FullPath } else { ExportLayout::Selection },
        format: match command.format {
            OutputFormat::Raw => ExportFormat::Raw,
            OutputFormat::Png => ExportFormat::Png,
            OutputFormat::Dds => ExportFormat::Dds,
            OutputFormat::Glb => ExportFormat::Glb,
            OutputFormat::Fbx => ExportFormat::Fbx,
            OutputFormat::Json => ExportFormat::Json,
        },
        types: if command.format == OutputFormat::Json { game.types() } else { None },
        other_parts: command.with_streaming,
        ..ExportOptions::default()
    };
    if command.format == OutputFormat::Json && options.types.is_none() {
        eyre::bail!("the object types of this game are not available");
    }
    let progress = ExportProgress::default();
    let existing = game
        .archive
        .export_conflicts(nodes.iter().copied(), &command.output, &options, &progress)
        .unwrap_or_default();
    let existing_nodes = existing.iter().map(|conflict| conflict.node);
    if command.overwrite {
        options.replace = existing_nodes.collect();
    } else {
        options.skip = existing_nodes.collect();
    }
    let report = game.archive.export(nodes, &command.output, &options, &progress);
    let failures = |list: &[ree_pak_browser::ExportFailure]| -> Vec<Value> {
        list.iter().map(|failure| json!({"path": failure.path, "error": failure.error})).collect()
    };
    print_json(&json!({
        "output": command.output,
        "files": report.files,
        "bytes": report.bytes,
        "skippedExisting": report.skipped,
        "failed": report.failed_count,
        "failures": failures(&report.failures),
        "incomplete": failures(&report.incomplete),
    }))?;
    if report.failed_count > 0 {
        eyre::bail!("{} files could not be written", report.failed_count);
    }
    if report.files + report.skipped == 0 {
        eyre::bail!("nothing there can be written as {:?}", command.format);
    }
    Ok(())
}

fn preview(command: &PreviewCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let texture = game.archive.texture(game.file(&command.path)?, command.max_size)?;
    create_parent(&command.output)?;
    image::save_buffer(&command.output, &texture.rgba, texture.pixel_width, texture.pixel_height, image::ExtendedColorType::Rgba8)?;
    print_json(&json!({
        "output": command.output,
        "width": texture.pixel_width,
        "height": texture.pixel_height,
        "fullWidth": texture.width,
        "fullHeight": texture.height,
        "format": texture.format,
    }))
}

fn replace_texture(command: &ReplaceTextureCommand) -> eyre::Result<()> {
    let game = command.game.open()?;
    let node = game.file(&command.path)?;
    let picture = image::open(&command.picture)?;
    let picture = if picture.color().has_alpha() { picture.into_rgba8() } else { with_alpha(&picture.into_rgba8(), game.archive.texture(node, u32::MAX)?)? };
    let mut files = Vec::new();
    for texture in game.archive.replace_texture(node, &picture)? {
        let path = command.output.join(&texture.path);
        create_parent(&path)?;
        std::fs::write(&path, &texture.bytes)?;
        files.push(json!({"path": path, "width": texture.width, "height": texture.height, "size": texture.bytes.len()}));
    }
    print_json(&json!({"files": files}))
}

/// `picture` in the size of `texture` and with its alpha, where games keep more than transparency.
fn with_alpha(picture: &RgbaImage, texture: Texture) -> eyre::Result<RgbaImage> {
    let (width, height) = (texture.pixel_width, texture.pixel_height);
    let mut fitted = image::imageops::resize(picture, width, height, image::imageops::FilterType::Triangle);
    for (pixel, own) in fitted.pixels_mut().zip(texture.rgba.chunks_exact(4)) {
        pixel.0[3] = own[3];
    }
    Ok(fitted)
}

fn create_parent(path: &Path) -> eyre::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn languages(names: &[String]) -> eyre::Result<Vec<u32>> {
    names
        .iter()
        .map(|name| {
            let index = LANGUAGES.iter().position(|known| known.eq_ignore_ascii_case(name));
            index.map(|index| index as u32).ok_or_else(|| eyre::eyre!("unknown language {name}; known are {}", LANGUAGES.join(", ")))
        })
        .collect()
}

fn print_json(value: &Value) -> eyre::Result<()> {
    writeln!(std::io::stdout().lock(), "{}", pretty(value))?;
    Ok(())
}
