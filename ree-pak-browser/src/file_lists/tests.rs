use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use flate2::{Compression, write::GzEncoder};

use super::*;
use crate::{Archive, discover};

/// Handles one connection per scripted reply and observes the request before responding.
fn server<F>(count: usize, mut reply: F) -> (Url, thread::JoinHandle<()>)
where
    F: FnMut(usize, String, TcpStream) + Send + 'static,
{
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file.list", socket.local_addr().unwrap())
        .parse()
        .unwrap();
    let thread = thread::spawn(move || {
        socket.set_nonblocking(true).unwrap();
        for i in 0..count {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match socket.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let start = request.len();
                let got = reader.read_line(&mut request).unwrap();
                if got == 0 || &request[start..] == "\r\n" {
                    break;
                }
            }
            reply(i, request.to_ascii_lowercase(), stream);
        }
    });
    (url, thread)
}

fn body(list: &ReadyList) -> String {
    list.read(|reader| {
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        text
    })
    .unwrap()
}

fn fixed(mut stream: TcpStream, etag: &str, data: &[u8]) {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: {etag}\r\nContent-Length: {}\r\n\r\n",
        data.len()
    )
    .unwrap();
    stream.write_all(data).unwrap();
}

#[tokio::test]
async fn reuses_a_304_and_retries_unconditionally_if_the_body_disappeared() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let (url, server) = server(4, move |n, request, mut stream| match n {
        0 => fixed(stream, "\"first\"", b"first.file\n"),
        1 | 2 => {
            assert!(request.contains("if-none-match: \"first\""));
            if n == 2 {
                let entry = fs::read_dir(&root)
                    .unwrap()
                    .map(Result::unwrap)
                    .find(|file| file.path().extension().is_some_and(|ext| ext == "cache"))
                    .unwrap();
                fs::remove_file(entry.path()).unwrap();
            }
            stream
                .write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
        _ => {
            assert!(!request.contains("if-none-match"));
            fixed(stream, "\"second\"", b"second.file\n");
        }
    });
    let lists = FileLists::new(dir.path().to_owned()).unwrap();
    let cancel = CancellationToken::new();
    let progress = Progress::default();

    let first = lists
        .fetch(url.as_str(), false, &cancel, &progress)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body(&first), "first.file\n");
    drop(first);
    assert!(
        lists
            .fetch(url.as_str(), true, &cancel, &progress)
            .await
            .unwrap()
            .is_none()
    );
    let second = lists
        .fetch(url.as_str(), true, &cancel, &progress)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body(&second), "second.file\n");
    server.join().unwrap();
}

#[tokio::test]
async fn gzip_progress_is_decoded_and_a_truncated_update_preserves_the_old_file() {
    let text = b"natives/first.file\nnatives/second.file\n";
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(text).unwrap();
    let gzip = gzip.finish().unwrap();
    let (url, server) = server(3, move |n, _, mut stream| {
        if n == 0 {
            write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\nETag: \"old\"\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", gzip.len()).unwrap();
            stream.write_all(&gzip).unwrap();
        } else if n == 1 {
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 99\r\n\r\npartial\n")
                .unwrap();
        } else {
            fixed(stream, "\"new\"", b"new.file\n");
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let lists = FileLists::new(dir.path().to_owned()).unwrap();
    let cancel = CancellationToken::new();
    let progress = Progress::default();
    let old = lists
        .fetch(url.as_str(), false, &cancel, &progress)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(body(&old).as_bytes(), text);
    assert_eq!(progress.status(), (text.len() as u64, None));
    assert!(
        lists
            .fetch(url.as_str(), true, &cancel, &Progress::default())
            .await
            .is_err()
    );
    assert_eq!(
        body(
            &lists
                .fetch(url.as_str(), false, &cancel, &Progress::default())
                .await
                .unwrap()
                .unwrap()
        )
        .as_bytes(),
        text
    );

    let new = lists
        .fetch(url.as_str(), true, &cancel, &Progress::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body(&new), "new.file\n");
    assert_eq!(new.choice_id, old.choice_id);
    server.join().unwrap();
}

#[tokio::test]
async fn cancelling_a_stalled_transfer_leaves_no_published_cache() {
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let (url, server) = server(1, move |_, _, mut stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 99\r\n\r\npartial\n")
            .unwrap();
        finished_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let lists = FileLists::new(dir.path().to_owned()).unwrap();
    let cancel = CancellationToken::new();
    let progress = Progress::default();
    let start = Instant::now();
    let (outcome, ()) = tokio::join!(lists.fetch(url.as_str(), false, &cancel, &progress), async {
        while progress.status().0 == 0 && start.elapsed() < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel.cancel();
    });
    finished_tx.send(()).unwrap();
    server.join().unwrap();

    assert!(progress.status().0 > 0);
    assert!(matches!(outcome, Err(Error::Cancelled)));
    assert!(lists.cache.cached("list", &url).is_none());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1); // Only the stable lock file.
}

#[tokio::test]
async fn concurrent_cache_first_loads_share_one_writer() {
    let (url, server) = server(1, |_, _, stream| fixed(stream, "\"one\"", b"a.file\n"));
    let dir = tempfile::tempdir().unwrap();
    let lists = FileLists::new(dir.path().to_owned()).unwrap();
    let cancel = CancellationToken::new();
    let first = Progress::default();
    let second = Progress::default();
    let (one, two) = tokio::join!(
        lists.fetch(url.as_str(), false, &cancel, &first),
        lists.fetch(url.as_str(), false, &cancel, &second),
    );

    assert_eq!(body(&one.unwrap().unwrap()), "a.file\n");
    assert_eq!(body(&two.unwrap().unwrap()), "a.file\n");
    server.join().unwrap();
}

/// Run explicitly against an installed DD2 and the live Content Editor catalog.
#[tokio::test]
#[ignore = "requires REE_PAK_DD2_DIR and GitHub access"]
async fn dd2_cold_open_download_and_apply() {
    let root = PathBuf::from(std::env::var_os("REE_PAK_DD2_DIR").expect("set REE_PAK_DD2_DIR"));
    let temporary = tempfile::tempdir().unwrap();
    let lists = FileLists::new(temporary.path().to_owned()).unwrap();
    let start = Instant::now();
    let paks = discover(&[root]).unwrap();
    let archive = Archive::open_with_list(&paks, None).unwrap();
    let open = start.elapsed();

    let catalog = lists.catalog(true).await;
    let choice = catalog
        .games
        .iter()
        .find(|game| game.key == "dd2")
        .unwrap()
        .choices
        .first()
        .unwrap();
    let indexed = start.elapsed();
    let progress = Progress::default();
    let ready = lists
        .fetch(&choice.id, false, &CancellationToken::new(), &progress)
        .await
        .unwrap()
        .unwrap();
    let fetched = start.elapsed();

    let named = ready.read(|reader| archive.with_file_list(reader)).unwrap().unwrap();
    let applied = start.elapsed();
    let (known, total) = named.naming_coverage();
    println!(
        "DD2: {} paks, {total} winning entries, {known} named, {} decoded bytes",
        paks.len(),
        progress.status().0
    );
    println!(
        "cold open {} ms, index {} ms, list download {} ms, apply {} ms, total {} ms",
        open.as_millis(),
        (indexed - open).as_millis(),
        (fetched - indexed).as_millis(),
        (applied - fetched).as_millis(),
        applied.as_millis()
    );
    assert!(known > 300_000 && total >= known);
}

#[tokio::test]
async fn refreshing_catalogs_keeps_a_failing_sources_last_valid_index() {
    let (ours, ours_server) = server(2, |n, _, mut stream| {
        if n == 0 {
            fixed(stream, "\"ours\"", include_bytes!("fixtures/our-index.json"));
        } else {
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let (editor, editor_server) = server(2, |n, request, mut stream| {
        if n == 0 {
            fixed(stream, "\"editor\"", include_bytes!("fixtures/content-editor.json"));
        } else {
            assert!(request.contains("if-none-match: \"editor\""));
            stream
                .write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")
                .unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let lists = FileLists::with_sources(dir.path().to_owned(), ours, editor).unwrap();

    let first = lists.catalog(false).await;
    assert!(
        first
            .sources
            .iter()
            .all(|source| source.state == SourceAvailability::Live)
    );
    let refreshed = lists.catalog(true).await;
    assert_eq!(refreshed.sources[0].state, SourceAvailability::Cached);
    assert!(
        refreshed.sources[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("503"))
    );
    assert_eq!(refreshed.sources[1].state, SourceAvailability::Live);
    let wilds = refreshed.games.iter().find(|game| game.key == "mhwilds").unwrap();
    assert_eq!(wilds.choices.len(), 2);
    assert_eq!(wilds.choices[0].source, Source::Ours);
    ours_server.join().unwrap();
    editor_server.join().unwrap();
}

#[tokio::test]
async fn clearing_the_cache_keeps_the_list_in_use_and_the_catalogs() {
    let (kept_url, kept_server) = server(1, |_, _, stream| fixed(stream, "\"a\"", b"kept.file\n"));
    let (other_url, other_server) = server(1, |_, _, stream| fixed(stream, "\"b\"", b"other/file/with/a/longer/path\n"));
    let dir = tempfile::tempdir().unwrap();
    let lists = FileLists::new(dir.path().to_owned()).unwrap();
    let cancel = CancellationToken::new();
    let kept = lists.fetch(kept_url.as_str(), false, &cancel, &Progress::default()).await.unwrap().unwrap();
    drop(lists.fetch(other_url.as_str(), false, &cancel, &Progress::default()).await.unwrap());
    kept_server.join().unwrap();
    other_server.join().unwrap();
    let index = dir.path().join("index-0.cache");
    fs::write(&index, b"{}").unwrap();

    let before = lists.cache_size();
    let freed = lists.clear_cache(&[kept_url.as_str()], None);

    assert!(freed > 0);
    assert_eq!(lists.cache_size(), before - freed);
    assert_eq!(body(&kept), "kept.file\n");
    assert!(index.is_file());
    assert_eq!(lists.clear_cache(&[kept_url.as_str()], None), 0);
}

#[tokio::test]
async fn types_replace_a_broken_download_and_count_as_cache() {
    let types = br#"{"1": {"name": "a.B", "crc": "2", "fields": []}}"#;
    let enums = br#"{"a.C": []}"#;
    let (url, server) = server(6, move |n, request, stream| {
        if n == 0 {
            return fixed(stream, "\"index\"", br#"{"resources": {"oni2": {"RszPatchFiles": ["https://a.b/rszo2.json"]}}}"#);
        }
        let file = if n == 3 || n == 5 { "/enums/o2_enums.json" } else { "/dumps/rszo2.json" };
        assert!(request.contains(file), "{n}: {request}");
        assert!(!request.contains("if-none-match"));
        match n {
            1 => fixed(stream, "\"pointer\"", b"version https://git-lfs.github.com/spec/v1\n"),
            2 => fixed(stream, "\"broken\"", b"{\"1\": 5}"),
            // Types without names serve as well.
            3 => fixed(stream, "\"pointer\"", b"version"),
            4 => fixed(stream, "\"types\"", types),
            _ => fixed(stream, "\"enums\"", enums),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut lists = FileLists::with_sources(dir.path().to_owned(), url.clone(), url.clone()).unwrap();
    lists.data = url;
    assert!(lists.types_url("oni2").is_none());
    lists.catalog(false).await;
    let (cancel, progress) = (CancellationToken::new(), Progress::default());

    assert!(matches!(lists.fetch_types("oni2", &cancel, &progress).await, Err(Error::NotTypes)));
    assert!(!lists.has_types("oni2"));
    assert!(lists.fetch_types("oni2", &cancel, &progress).await.unwrap());
    assert!(lists.types("oni2").is_none() && !lists.has_types("oni2"));
    assert!(lists.fetch_types("oni2", &cancel, &progress).await.unwrap());
    assert!(lists.types("oni2").is_some());
    server.join().unwrap();

    assert!(lists.cache_size() > 0);
    assert_eq!(lists.clear_cache(&[], Some("oni2")), 0);
    assert!(lists.clear_cache(&[], None) > 0 && !lists.has_types("oni2"));
}

#[tokio::test]
async fn a_bundled_copy_serves_at_first_and_whenever_the_origin_is_down() {
    let down = |mut stream: TcpStream| write!(stream, "HTTP/1.1 503 Down\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
    let (url, server) = server(3, move |n, request, stream| match n {
        // It is asked with the validator the copy came with.
        0 => {
            assert!(request.contains("if-none-match: \"1\""), "{request}");
            fixed(stream, "\"2\"", b"natives/origin.tex\n");
        }
        _ => down(stream),
    });
    let (cache, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let bundle = |etag: u8, content: &str| {
        fs::write(data.path().join(format!("{etag}.zst")), zstd::encode_all(content.as_bytes(), 3).unwrap()).unwrap();
        let index = serde_json::json!({"files": {url.as_str(): {"file": format!("{etag}.zst"), "etag": format!("\"{etag}\""), "size": 1}}});
        fs::write(data.path().join("index.json"), index.to_string()).unwrap();
    };
    let mut lists = FileLists::new(cache.path().to_owned()).unwrap();
    lists.bundled = Some(data.path().to_owned());
    let (cancel, progress) = (CancellationToken::new(), Progress::default());
    let id = url.as_str();

    bundle(1, "natives/bundled.tex\n");
    let list = lists.fetch(id, false, &cancel, &progress).await.unwrap().unwrap();
    assert_eq!(body(&list), "natives/bundled.tex\n");
    let list = lists.fetch(id, true, &cancel, &progress).await.unwrap().unwrap();
    assert_eq!(body(&list), "natives/origin.tex\n");

    // The origin is down: its newer body is not given up for the copy.
    assert!(lists.fetch(id, true, &cancel, &progress).await.unwrap().is_none());
    lists.follow_bundle();
    let list = lists.fetch(id, false, &cancel, &progress).await.unwrap().unwrap();
    assert_eq!(body(&list), "natives/bundled.tex\n");

    bundle(3, "natives/newer.tex\n");
    lists.follow_bundle();
    let list = lists.fetch(id, false, &cancel, &progress).await.unwrap().unwrap();
    assert_eq!(body(&list), "natives/newer.tex\n");

    lists.bundled = None;
    assert!(lists.fetch(id, true, &cancel, &progress).await.is_err());
    server.join().unwrap();
}
