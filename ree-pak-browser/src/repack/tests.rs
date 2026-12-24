use super::*;
use std::fs;
fn write(plan: Plan, out: &Path, skip: &[u32]) -> PathBuf {
    let p = ExportProgress::default();
    let (mut outputs, groups) = plan.freeze(out, &plan.choices()).unwrap();
    let found = outputs.scan(&p).unwrap();
    let mut r = outputs.decide(&found, skip, &p).unwrap();
    Pack {
        plan: Arc::new(plan),
        groups,
    }
    .run(&outputs, &p, &mut r);
    assert_eq!(r.files, 1);
    outputs.files[0].path.clone()
}
#[test]
fn scoped_choices_survive_an_abandoned_job() {
    let t = tempfile::tempdir().unwrap();
    let paths = ["a", "b"].map(|name| {
        let dir = t.path().join(name);
        fs::create_dir_all(dir.join("natives/STM/sub")).unwrap();
        for sub in ["", "sub/"] {
            fs::write(dir.join(format!("natives/STM/{sub}00000000000000FF.tex.2")), name).unwrap();
        }
        dir
    });
    let p = ExportProgress::default();
    let plan = Arc::new(Plan::build(&paths, false, true, &p).unwrap());
    assert_eq!(plan.conflicts.len(), 2);
    let mut chosen = plan.choices();
    let (_, groups) = plan.freeze(t.path(), &chosen).unwrap();
    let old = Pack {
        plan: plan.clone(),
        groups,
    };
    chosen[0] = Some(plan.conflicts[0].candidates[0]);
    chosen[1] = None;
    let (_, new) = plan.freeze(t.path(), &chosen).unwrap();
    assert_eq!(old.groups, vec![vec![1], vec![3]]);
    assert_eq!(new, vec![vec![0]]);
    let merged = Plan::build(&paths, true, true, &p).unwrap();
    let (outputs, groups) = merged.freeze(t.path(), &merged.choices()).unwrap();
    assert_eq!(outputs.files[0].name, "a.pak");
    assert_eq!(groups, vec![vec![3]]);
}
#[test]
fn canonical_sources_and_root_detection() {
    let t = tempfile::tempdir().unwrap();
    let a = t.path().join("a");
    fs::create_dir_all(a.join("natives/STM")).unwrap();
    fs::write(a.join("natives/STM/test"), b"x").unwrap();
    let p = ExportProgress::default();
    let plan = Plan::build(&[a.clone(), a.join(".")], false, false, &p).unwrap();
    assert_eq!(plan.items.len(), 1);
    assert_eq!(plan.items[0].hash, "natives/STM/test".hash_mixed());
    fs::create_dir_all(a.join("other/natives/STM")).unwrap();
    assert!(Plan::build(&[a], true, false, &p).is_err());
}
#[test]
fn cancel_during_first_entry_discards_partial_pak() {
    use std::sync::atomic::Ordering::Relaxed;
    let t = tempfile::tempdir().unwrap();
    let folder = t.path().join("input");
    fs::create_dir(&folder).unwrap();
    let size = 128 << 20;
    File::create(folder.join("a")).unwrap().set_len(size).unwrap();
    fs::write(folder.join("b"), b"pending").unwrap();
    let p = ExportProgress::default();
    let plan = Plan::build(&[folder], true, false, &p).unwrap();
    let (mut outputs, groups) = plan.freeze(t.path(), &[]).unwrap();
    let mut report = outputs.decide(&[], &[], &p).unwrap();
    let pack = Pack {
        plan: Arc::new(plan),
        groups,
    };
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| pack.run(&outputs, &p, &mut report));
        while p.bytes_done.load(Relaxed) == 0 && !worker.is_finished() {
            std::thread::yield_now();
        }
        p.cancel();
        worker.join().unwrap();
    });
    assert!((1..size).contains(&p.bytes_done.load(Relaxed)));
    assert_eq!((report.files, report.failed_count), (0, 0));
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 1);
}
#[test]
fn late_target_and_truncated_input_never_replace_the_destination() {
    let t = tempfile::tempdir().unwrap();
    let folder = t.path().join("input");
    fs::create_dir(&folder).unwrap();
    let file = folder.join("a");
    fs::write(&file, b"before").unwrap();
    let p = ExportProgress::default();
    let plan = Plan::build(&[folder], true, false, &p).unwrap();
    let (mut outputs, groups) = plan.freeze(t.path(), &[]).unwrap();
    let found = outputs.scan(&p).unwrap();
    let target = outputs.files[0].path.clone();
    fs::write(&target, b"keep").unwrap();
    let mut report = outputs.decide(&found, &[], &p).unwrap();
    let job = Pack {
        plan: Arc::new(plan),
        groups,
    };
    job.run(&outputs, &p, &mut report);
    assert_eq!(report.failed_count, 1);
    fs::write(&file, b"x").unwrap();
    let found = outputs.scan(&p).unwrap();
    let mut report = outputs.decide(&found, &[], &p).unwrap();
    job.run(&outputs, &p, &mut report);
    assert_eq!(report.failed_count, 1);
    assert_eq!(fs::read(target).unwrap(), b"keep");
    assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2);
}

#[test]
fn repack_preserves_internally_compressed_texture_payload() {
    let t = tempfile::tempdir().unwrap();
    let folder = t.path().join("input");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a.tex"), b"payload").unwrap();
    let p = ExportProgress::default();
    let input = write(Plan::build(&[folder], false, false, &p).unwrap(), t.path(), &[]);
    let mut bytes = fs::read(&input).unwrap();
    // V2 entry after a 16-byte header. Asset size differs from stored length.
    bytes[40..48].copy_from_slice(&1024u64.to_le_bytes());
    fs::write(&input, bytes).unwrap();
    let plan = Plan::build(&[input.clone()], false, false, &p).unwrap();
    assert!(plan.freeze(t.path(), &[]).is_err());
    let out = write(Plan::build(&[input], true, false, &p).unwrap(), t.path(), &[]);
    assert!(out.file_name().unwrap().to_str().unwrap().starts_with("merged-"));
    let a = crate::Archive::open(&[out], None).unwrap();
    let mut content = vec![];
    a.reader(a.node_of_hash("input/a.tex".hash_mixed()).unwrap())
        .unwrap()
        .read_to_end(&mut content)
        .unwrap();
    assert_eq!(content, b"payload");
}
