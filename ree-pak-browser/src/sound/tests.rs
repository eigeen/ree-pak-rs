use super::*;
use crate::archive::tests::write_pak;
use std::fs;

fn open(dir: &Path, name: &str, data: &[u8]) -> io::Result<Bank> {
    let pak = dir.join("test.pak");
    write_pak(&pak, &[(name, data)]);
    let names = ree_pak_core::FileNameTable::from_list([name]).unwrap();
    let a = Arc::new(Archive::open(&[pak], Some(&names)).unwrap());
    let id = a.resolve(name).unwrap();
    Bank::open(a, id, &ExportProgress::default())
}
#[test]
fn language_variants_sparse_reads_and_duplicate_picks() {
    let t = tempfile::tempdir().unwrap();
    let mut bytes = b"AKPK".to_vec();
    let tail = 1 << 20;
    for v in [68u32, 0, 4, 0, 44, 0, 0, 2, 7, 1, 3, 76, 1, 7, 1, 3, tail, 2] {
        bytes.extend(v.to_le_bytes())
    }
    bytes.extend(b"abc");
    bytes.resize(tail as usize, 0);
    bytes.extend(b"xyz");
    let bank = Arc::new(open(t.path(), "voice.spck.1.X64", &bytes).unwrap());
    let p = ExportProgress::default();
    let mut stream = bank.stream().unwrap();
    let rows = index(&mut stream, bytes.len() as u64, &p).unwrap();
    assert_eq!(stream.read, 76);
    assert_eq!((rows[0].language_id, rows[1].language_id), (Some(1), Some(2)));
    for row in &rows {
        stream.extract(row, t.path(), &p).unwrap();
    }
    assert_eq!(stream.read, 82);
    drop(stream);
    let (mut outputs, job) = bank.export(vec![1, 0, 1], t.path(), None).unwrap();
    let mut report = outputs.decide(&[], &[], &p).unwrap();
    job.run(&outputs, &p, &mut report);
    assert_eq!(report.files, 2);
    assert_eq!(fs::read(&outputs.files[0].path).unwrap(), b"abc");
    assert_eq!(fs::read(&outputs.files[1].path).unwrap(), b"xyz");
}
#[test]
fn didx_offsets_are_relative_to_data_and_must_fit() {
    let t = tempfile::tempdir().unwrap();
    let mut bank = b"BKHD\0\0\0\0DIDX".to_vec();
    for n in [12u32, 42, 2, 4] {
        bank.extend(n.to_le_bytes())
    }
    bank.extend(b"DATA\x06\0\0\0__WEM!");
    {
        let b = open(t.path(), "test.bnk", &bank).unwrap();
        let temp = b
            .stream()
            .unwrap()
            .extract(&b.entries[0], t.path(), &ExportProgress::default())
            .unwrap();
        assert_eq!(fs::read(temp.path()).unwrap(), b"WEM!");
    }
    bank[24] = 5;
    assert!(open(t.path(), "test.bnk", &bank).is_err());
}
#[cfg(windows)]
#[test]
fn cancel_decoder_reaps_process_and_drops_staged_files() {
    let t = tempfile::tempdir().unwrap();
    let p = ExportProgress::default();
    let marker = t.path().join("pid");
    let cli = t.path().join("decoder.cmd");
    // The batch file runs in cmd itself. Record that PID after writing partial output.
    fs::write(&cli,r#"@echo off
echo incomplete > "%~3"
pwsh -NoProfile -Command "(Get-CimInstance Win32_Process -Filter ('ProcessId=' + $PID)).ParentProcessId | Set-Content pid"
for /L %%i in (1,1,100000000) do rem waiting
"#).unwrap();
    thread::scope(|s| {
        let task = s.spawn(|| tool::decode(&cli, &t.path().join("sample.wem"), t.path(), &p));
        for _ in 0..200 {
            if fs::read_to_string(&marker).is_ok_and(|s| !s.trim().is_empty()) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(25));
        }
        p.cancel();
        assert!(task.join().unwrap().is_err());
    });
    let pid = fs::read_to_string(&marker).unwrap();
    assert!(
        std::process::Command::new("pwsh")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "if(Get-Process -Id {} -ErrorAction SilentlyContinue){{exit 1}}",
                    pid.trim()
                )
            ])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2);
}

#[test]
fn repair_incomplete_install_and_replace_previous_version() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::create_dir(root.join("vgmstream")).unwrap();
    fs::write(root.join("vgmstream/old.dll"), b"old").unwrap();
    for content in ["first", "second"] {
        let stage = tempfile::tempdir_in(root).unwrap();
        fs::write(stage.path().join(tool::executable(root).file_name().unwrap()), content).unwrap();
        tool::publish(root, stage.path()).unwrap();
        assert_eq!(fs::read(tool::executable(root)).unwrap(), content.as_bytes());
    }
    assert!(!root.join("vgmstream/old.dll").exists());
}

#[test]
fn metadata_only_bank_has_no_entries() {
    let t = tempfile::tempdir().unwrap();
    assert!(open(t.path(), "empty.bnk", b"BKHD\0\0\0\0").unwrap().entries.is_empty());
}
#[test]
fn clear_removes_orphaned_stages_and_skips_active_files() {
    let cache = tempfile::tempdir().unwrap();
    let dir = cache.path();
    let key = "a".repeat(64);
    let stage = dir.join(format!(".tmp-{key}-partial"));
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("partial.wav"), b"partial").unwrap();
    fs::write(dir.join(".tmp-crash"), b"old").unwrap();
    fs::write(dir.join(format!("{key}.lock")), b"").unwrap();
    let busy = dir.join(format!("{}.wav", "b".repeat(64)));
    fs::write(&busy, b"busy").unwrap();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let player = File::options().read(true).share_mode(1).open(&busy).unwrap();
        assert_eq!(cache_bytes(dir, true).unwrap(), 10);
        drop(player);
        assert_eq!(cache_bytes(dir, true).unwrap(), 4);
    }
    #[cfg(not(windows))]
    assert_eq!(cache_bytes(dir, true).unwrap(), 14);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn batch_isolates_same_named_banks_and_scans_conflicts_once() {
    let t = tempfile::tempdir().unwrap();
    let pak = t.path().join("batch.pak");
    let names = ["one/same.bnk.2", "two/same.bnk.2"];
    let mut bank = b"BKHD\0\0\0\0DIDX".to_vec();
    for n in [12u32, 42, 0, 4] {
        bank.extend(n.to_le_bytes());
    }
    bank.extend(b"DATA\x04\0\0\0WEM!");
    write_pak(&pak, &[(names[0], &bank), (names[1], &bank)]);
    let list = ree_pak_core::FileNameTable::from_list(names).unwrap();
    let a = Arc::new(Archive::open(&[pak], Some(&list)).unwrap());
    let p = ExportProgress::default();
    let ids = names.map(|n| a.resolve(n).unwrap()).to_vec();
    let (mut outputs, jobs) = AudioExport::batch(a, ids, t.path(), None, &p).unwrap();
    assert_ne!(outputs.files[0].path.parent(), outputs.files[1].path.parent());
    let first = &outputs.files[0].path;
    fs::create_dir(first.parent().unwrap()).unwrap();
    fs::write(first, b"keep").unwrap();
    let conflicts = outputs.scan(&p).unwrap();
    assert_eq!(conflicts.len(), 1);
    let mut report = outputs.decide(&conflicts, &[0], &p).unwrap();
    AudioExport::run_batch(&jobs, &outputs, &p, &mut report);
    assert_eq!((report.files, report.skipped), (1, 1));
    assert_eq!(fs::read(&outputs.files[0].path).unwrap(), b"keep");
    assert_eq!(fs::read(&outputs.files[1].path).unwrap(), b"WEM!");
}
