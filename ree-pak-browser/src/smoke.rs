//! Local samples only. Set REE_GAME to the install folder and REE_LIST to a cached name list.
//! Example: C:\Program Files (x86)\Steam\steamapps\common\Dragons Dogma 2
use crate::*;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    time::Instant,
};

fn sample() -> Archive {
    let root = PathBuf::from(std::env::var_os("REE_GAME").unwrap());
    let mut names = BufReader::new(File::open(std::env::var_os("REE_LIST").unwrap()).unwrap());
    names.read_line(&mut String::new()).unwrap();
    Archive::open_with_list(&discover(&[root]).unwrap(), Some(&mut names)).unwrap()
}
#[test]
#[ignore = "requires REE_GAME and REE_LIST"]
fn real_pack() {
    let a = sample();
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("input");
    let mut entries = vec![];
    for (id, n) in a.tree().nodes.iter().enumerate() {
        if n.is_dir() || n.size() == 0 || n.size() > 1 << 20 {
            continue;
        }
        let path = a.path(id as u32);
        if !path.starts_with("natives/STM/") {
            continue;
        }
        entries.push(id as u32);
        if entries.len() == 128 {
            break;
        }
    }
    assert!(!entries.is_empty());
    let report = a.export(
        entries.clone(),
        &dir,
        &ExportOptions {
            layout: ExportLayout::FullPath,
            ..Default::default()
        },
        &ExportProgress::default(),
    );
    assert_eq!(report.failed_count, 0);
    let start = Instant::now();
    let p = ExportProgress::default();
    let plan = repack::Plan::build(&[dir], true, false, &p).unwrap();
    let (mut outputs, groups) = plan.freeze(t.path(), &plan.choices()).unwrap();
    let mut r = outputs.decide(&[], &[], &p).unwrap();
    repack::Pack {
        plan: std::sync::Arc::new(plan),
        groups,
    }
    .run(&outputs, &p, &mut r);
    assert_eq!(r.files, 1);
    let read = Archive::open(&[outputs.files[0].path.clone()], None).unwrap();
    for &id in &entries {
        let mut x = vec![];
        let mut y = vec![];
        a.reader(id).unwrap().read_to_end(&mut x).unwrap();
        read.reader(read.node_of_hash(a.info(id).unwrap().hash.unwrap()).unwrap())
            .unwrap()
            .read_to_end(&mut y)
            .unwrap();
        assert_eq!(x, y);
    }
    println!(
        "pack + verify {} files {} bytes {:?}",
        entries.len(),
        r.bytes,
        start.elapsed()
    );
}

#[test]
#[ignore = "requires REE_GAME, REE_LIST and GitHub access or REE_VGMSTREAM"]
fn real_audio() {
    let a = std::sync::Arc::new(sample());
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("声音 缓存");
    let p = ExportProgress::default();
    let cli = std::env::var_os("REE_VGMSTREAM").map(PathBuf::from).unwrap_or_else(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(sound::tool::install(t.path(), &p))
            .unwrap();
        sound::tool::executable(t.path())
    });
    let id = (0..a.tree().nodes.len() as u32)
        .filter(|&i| a.is_sound_bank(i))
        .max_by_key(|&i| a.tree().get(i).size())
        .unwrap();
    let start = Instant::now();
    let bank = sound::Bank::open(a.clone(), id, &p).unwrap();
    println!(
        "{} bank {} bytes {} media index {:?}",
        a.path(id),
        a.tree().get(id).size(),
        bank.entries.len(),
        start.elapsed()
    );
    for i in [0, bank.entries.len() - 1] {
        let start = Instant::now();
        let preview = bank.preview(i as u32, &dir, &cli, &p).unwrap();
        println!(
            "{} WEM {} bytes WAV {} bytes {:?}",
            i,
            bank.entries[i].size,
            preview.path.metadata().unwrap().len(),
            start.elapsed()
        );
        assert_eq!(sound::cache_bytes(&dir, true).unwrap(), 0);
        drop(preview);
        assert!(sound::cache_bytes(&dir, true).unwrap() > 0);
    }

    let last = bank.entries.len() as u32 - 1;
    let (mut outputs, job) = std::sync::Arc::new(bank)
        .export(vec![last, 0], &dir, Some(cli))
        .unwrap();
    let mut report = outputs.decide(&[], &[], &p).unwrap();
    job.run(&outputs, &p, &mut report);
    assert_eq!(report.files, 2, "{:?}", report.failures);
}

#[test]
#[ignore = "requires REE_GAME and REE_LIST"]
fn real_model() {
    let a = sample();
    let node = (0..a.tree().nodes.len() as u32)
        .filter(|&id| a.is_model(id))
        .max_by_key(|&id| a.tree().get(id).size())
        .unwrap();
    println!("{} {} bytes", a.path(node), a.tree().get(node).size());
    for high in [false, true] {
        let start = Instant::now();
        let m = a.model(node, high, &ExportProgress::default()).unwrap();
        println!(
            "high={high} meshes={} materials={} textures={} vertices={} elapsed={:?}",
            m.geometry.meshes.len(),
            m.geometry.materials.len(),
            m.textures.len(),
            m.geometry.meshes.iter().map(|s| s.positions.len()).sum::<usize>(),
            start.elapsed()
        );
        assert!(m.geometry.meshes.iter().any(|s| !s.indices.is_empty()));
        assert!(
            m.geometry
                .meshes
                .iter()
                .all(|s| s.indices.iter().all(|&i| (i as usize) < s.positions.len()))
        );
    }
}

/// Reads the objects of every scene, prefab and user data. Set REE_TYPES to a dump of the game's types.
#[test]
#[ignore = "requires REE_GAME, REE_LIST and REE_TYPES"]
fn real_objects() {
    use objects::{Text, doubts};
    use ree_rsz::Types;
    use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering::Relaxed}};
    let a = sample();
    let start = Instant::now();
    let mut types = Types::read(&std::fs::read(std::env::var_os("REE_TYPES").unwrap()).unwrap()).unwrap();
    println!("types {:?}", start.elapsed());
    let start = Instant::now();
    types.read_enums(&std::fs::read(std::env::var_os("REE_ENUMS").unwrap()).unwrap()).unwrap();
    println!("types' enums {:?}", start.elapsed());
    let types = Arc::new(types);
    // Values of enums, those with a name.
    let named = [const { AtomicUsize::new(0) }; 2];
    let files: Vec<_> = (0..a.tree().nodes.len() as u32)
        .filter(|&id| !a.tree().get(id).is_dir())
        .filter(|&id| [".user.", ".pfb.", ".scn."].iter().any(|kind| a.tree().get(id).name.contains(kind)))
        .collect();
    let next = AtomicUsize::new(0);
    // Files, those not read, those with objects unread, those changed, objects, objects unread.
    let counts = [const { AtomicUsize::new(0) }; 6];
    // Bytes of all as text, the most lines of one.
    let written = [const { AtomicUsize::new(0) }; 2];
    let bad = Mutex::new(Vec::new());
    let left = Mutex::new(std::collections::BTreeMap::new());
    let slowest = Mutex::new((std::time::Duration::ZERO, String::new()));
    let start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                while let Some(&id) = files.get(next.fetch_add(1, Relaxed)) {
                    if start.elapsed().as_secs() > 50 {
                        break;
                    }
                    let began = Instant::now();
                    let contents = a.contents(id, || Some(Arc::clone(&types)));
                    counts[0].fetch_add(1, Relaxed);
                    let Ok(contents::Contents::Objects(Some(objects), _)) = contents else {
                        counts[1].fetch_add(1, Relaxed);
                        bad.lock().unwrap().push(format!("not read {}", a.path(id)));
                        continue;
                    };
                    let (changed, unread) = doubts(&objects);
                    for fields in objects.iter().filter(|object| !object.is_changed()).filter_map(|object| object.fields()) {
                        for (index, value) in fields.indices().map(|index| (index, objects.value(index))) {
                            let indices = value.as_array().map_or(index..index + 1, |array| array.indices());
                            for index in indices.filter(|&index| objects.enum_type(index).is_some()) {
                                named[0].fetch_add(1, Relaxed);
                                named[1].fetch_add(objects.enum_name(index).is_some() as usize, Relaxed);
                            }
                        }
                    }
                    let text = Text::new(&objects);
                    written[0].fetch_add(text.text.len(), Relaxed);
                    written[1].fetch_max(text.text.lines().count(), Relaxed);
                    if unread == 0 && objects.left() > 0 {
                        *left.lock().unwrap().entry((objects.left().min(64), changed > 0)).or_insert(0) += 1;
                        if objects.left() > 15 {
                            bad.lock().unwrap().push(format!("{} left, {changed} changed {}", objects.left(), a.path(id)));
                        }
                    }
                    counts[2].fetch_add((unread > 0) as usize, Relaxed);
                    counts[3].fetch_add((changed > 0) as usize, Relaxed);
                    counts[4].fetch_add(objects.len(), Relaxed);
                    counts[5].fetch_add(unread, Relaxed);
                    if unread > 0 {
                        bad.lock().unwrap().push(format!("{unread}/{} unread, {changed} changed {}", objects.len(), a.path(id)));
                    }
                    let took = began.elapsed();
                    let mut slowest = slowest.lock().unwrap();
                    if took > slowest.0 {
                        *slowest = (took, a.path(id));
                    }
                }
            });
        }
    });
    let counts = counts.map(AtomicUsize::into_inner);
    println!("{} files listed; read, failed, with unread, with changed, objects, unread: {counts:?} in {:?}", files.len(), start.elapsed());
    println!("files' numbers of enums, those named {named:?}");
    println!("text of all files, most lines {written:?}");
    println!("slowest {:?}", slowest.into_inner().unwrap());
    println!("files with bytes left, by how many and whether changed: {:?}", left.into_inner().unwrap());
    let bad = bad.into_inner().unwrap();
    bad.iter().filter(|line| line.contains(" left,")).chain(&bad).take(30).for_each(|line| println!("{line}"));
    assert_eq!(counts[1], 0);
}

/// The GUIDs of every file, and how many lead somewhere. Set REE_TYPES to a dump of the game's types.
#[test]
#[ignore = "requires REE_GAME, REE_LIST and REE_TYPES"]
fn real_links() {
    use std::{collections::HashSet, sync::Arc};
    let a = sample();
    let types = Arc::new(ree_rsz::Types::read(&std::fs::read(std::env::var_os("REE_TYPES").unwrap()).unwrap()).unwrap());
    let start = Instant::now();
    let links = a.links(&types, &ExportProgress::default()).unwrap();
    println!("links {} in {:?}", links.len(), start.elapsed());
    let guids: HashSet<_> = links.guids().collect();
    let [mut messages, mut defined, mut shared] = [0; 3];
    for &guid in &guids {
        messages += links.message(guid).is_some() as usize;
        defined += links.definition(guid).is_some() as usize;
        shared += (links.uses(guid).len() > 1) as usize;
    }
    println!("links' files: {} GUIDs, {shared} in several places, {defined} defined, {messages} messages", guids.len());
    assert!(defined > 0);
}

/// What each part of the app costs on a game's files. Set REE_TYPES to a dump of the game's types.
#[test]
#[ignore = "requires REE_GAME, REE_LIST and REE_TYPES"]
fn real_costs() {
    use rayon::prelude::*;
    use std::sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}};
    fn timed<T>(what: &str, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = work();
        println!("{:>9.1} ms  {what}", start.elapsed().as_secs_f64() * 1000.);
        result
    }
    let paks = discover(&[PathBuf::from(std::env::var_os("REE_GAME").unwrap())]).unwrap();
    let bare = timed("open paks, no names", || Archive::open(&paks, None).unwrap());
    let list = std::fs::read(std::env::var_os("REE_LIST").unwrap()).unwrap();
    let names = &list[list.iter().position(|&byte| byte == b'\n').unwrap() + 1..];
    let a = timed("name files, build tree", || bare.with_file_list(&mut &names[..]).unwrap());
    drop(bare);
    let order: Vec<u32> = (0..a.paks().len() as u32).collect();
    timed("reorder paks", || a.reordered(&order).unwrap());
    let files: Vec<u32> = (0..a.tree().nodes.len() as u32).filter(|&id| !a.is_dir(id)).collect();
    println!("{} files, {} paks", files.len(), order.len());

    let search = |text: &str, regex| Query::new(QuerySource::Search(SearchSpec { text: text.into(), regex, case_sensitive: false, within: None }), None);
    timed("first search", || a.query(&search("ch00", false), SortKey::Name, false).unwrap().nodes.len());
    let all = timed("search all: .", || a.query(&search(".", false), SortKey::Name, false).unwrap().nodes);
    timed("search all by size", || a.query(&search(".", false), SortKey::Size, false).unwrap().nodes.len());
    timed("search regex", || a.query(&search(r"ch\d+_.*tex", true), SortKey::Name, false).unwrap().nodes.len());
    let filter = |text: &str| QueryFilter { text: Some(TextMatch { text: text.into(), ..Default::default() }), ..Default::default() };
    timed("filter root by text", || a.query(&Query::new(QuerySource::Folder(a.root()), Some(filter("head"))), SortKey::Name, false).unwrap().nodes.len());
    timed("quick open", || a.find_files("ch00 body tex", 50).len());
    timed("quick open, a path", || a.find_files("character/ch body", 50).len());
    timed("find in rows", || a.find_rows(&all, &Default::default(), "body", 1000).1);
    timed("whether any of all is a bank", || all.iter().filter(|&&id| a.is_sound_bank(id)).count());
    timed("whether any of all is a model", || all.iter().filter(|&&id| a.is_model(id)).count());
    timed("whether any of all has contents", || all.iter().filter(|&&id| a.has_contents(id)).count());

    let of = |kinds: &[&str], count: usize| {
        let of: Vec<u32> = files.iter().copied().filter(|&id| kinds.contains(&file_kind(&a.tree().get(id).name)) && a.tree().get(id).size() > 0).collect();
        let step = (of.len() / count).max(1);
        of.into_iter().step_by(step).take(count).collect::<Vec<_>>()
    };
    let read = |id: u32| {
        let mut data = Vec::with_capacity(a.tree().get(id).size() as usize);
        a.reader(id).map(|mut reader| reader.read_to_end(&mut data)).ok();
        data
    };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build().unwrap();
    let mut types = ree_rsz::Types::read(&std::fs::read(std::env::var_os("REE_TYPES").unwrap()).unwrap()).unwrap();
    types.read_enums(&std::fs::read(std::env::var_os("REE_ENUMS").unwrap()).unwrap()).unwrap();
    let types = Arc::new(types);
    let version = |id: u32| contents::version(&a.path(id)).unwrap_or(0);
    let objects = of(&["user", "pfb", "scn"], 1 << 30);
    pool.install(|| {
        objects.par_iter().for_each(|&id| drop(read(id)));
        let bytes = AtomicU64::new(0);
        timed("8 threads: unpack every object file", || objects.par_iter().for_each(|&id| {
            bytes.fetch_add(read(id).len() as u64, Relaxed);
        }));
        println!("{} files, {} MiB", objects.len(), bytes.into_inner() >> 20);
        timed("8 threads: unpack and parse them", || objects.par_iter().for_each(|&id| drop(ree_rsz::Objects::read(&read(id), version(id), Arc::clone(&types)))));
    });
    let sample = of(&["user", "pfb", "scn"], 4000);
    let held: Vec<_> = sample.iter().map(|&id| (read(id), version(id))).collect();
    println!("{} sampled, {} KiB", held.len(), held.iter().map(|(data, _)| data.len()).sum::<usize>() >> 10);
    let parsed: Vec<_> = timed("1 thread: parse", || held.iter().filter_map(|(data, version)| ree_rsz::Objects::read(data, *version, Arc::clone(&types)).ok()).collect());
    pool.install(|| timed("8 threads: parse the same", || held.par_iter().for_each(|(data, version)| drop(ree_rsz::Objects::read(data, *version, Arc::clone(&types))))));
    timed("1 thread: names of files in them", || held.iter().map(|(data, _)| ree_formats::references(data).len()).sum::<usize>());
    timed("1 thread: as text", || parsed.iter().map(|parsed| objects::Text::new(parsed).text.len()).sum::<usize>());
    timed("1 thread: as JSON", || parsed.iter().for_each(|parsed| objects::write_json(parsed, &mut std::io::sink()).unwrap()));
    timed("1 thread: contents, whole", || sample.iter().for_each(|&id| drop(a.contents(id, || Some(Arc::clone(&types))).unwrap())));
    let largest = *objects.iter().max_by_key(|&&id| a.tree().get(id).size()).unwrap();
    let data = read(largest);
    println!("largest, {} KiB: {}", data.len() >> 10, a.path(largest));
    let large = timed("  parse", || ree_rsz::Objects::read(&data, version(largest), Arc::clone(&types)).unwrap());
    let text = timed("  as text", || objects::Text::new(&large));
    println!("  {} lines", text.text.lines().count());
    let references = ree_formats::references(&data);
    let from = a.path(largest);
    timed("  where the files it names are", || references.iter().for_each(|path| drop(a.named(&from, path))));
    println!("  {} files", references.len());
    drop((parsed, held, large, text));

    for (kind, count) in [("msg", 200), ("mdf2", 1000), ("motlist", 100)] {
        let sample = of(&[kind], count);
        timed(&format!("{} {kind}: unpack", sample.len()), || sample.iter().for_each(|&id| drop(read(id))));
        timed(&format!("{} {kind}: contents", sample.len()), || sample.iter().for_each(|&id| drop(a.contents(id, || None).unwrap())));
    }
    let textures = of(&["tex"], 60);
    timed("60 textures: unpack", || textures.iter().for_each(|&id| drop(read(id))));
    timed("60 textures: thumbnail", || textures.iter().for_each(|&id| drop(a.thumbnail(id, 256))));
    let full: Vec<_> = timed("60 textures: full size", || textures.iter().filter_map(|&id| a.texture(id, u32::MAX).ok()).collect());
    println!("  {} Mpx", full.iter().map(|one| one.pixel_width as u64 * u64::from(one.pixel_height)).sum::<u64>() / 1_000_000);
    drop(full);
    let models: Vec<_> = of(&["mesh"], 1 << 30).into_iter().filter(|&id| a.is_model(id)).collect();
    let models: Vec<_> = models.iter().copied().step_by((models.len() / 60).max(1)).take(60).collect();
    let progress = ExportProgress::default();
    timed("60 models: unpack", || models.iter().for_each(|&id| drop(read(id))));
    timed("60 models: preview", || models.iter().for_each(|&id| drop(a.model(id, false, &progress))));
    let target = tempfile::tempdir().unwrap();
    for (what, format, picked) in [("40 models as glTF", ExportFormat::Glb, &models[..40]), ("60 textures as PNG", ExportFormat::Png, &textures[..])] {
        let options = ExportOptions { format, ..Default::default() };
        timed(what, || a.export(picked.iter().copied(), &target.path().join(what), &options, &progress));
    }
    let plain: Vec<_> = files.iter().copied().step_by((files.len() / 3000).max(1)).filter(|&id| a.tree().get(id).size() < 4 << 20).collect();
    let report = timed("export 3000 files", || a.export(plain, &target.path().join("raw"), &ExportOptions { layout: ExportLayout::FullPath, ..Default::default() }, &ExportProgress::default()));
    println!("  {} files, {} MiB", report.files, report.bytes >> 20);
    let model = files.iter().copied().find(|&id| a.is_model(id)).unwrap();
    let motions = timed("find motion files", || a.motion_files(model));
    println!("  {} files", motions.len());
    let large = models.iter().copied().max_by_key(|&id| a.tree().get(id).size()).unwrap();
    if let Some(&file) = motions.first() {
        timed("motion list", || drop(a.motion_list(file, &progress)));
        timed("motion list with the largest of 60 models", || drop(a.motions(large, file, &progress)));
    }
}

/// Refuses nothing, but tells of large requests: a wrong length in a file should not get to memory.
struct Watched;
static LARGE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
thread_local!(static IS_TELLING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
unsafe impl std::alloc::GlobalAlloc for Watched {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if layout.size() > 512 << 20 && !IS_TELLING.replace(true) {
            LARGE.lock().unwrap().push(format!("{} MiB\n{}", layout.size() >> 20, std::backtrace::Backtrace::force_capture()));
            IS_TELLING.set(false);
        }
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(at, layout) }
    }
}
#[global_allocator]
static WATCHED: Watched = Watched;

struct Random(u64);
impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % end.max(1)
    }
    /// Cuts `data`, or puts wrong bytes and numbers in it, half of them near its start where the tables are.
    fn spoil(&mut self, data: &mut Vec<u8>, head: usize) {
        if self.below(8) == 0 {
            data.truncate(self.below(data.len()));
        }
        for _ in 0..1 + self.below(6) {
            if data.len() < 16 {
                return;
            }
            let end = if self.below(2) == 0 { data.len().min(head) } else { data.len() };
            let at = self.below(end - 8);
            let length = data.len() as u64;
            let odd = [0, 1, 0x7f, 0xff, 0xffff, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 0x1000_0000, u64::MAX, u64::MAX - 7, i64::MAX as u64, length, length - 1, length / 2, self.below(data.len()) as u64];
            let odd = odd[self.below(odd.len())].to_le_bytes();
            match self.below(5) {
                0 => data[at] ^= 1 << self.below(8),
                1 => data[at] = self.below(256) as u8,
                2 => data[at & !3..][..4].copy_from_slice(&odd[..4]),
                3 => data[at & !7..][..8].copy_from_slice(&odd),
                _ => {
                    let from = self.below(data.len() - 8);
                    data.copy_within(from..from + 8, at);
                }
            }
        }
    }
}

/// Spoils real files and paks, and does with them what the app does. REE_KINDS picks kinds, REE_SEED other damage.
/// A crash leaves the pak in its folder, told at the start.
#[test]
#[ignore = "requires REE_GAME, REE_LIST and REE_TYPES"]
fn real_spoiled_files() {
    use std::{collections::BTreeMap, panic, sync::{Arc, Mutex}, time::Duration};
    let a = sample();
    let mut types = ree_rsz::Types::read(&std::fs::read(std::env::var_os("REE_TYPES").unwrap()).unwrap()).unwrap();
    types.read_enums(&std::fs::read(std::env::var_os("REE_ENUMS").unwrap()).unwrap()).unwrap();
    let types = Arc::new(types);
    let kinds = std::env::var("REE_KINDS").unwrap();
    let seed: u64 = std::env::var("REE_SEED").map_or(1, |seed| seed.parse().unwrap());
    let mut picked = Vec::new();
    for kind in kinds.split(',') {
        let size = if kind == "scn" || kind == "user" || kind == "pfb" { 1 << 18 } else { 1 << 21 };
        let of: Vec<u32> = (0..a.tree().nodes.len() as u32)
            .filter(|&id| !a.is_dir(id) && file_kind(&a.tree().get(id).name) == kind && (64..size).contains(&a.tree().get(id).size()))
            .filter(|&id| kind != "mesh" || a.is_model(id))
            .collect();
        for id in of.iter().copied().step_by((of.len() / 60).max(1)).take(60) {
            let mut data = Vec::new();
            if a.reader(id).unwrap().read_to_end(&mut data).is_ok() {
                picked.push((a.path(id), data));
            }
        }
    }
    assert!(!picked.is_empty(), "none of {kinds}");
    let place = tempfile::Builder::new().prefix("orcax-spoiled-").tempdir().unwrap();
    println!("{} files of {kinds} in {}", picked.len(), place.path().display());
    let panics: Arc<Mutex<BTreeMap<String, (usize, String)>>> = Arc::default();
    let hook = Arc::clone(&panics);
    panic::set_hook(Box::new(move |info| {
        let text = info.to_string();
        let trace = std::backtrace::Backtrace::force_capture().to_string();
        let at = info.location().map(|at| format!("{at}")).unwrap_or_default();
        hook.lock().unwrap().entry(at).or_insert((0, format!("{text}\n{trace}"))).0 += 1;
    }));
    let slow = Mutex::new(Vec::new());
    let start = Instant::now();
    let done = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let (picked, place, types, slow, done) = (&picked, &place, &types, &slow, &done);
            scope.spawn(move || {
                let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (worker + 1) << 20);
                let pak = place.path().join(format!("{worker}.pak"));
                while start.elapsed() < Duration::from_secs(40) {
                    let is_pak = random.below(4) == 0;
                    let mut files: Vec<_> = (0..12).map(|_| picked[random.below(picked.len())].clone()).collect();
                    files.sort();
                    files.dedup_by(|a, b| a.0 == b.0);
                    if !is_pak {
                        files.iter_mut().for_each(|(_, data)| random.spoil(data, 512));
                    }
                    archive::tests::write_pak(&pak, &files.iter().map(|(name, data)| (&**name, &**data)).collect::<Vec<_>>());
                    if is_pak {
                        let mut bytes = std::fs::read(&pak).unwrap();
                        random.spoil(&mut bytes, 16 + files.len() * 48);
                        std::fs::write(&pak, bytes).unwrap();
                    }
                    let names = files.iter().map(|(name, _)| format!("{name}\n")).collect::<String>();
                    let opened = panic::catch_unwind(|| Archive::open_with_list(std::slice::from_ref(&pak), Some(&mut names.as_bytes())));
                    let Ok(Ok(archive)) = opened else { continue };
                    let archive = Arc::new(archive);
                    for id in (0..archive.tree().nodes.len() as u32).filter(|&id| !archive.is_dir(id)) {
                        type Step<'a> = (&'a str, Box<dyn Fn() + 'a>);
                        let none = ExportProgress::default();
                        let none = &none;
                        let archive = &archive;
                        let steps: [Step; 7] = [
                            ("preview", Box::new(|| drop((archive.details(id), archive.preview(id, 4096))))),
                            ("contents", Box::new(|| {
                                if let Ok(contents::Contents::Objects(Some(objects), _)) = archive.contents(id, || Some(Arc::clone(types))) {
                                    let text = objects::Text::new(&objects);
                                    (0..text.text.lines().count() as u32).step_by(97).for_each(|line| drop(text.details(&objects, line)));
                                    let _ = objects::write_json(&objects, &mut std::io::sink());
                                }
                            })),
                            ("texture", Box::new(|| if archive.is_texture(id) { drop((archive.thumbnail(id, 256), archive.texture(id, u32::MAX))) })),
                            ("model", Box::new(|| if archive.is_model(id) { drop(archive.model(id, false, none)) })),
                            ("glTF", Box::new(|| if archive.is_model(id) { drop(archive.write_model(id, model::ModelFormat::Glb, None, &mut std::io::Cursor::new(Vec::new()), none)) })),
                            ("motions", Box::new(|| {
                                let Ok(list) = archive.motion_list(id, none) else { return };
                                let still = std::array::from_fn(|i| if i % 5 == 0 { 1. } else { 0. });
                                let bone = |name: &str| ree_formats::Bone { name: name.into(), parent: None, global: still, inverse: still };
                                let rig = ree_formats::motion::Rig::new(&["root", "Hip", "Spine_0", "Head"].map(bone));
                                for index in 0..list.entries().len() {
                                    if let Ok(motion) = list.motion(index) {
                                        let bound = rig.bind(motion);
                                        [0., 1.5, 1e9].into_iter().for_each(|frame| drop(rig.pose(&bound, frame, false)));
                                    }
                                }
                            })),
                            ("bank", Box::new(|| if let Ok(bank) = sound::Bank::open(Arc::clone(archive), id, none) { drop(bank.durations(&(0..bank.entries.len() as u32).collect::<Vec<_>>())) })),
                        ];
                        for (what, step) in steps {
                            let began = Instant::now();
                            let _ = panic::catch_unwind(panic::AssertUnwindSafe(step));
                            if began.elapsed() > Duration::from_secs(1) {
                                slow.lock().unwrap().push(format!("{what} {:?} {}", began.elapsed(), archive.path(id)));
                            }
                            done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    let _ = panic::catch_unwind(panic::AssertUnwindSafe(|| drop(archive.links(types, &ExportProgress::default()))));
                }
            });
        }
    });
    drop(panic::take_hook());
    println!("{} steps in {:?}", done.into_inner(), start.elapsed());
    let ours = |trace: &str| trace.lines().filter(|line| line.contains(".rs:") && !line.contains("rustc") && !line.contains("smoke.rs")).take(6).collect::<Vec<_>>().join("\n");
    let panics = panics.lock().unwrap();
    panics.iter().for_each(|(at, (count, text))| println!("PANIC x{count} {at}\n  {}\n{}", text.lines().take(2).collect::<Vec<_>>().join(" "), ours(text)));
    let large: std::collections::BTreeSet<_> = LARGE.lock().unwrap().iter().map(|large| format!("{}\n{}", large.lines().next().unwrap(), ours(large))).collect();
    large.iter().take(12).for_each(|large| println!("LARGE {large}"));
    let slow = slow.into_inner().unwrap();
    slow.iter().take(12).for_each(|slow| println!("SLOW {slow}"));
    assert!(panics.is_empty() && large.is_empty() && slow.is_empty());
}

/// Unpacks up to 24 GB of a game to nowhere, by reads at offsets or with REE_READS=map from mapped memory.
#[test]
#[ignore = "requires REE_GAME"]
fn real_unpack() {
    use ree_pak_core::pakfile::{CloneableFile, MmapFile, PakFile, PakReader};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
    fn unpack<R: PakReader>(open: impl Fn(File) -> std::io::Result<R>) {
        let mut paks: Vec<_> = discover(&[PathBuf::from(std::env::var_os("REE_GAME").unwrap())]).unwrap();
        paks.sort_by_key(|path| std::cmp::Reverse(path.metadata().unwrap().len()));
        let start = Instant::now();
        let (stored, bytes, files) = (AtomicU64::new(0), AtomicU64::new(0), AtomicUsize::new(0));
        for path in paks {
            let pak = PakFile::from_reader(open(File::open(&path).unwrap()).unwrap()).unwrap();
            let mut entries: Vec<_> = pak.metadata().entries().iter().collect();
            entries.sort_unstable_by_key(|entry| entry.offset_raw());
            let next = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        let mut buffer = vec![0; 1 << 20];
                        while stored.load(Relaxed) < 24 << 30 && start.elapsed().as_secs() < 50 {
                            let Some(entry) = entries.get(next.fetch_add(1, Relaxed)) else { break };
                            let Ok(mut reader) = pak.open_entry(entry) else { continue };
                            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                                bytes.fetch_add(count as u64, Relaxed);
                            }
                            stored.fetch_add(entry.compressed_size(), Relaxed);
                            files.fetch_add(1, Relaxed);
                        }
                    });
                }
            });
        }
        let seconds = start.elapsed().as_secs_f64();
        let [stored, bytes] = [stored, bytes].map(|bytes| bytes.into_inner() as f64 / (1u64 << 30) as f64);
        println!("{} files, {stored:.1} GiB stored, {bytes:.1} GiB unpacked in {seconds:.1} s, {:.2} GiB/s stored", files.into_inner(), stored / seconds);
    }
    if std::env::var_os("REE_READS").is_some_and(|reads| reads == "map") {
        unpack(|file| MmapFile::new(&file));
    } else {
        unpack(CloneableFile::new);
    }
}

/// How long searches take, and whether files passed over by their bytes have what is looked for.
/// REE_WORDS: what to look for, parted by `|`. REE_CHECKED: what to also find by parsing every file.
#[test]
#[ignore = "requires REE_GAME, REE_LIST, REE_TYPES, REE_ENUMS and REE_WORDS or REE_CHECKED"]
fn real_search() {
    use search::{Scope, TextSearch, Words};
    use std::sync::{Arc, atomic::Ordering::Relaxed};
    let a = sample();
    let mut types = ree_rsz::Types::read(&std::fs::read(std::env::var_os("REE_TYPES").unwrap()).unwrap()).unwrap();
    types.read_enums(&std::fs::read(std::env::var_os("REE_ENUMS").unwrap()).unwrap()).unwrap();
    let types = Arc::new(types);
    /// The texts, paths and enum members in all objects of a file, nothing passed over.
    fn count(objects: &ree_rsz::Objects, words: &Words) -> usize {
        use ree_rsz::{State, Value};
        fn of(objects: &ree_rsz::Objects, words: &Words, value: Value, index: u32) -> usize {
            match value {
                Value::Text(text) => words.are_in(text) as usize,
                Value::Object(object) => matches!(object.state(), State::File(path) if words.are_in(path)) as usize,
                Value::Struct(fields) => fields.indices().zip(fields.iter()).map(|(index, (_, value))| of(objects, words, value, index)).sum(),
                Value::Array(array) => array.indices().zip(array.iter()).map(|(index, value)| of(objects, words, value, index)).sum(),
                _ => objects.enum_name(index).is_some_and(|name| words.are_in(&name)) as usize,
            }
        }
        let prefabs = objects.all_nodes().filter(|node| node.prefab().is_some_and(|path| words.are_in(path))).count();
        let read = objects.iter().filter(|object| object.state() == State::Read).filter_map(|object| object.fields());
        prefabs + read.map(|fields| of(objects, words, Value::Struct(fields), 0)).sum::<usize>()
    }
    for text in std::env::var("REE_CHECKED").unwrap_or_default().split('|').filter(|text| !text.is_empty()) {
        use rayon::prelude::*;
        let words = Words::new(text).unwrap();
        let every: usize = (0..a.tree().nodes.len() as u32).into_par_iter().filter(|&id| a.is_objects(id)).map(|id| {
            let mut data = Vec::new();
            a.reader(id).unwrap().read_to_end(&mut data).unwrap();
            ree_rsz::Objects::read(&data, contents::version(&a.path(id)).unwrap_or(0), Arc::clone(&types)).map_or(0, |objects| count(&objects, &words))
        }).sum();
        let mut found = 0;
        let search = TextSearch { words: &words, scope: Scope::Values, languages: &[], types: Some(&types) };
        assert_eq!(a.search_text(&search, &ExportProgress::default(), |file| found += file.count), search::Ended::Whole);
        println!("checked {text:?}: {found} places");
        assert_eq!(found, every, "{text:?}");
    }
    for text in std::env::var("REE_WORDS").unwrap_or_default().split('|').filter(|text| !text.is_empty()) {
        let words = Words::new(text).unwrap();
        for scope in [Scope::All, Scope::Messages, Scope::Values, Scope::Names] {
            let search = TextSearch { words: &words, scope, languages: &[13, 1], types: Some(&types) };
            let progress = ExportProgress::default();
            let start = Instant::now();
            let (mut files, mut count, mut kept, mut first, mut last) = (0, 0, 0, None, None);
            let ended = a.search_text(&search, &progress, |file| {
                first.get_or_insert_with(|| (start.elapsed(), file.hits[0].clone()));
                (files, count, kept) = (files + 1, count + file.count, kept + file.hits.len());
                last = file.hits.into_iter().next_back();
            });
            println!("{text:?} {scope:?}: {:?}, {ended:?} after {} of {} files; {count} places, {kept} kept, in {files}", start.elapsed(), progress.files_done.load(Relaxed), progress.files_total.load(Relaxed));
            if let Some((at, hit)) = first {
                println!("    first at {at:?}: {} = {:?} ({}, {:?})", hit.name, hit.text, hit.type_name, hit.language);
                let hit = last.unwrap();
                println!("    last: {:?} {} = {:?} ({})", hit.kind, hit.name, hit.text, hit.type_name);
            }
        }
    }
}
