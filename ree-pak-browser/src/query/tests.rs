use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use crate::archive::tests::write_pak;
use crate::{Details, discover};

use super::*;

fn fixture() -> (TempDir, Archive) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.pak");
    let update = dir.path().join("update.pak");
    write_pak(
        &base,
        &[
            ("natives/UI/Icon.tex.1", b"old"),
            ("natives/UI/Menu.msg.1", b"local"),
            ("natives/UI/Sub/icon.tex.2", b"child"),
            ("natives/UIExtra/icon.tex.2", b"neighbor"),
            ("natives/UI/Other.tex.1", b"base"),
        ],
    );
    write_pak(&update, &[("natives/UI/Icon.tex.1", b"new")]);
    let names = b"natives/UI/Icon.tex.1\nnatives/UI/Menu.msg.1\nnatives/UI/Sub/icon.tex.2\nnatives/UIExtra/icon.tex.2\nnatives/UI/Other.tex.1\n";
    let archive = Archive::open_with_list(&[base, update], Some(&mut names.as_slice())).unwrap();
    (dir, archive)
}

fn search(text: &str, regex: bool, case_sensitive: bool, within: Option<NodeId>) -> Query {
    Query::new(
        QuerySource::Search(SearchSpec {
            text: text.to_owned(),
            regex,
            case_sensitive,
            within,
        }),
        None,
    )
}

fn filtered(source: QuerySource, text: &str) -> Query {
    Query::new(source, Some(QueryFilter {
        text: Some(TextMatch { text: text.into(), ..Default::default() }),
        ..Default::default()
    }))
}

fn display_paths(archive: &Archive, result: QueryResult) -> Vec<String> {
    result.nodes.iter().map(|&id| archive.path(id)).collect()
}

#[test]
fn searches_full_paths_with_case_and_folder_boundaries() {
    let (_dir, archive) = fixture();
    let ui = archive.resolve("natives/UI").unwrap();
    let find = |query| display_paths(&archive, archive.query(&query, SortKey::Name, false).unwrap());

    assert_eq!(
        find(search("UIExtra/icon", false, true, None)),
        ["natives/UIExtra/icon.tex.2"]
    );
    assert_eq!(find(search("Icon", false, true, None)), ["natives/UI/Icon.tex.1"]);
    let within = find(search("icon", false, false, Some(ui)));
    assert_eq!(within, ["natives/UI/Icon.tex.1", "natives/UI/Sub/icon.tex.2"]);
    let mut equal_names = find(search(r"/icon\.tex\.2$", true, true, None));
    equal_names.sort_unstable();
    assert_eq!(equal_names, ["natives/UI/Sub/icon.tex.2", "natives/UIExtra/icon.tex.2"]);
    assert!(find(search("", false, false, None)).is_empty());
    assert!(
        archive
            .query(&search("[", true, false, None), SortKey::Name, false)
            .unwrap_err()
            .to_string()
            .contains("unclosed character class")
    );
}

#[test]
fn filters_files_but_keeps_folders_and_unfiltered_counts() {
    let (_dir, archive) = fixture();
    let ui = archive.resolve("natives/UI").unwrap();
    let filter = QueryFilter {
        text: None,
        kinds: vec!["tex".into()],
        paks: vec![1],
    };
    let query = Query::new(QuerySource::Folder(ui), Some(filter.clone()));
    let result = archive.query(&query, SortKey::Name, true).unwrap();

    assert_eq!(
        result.kind_counts,
        [
            KindCount {
                kind: "tex".into(),
                count: 2
            },
            KindCount {
                kind: "msg".into(),
                count: 1
            }
        ]
    );
    assert_eq!(
        result.pak_counts,
        [PakCount { pak: 0, count: 2 }, PakCount { pak: 1, count: 1 }]
    );
    assert_eq!(display_paths(&archive, result), ["natives/UI/Sub", "natives/UI/Icon.tex.1"]);
    assert!(!query.flat());

    let pak = Query::new(QuerySource::Pak(0), None);
    let paths = display_paths(&archive, archive.query(&pak, SortKey::Name, false).unwrap());
    assert_eq!(paths.len(), 4);
    assert!(!paths.iter().any(|path| path.ends_with("Icon.tex.1")));
    assert!(
        paths
            .iter()
            .all(|path| archive.resolve(path).is_some_and(|node| !archive.is_dir(node)))
    );
    assert!(pak.flat());

    let flat = Query::new(
        QuerySource::Search(SearchSpec {
            text: "natives/UI".into(),
            regex: false,
            case_sensitive: false,
            within: None,
        }),
        Some(filter),
    );
    let result = archive.query(&flat, SortKey::Name, false).unwrap();
    assert_eq!(
        result.kind_counts[0],
        KindCount {
            kind: "tex".into(),
            count: 4
        }
    );
    assert_eq!(display_paths(&archive, result), ["natives/UI/Icon.tex.1"]);
}

#[test]
fn preserves_selection_and_anchor_only_if_source_and_filters_match() {
    let (_dir, archive) = fixture();
    let ui = archive.resolve("natives/UI").unwrap();
    let before = Query::new(
        QuerySource::Folder(ui),
        Some(QueryFilter {
            text: None,
            kinds: vec!["msg".into(), "tex".into()],
            paks: vec![1, 0],
        }),
    );
    let after = Query::new(
        QuerySource::Folder(ui),
        Some(QueryFilter {
            text: None,
            kinds: vec!["tex".into(), "msg".into(), "tex".into()],
            paks: vec![0, 1],
        }),
    );
    let old = archive.query(&before, SortKey::Name, false).unwrap().nodes;
    let new = archive.query(&after, SortKey::Name, true).unwrap().nodes;
    let mut picked = Selection::new(old.len());
    picked.select_only(1);
    picked.toggle(2);
    let prior = Some((&before, old.as_slice(), &picked));

    let kept = archive.carry_selection(&after, &new, prior);
    let mut actual: Vec<_> = kept.iter().map(|row| new[row]).collect();
    actual.sort_unstable();
    let mut expected = vec![old[1], old[2]];
    expected.sort_unstable();
    assert_eq!(actual, expected);
    assert_eq!(kept.anchor().map(|row| new[row]), Some(old[2]));
    let changed_source = Query::new(QuerySource::Pak(1), Some(before.filter.clone()));
    let changed_filter = Query::new(before.source.clone(), None);
    assert_eq!(archive.carry_selection(&changed_source, &new, prior).count(), 0);
    assert_eq!(archive.carry_selection(&changed_filter, &new, prior).count(), 0);
}

fn timed_query(archive: &Archive, query: &Query) -> (usize, Duration) {
    let start = Instant::now();
    let result = archive.query(query, SortKey::Name, false).unwrap();
    (result.nodes.len(), start.elapsed())
}

#[test]
#[ignore = "requires DD2 and a cached Content Editor list"]
fn dd2_workbench_benchmark() {
    let root = PathBuf::from(std::env::var_os("REE_PAK_DD2_DIR").expect("set REE_PAK_DD2_DIR"));
    let source = File::open(std::env::var_os("REE_PAK_DD2_LIST").expect("set REE_PAK_DD2_LIST")).unwrap();
    let mut reader = BufReader::new(source);
    if std::env::var_os("REE_PAK_DD2_LIST_ENVELOPE").is_some() {
        reader.read_line(&mut String::new()).unwrap();
    }
    let archive = Archive::open_with_list(&discover(&[root]).unwrap(), Some(&mut reader)).unwrap();
    println!("coverage {:?}", archive.naming_coverage());
    let start = Instant::now();
    let index = archive.path_index.get_or_init(|| PathIndex::build(archive.tree()));
    println!("index {:.2?}, {} retained bytes", start.elapsed(), index.retained_bytes());

    let (matches, substring) = timed_query(&archive, &search(".tex.", false, false, None));
    let (regex_matches, regex) = timed_query(&archive, &search(r"/[^/]+\.mesh\.[0-9]+$", true, false, None));
    println!("substring {substring:.2?} ({matches} matches), regex {regex:.2?} ({regex_matches} matches)");

    let all = archive.query(&search(".", true, false, None), SortKey::Name, false).unwrap();
    println!("find rows {}", all.nodes.len());
    for text in ["tex", "ch0"] {
        let query = filtered(QuerySource::Folder(archive.root()), text);
        let start = Instant::now();
        let result = archive.query(&query, SortKey::Name, false).unwrap();
        let cold = start.elapsed();
        let start = Instant::now();
        let folders = result.matched_folders.collect(&archive, u32::MAX).unwrap();
        let collect = start.elapsed();
        let (_, warm) = timed_query(&archive, &query);
        let start = Instant::now();
        let (_, hits) = archive.find_rows(&all.nodes, &all.chains, text, 1000);
        println!("{text}: cold {cold:.2?}, warm {warm:.2?}, {} folders {collect:.2?}, find {hits} in {:.2?}",
            folders.len(), start.elapsed());
    }

    let latest_pak = archive
        .pak_summaries()
        .iter()
        .rev()
        .find(|pak| pak.provides > 0)
        .unwrap()
        .index;
    let latest = archive
        .query(&Query::new(QuerySource::Pak(latest_pak), None), SortKey::Size, true)
        .unwrap();
    let inspect_id = latest.nodes[0];
    let start = Instant::now();
    let Details::File(details) = archive.details(inspect_id).unwrap() else {
        unreachable!()
    };
    let first_details = start.elapsed();
    let mut samples: Vec<_> = (0..64)
        .map(|_| {
            let start = Instant::now();
            std::hint::black_box(archive.details(inspect_id).unwrap());
            start.elapsed()
        })
        .collect();
    samples.sort_unstable();
    println!(
        "details pak {}, {} overrides: first {first_details:.2?}, median {:.2?}, p95 {:.2?}",
        details.pak,
        details.overrides.len(),
        samples[32],
        samples[60]
    );

    let (size, id) = archive
        .tree()
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(id, node)| {
            let slot = node.slot()?;
            let entry = &archive.paks()[slot.pak as usize].entries()[slot.entry as usize];
            (entry.encryption_type() == ree_pak_core::pak::EncryptionType::None).then_some((node.size(), id as NodeId))
        })
        .max()
        .unwrap();
    let start = Instant::now();
    let preview = archive.preview(id, 256 * 1024).unwrap();
    let first_preview = start.elapsed();
    let warm = Instant::now();
    std::hint::black_box(archive.preview(id, 256 * 1024).unwrap());
    println!(
        "preview {} of {size} bytes: first {first_preview:.2?}, warm {:.2?}",
        preview.bytes.len(),
        warm.elapsed()
    );
    assert!(preview.truncated);
}

#[test]
fn an_outline_lists_opened_folders_under_themselves_sorted_per_level() {
    let (_dir, archive) = fixture();
    let natives = archive.resolve("natives").unwrap();
    let ui = archive.resolve("natives/UI").unwrap();
    let sub = archive.resolve("natives/UI/Sub").unwrap();
    let tex = Some(QueryFilter {
        text: None,
        kinds: vec!["tex".into()],
        paks: vec![],
    });
    let closed = Query::new(QuerySource::Folder(natives), tex.clone());
    let opened = Query::new(QuerySource::Folder(natives), tex).with_expanded(vec![sub, ui]);

    let result = archive.query(&opened, SortKey::Name, false).unwrap();
    let rows: Vec<_> = result.nodes.iter().map(|&id| archive.path(id)).zip(result.depths.iter().copied()).collect();
    assert_eq!(
        rows,
        [
            ("natives/UI".to_owned(), 0),
            ("natives/UI/Sub".to_owned(), 1),
            ("natives/UI/Sub/icon.tex.2".to_owned(), 2),
            ("natives/UI/Icon.tex.1".to_owned(), 1),
            ("natives/UI/Other.tex.1".to_owned(), 1),
            ("natives/UIExtra".to_owned(), 0),
        ]
    );

    let before = archive.query(&closed, SortKey::Name, false).unwrap().nodes;
    let mut picked = Selection::new(before.len());
    picked.select_only(1);
    let kept = archive.carry_selection(&opened, &result.nodes, Some((&closed, before.as_slice(), &picked)));
    assert_eq!(kept.iter().map(|row| result.nodes[row]).collect::<Vec<_>>(), [before[1]]);

    // Closing UI around its selected file selects UI.
    let mut inner = Selection::new(result.nodes.len());
    inner.select_only(2);
    let reclosed = archive.carry_selection(&closed, &before, Some((&opened, result.nodes.as_slice(), &inner)));
    assert_eq!(reclosed.iter().map(|row| before[row]).collect::<Vec<_>>(), [ui]);
    assert_eq!(reclosed.anchor().map(|row| before[row]), Some(ui));
}

#[test]
fn hidden_siblings_stay_hidden_when_opening_paths_to_deep_matches() {
    let (_dir, archive) = fixture();
    let id = |path| archive.resolve(path).unwrap();
    let natives = id("natives");
    let ui = id("natives/UI");
    let sub = id("natives/UI/Sub");
    let extra = id("natives/UIExtra");
    let query = filtered(QuerySource::Folder(archive.root()), "ICON.tex.2");
    let closed = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(closed.nodes, [natives]);
    assert_eq!(closed.matched_folders.collect(&archive, 3), None);
    let folders = closed.matched_folders.collect(&archive, 4).unwrap();
    assert_eq!(folders, [natives, ui, sub, extra]);
    let opened = archive.query(&query.with_expanded(folders), SortKey::Name, false).unwrap();
    // Without its hidden files `UI` holds only `Sub`: the two are one row.
    assert_eq!(opened.depths, [0, 1, 2, 1, 2]);
    assert_eq!(opened.nodes, [natives, sub, id("natives/UI/Sub/icon.tex.2"), extra, id("natives/UIExtra/icon.tex.2")]);
    assert_eq!(archive.find_rows(&opened.nodes, &opened.chains, "iCoN", 1), (vec![2], 2));
    assert_eq!(archive.find_rows(&opened.nodes, &opened.chains, "UI", 0), (vec![], 2));
    assert_eq!(archive.find_rows(&opened.nodes, &opened.chains, ".*", 10), (vec![], 0));
}

#[test]
fn folder_name_reveals_subtree_but_never_matches_pak_paths() {
    let (_dir, archive) = fixture();
    let natives = archive.resolve("natives").unwrap();
    let ui = archive.resolve("natives/UI").unwrap();
    let sub = archive.resolve("natives/UI/Sub").unwrap();
    let mut query = filtered(QuerySource::Folder(natives), "^UI$").with_expanded(vec![ui, sub]);
    query.filter.text.as_mut().unwrap().regex = true;
    let result = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(result.matched_folders.collect(&archive, 1), Some(vec![ui]));
    assert_eq!(display_paths(&archive, result), [
        "natives/UI", "natives/UI/Sub", "natives/UI/Sub/icon.tex.2",
        "natives/UI/Icon.tex.1", "natives/UI/Menu.msg.1", "natives/UI/Other.tex.1"
    ]);
    query.filter.kinds.push("msg".into());
    let narrowed = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(display_paths(&archive, narrowed), ["natives/UI", "natives/UI/Menu.msg.1"]);
    query.filter.kinds.clear();
    query.source = QuerySource::Pak(0);
    assert!(archive.query(&query, SortKey::Name, false).unwrap().nodes.is_empty());
    let base = archive.query(&filtered(QuerySource::Pak(0), "icon"), SortKey::Name, false).unwrap();
    assert_eq!(base.nodes.len(), 2);
    let pak = archive.query(&filtered(QuerySource::Pak(1), "icon"), SortKey::Name, false).unwrap();
    assert_eq!(display_paths(&archive, pak), ["natives/UI/Icon.tex.1"]);
}

#[test]
fn text_intersects_facets_and_removes_paths_without_surviving_files() {
    let (_dir, archive) = fixture();
    let ui = archive.resolve("natives/UI").unwrap();
    let mut query = filtered(QuerySource::Folder(ui), ".").with_expanded(vec![archive.resolve("natives/UI/Sub").unwrap()]);
    query.filter.kinds.push("msg".into());
    let result = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(result.kind_counts, [KindCount { kind: "msg".into(), count: 1 }]);
    assert_eq!(result.pak_counts, [PakCount { pak: 0, count: 1 }]);
    assert_eq!(display_paths(&archive, result), ["natives/UI/Menu.msg.1"]);
    query.filter.paks.push(1);
    assert!(archive.query(&query, SortKey::Name, false).unwrap().nodes.is_empty());
    query.filter.kinds.clear();
    let result = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(display_paths(&archive, result), ["natives/UI/Icon.tex.1"]);
}

#[test]
fn text_uses_search_syntax_and_is_ignored_for_search_sources() {
    let (_dir, archive) = fixture();
    let mut query = filtered(QuerySource::Pak(1), "icon");
    let run = |query: &Query| archive.query(query, SortKey::Name, false);
    query.filter.text.as_mut().unwrap().case_sensitive = true;
    assert!(run(&query).unwrap().nodes.is_empty());
    query.filter.text = Some(TextMatch { text: "[".into(), regex: true, case_sensitive: false });
    let expected = run(&search("[", true, false, None)).unwrap_err().to_string();
    assert_eq!(run(&query).unwrap_err().to_string(), expected);
    query.source = QuerySource::Folder(archive.root());
    assert_eq!(run(&query).unwrap_err().to_string(), expected);
    let search = Query::new(search("Menu", false, false, None).source, Some(query.filter));
    let result = run(&search).unwrap();
    assert_eq!(result.matched_folders.collect(&archive, 0), Some(vec![]));
    assert_eq!(display_paths(&archive, result), ["natives/UI/Menu.msg.1"]);
}

/// Folders that only lead to one another, beside one with files of its own.
fn chained() -> (TempDir, Archive) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.pak");
    let names = ["natives/a/b/c/one.tex.1", "natives/a/b/c/two.msg.1", "natives/d/ch00_body.mesh.1", "natives/d/body.mesh.1", "natives/d/old_body.mesh.1"];
    write_pak(&base, &names.map(|name| (name, b"x".as_slice())));
    let archive = Archive::open_with_list(&[base], Some(&mut names.join("\n").as_bytes())).unwrap();
    (dir, archive)
}

#[test]
fn folders_holding_only_one_another_are_one_row() {
    let (_dir, archive) = chained();
    let id = |path| archive.resolve(path).unwrap();
    let (natives, a, c) = (id("natives"), id("natives/a"), id("natives/a/b/c"));
    let query = Query::new(QuerySource::Folder(natives), None).with_expanded(vec![c]);
    let result = archive.query(&query, SortKey::Name, false).unwrap();
    assert_eq!(result.nodes, [c, id("natives/a/b/c/one.tex.1"), id("natives/a/b/c/two.msg.1"), id("natives/d")]);
    assert_eq!(result.depths, [0, 1, 1, 0]);
    assert_eq!(archive.chain_name(result.chains[&c], c), "a / b / c");
    assert_eq!(archive.find_rows(&result.nodes, &result.chains, "a / b", 10), (vec![0], 1));
    // Going up from inside the chain lands where its row is.
    assert_eq!(archive.folder_above(c), Some(natives));
    assert_eq!(archive.listed_as(a), c);

    // What a filter leaves decides: only `d` is left in `natives`.
    let left = archive.query(&filtered(QuerySource::Folder(archive.root()), "body"), SortKey::Name, false).unwrap();
    assert_eq!(left.nodes, [id("natives/d")]);
}

#[test]
fn files_are_found_by_parts_of_their_names_best_first() {
    let (_dir, archive) = chained();
    let find = |text| archive.find_files(text, 10).iter().map(|&id| archive.path(id)).collect::<Vec<_>>();
    assert_eq!(find("BODY"), ["natives/d/body.mesh.1", "natives/d/old_body.mesh.1", "natives/d/ch00_body.mesh.1"]
        .map(str::to_owned));
    assert_eq!(find("mesh ch00"), ["natives/d/ch00_body.mesh.1"]);
    assert_eq!(find("c0by"), ["natives/d/ch00_body.mesh.1"]);
    assert_eq!(find("b/c two"), ["natives/a/b/c/two.msg.1"]);
    assert_eq!(archive.find_files("body", 1).len(), 1);
    assert!(find(" ").is_empty());
}
