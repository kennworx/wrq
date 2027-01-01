use super::*;

#[test]
fn state_volume_scan_groups_files_and_ignores_links_and_unrelated_paths() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for (path, bytes) in [
        ("state.sqlite", 1),
        ("state.sqlite-shm", 2),
        ("state.sqlite-wal", 4),
        ("state.sqlite.bak-old", 8),
        ("backup-pre-schema-1/state.sqlite", 16),
        ("backup-deploy/samples.sqlite", 32),
        ("ledger-backups/a/ledger", 64),
        ("attempts/job/log", 128),
        ("attempts/checkpoints/job/part", 256),
        ("archives/tree/file", 512),
        ("archives/tree.tar.gz", 1024),
        ("samples.sqlite", 2048),
        ("samples.sqlite-journal", 4096),
        ("backup-not-a-directory", 8192),
        ("unrelated/ignored", 16384),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![0; bytes]).unwrap();
    }
    std::os::unix::fs::symlink(root.path(), root.path().join("attempts/cycle")).unwrap();
    let found = scan(root.path(), 1000, Duration::from_secs(2));
    assert_eq!(
        found,
        StateVolumeSize {
            database_bytes: 7,
            backups_bytes: 120,
            attempts_bytes: 384,
            archives_bytes: 1536,
            samples_bytes: 6144,
            partial: false,
            incomplete: BTreeMap::new(),
        }
    );
}

#[test]
fn state_volume_scan_reports_partial_instead_of_a_complete_zero() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(root.path().join("state.sqlite"), [0; 9]).unwrap();
    assert!(scan(root.path(), 0, Duration::from_secs(2)).partial);
    let expired = scan(root.path(), 100, Duration::ZERO);
    assert!(expired.partial);
    assert_eq!(expired.incomplete.len(), 5);
    assert!(expired
        .incomplete
        .values()
        .all(|status| status == "unknown"));
    assert!(scan(&root.path().join("missing"), 100, Duration::from_secs(2)).partial);

    let deep = root
        .path()
        .join("attempts")
        .join("d/".repeat(usize::from(DEPTH_LIMIT)));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("log"), [0; 13]).unwrap();
    let bounded = scan(root.path(), 1000, Duration::from_secs(2));
    assert!(bounded.partial);
    assert_eq!(bounded.database_bytes, 9);
    assert_eq!(bounded.incomplete["attempts"], "unknown");
    assert_eq!(bounded.archives_bytes, 0);
}

#[test]
fn state_volume_deadline_prevents_metadata_and_opening_another_directory() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let missing = root.path().join("attempts");
    fs::create_dir(&missing).unwrap();
    let entry = fs::read_dir(root.path()).unwrap().next().unwrap().unwrap();
    fs::remove_dir(&missing).unwrap();
    let mut scan = Scan {
        remaining: 2,
        deadline: Instant::now(),
        bytes: None,
        partial: false,
    };
    // A listed entry and a directory may become ready after the previous call exceeded its deadline.
    scan.listed(&entry, 1).unwrap();
    scan.directory(&missing, 1).unwrap();
    assert!(scan.partial);
}

#[test]
fn state_volume_oversized_attempts_do_not_hide_the_databases_or_archives() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(root.path().join("attempts")).unwrap();
    for n in 0..16 {
        fs::write(root.path().join(format!("attempts/{n}")), [0; 1]).unwrap();
    }
    fs::write(root.path().join("state.sqlite"), [0; 11]).unwrap();
    fs::write(root.path().join("samples.sqlite"), [0; 12]).unwrap();
    fs::create_dir(root.path().join("archives")).unwrap();
    fs::write(root.path().join("archives/tree.tar.gz"), [0; 13]).unwrap();
    fs::create_dir(root.path().join("backup-deploy")).unwrap();
    fs::write(root.path().join("backup-deploy/ledger"), [0; 14]).unwrap();
    let found = scan(root.path(), 8, Duration::from_secs(2));
    assert_eq!(found.database_bytes, 11);
    assert_eq!(found.samples_bytes, 12);
    assert_eq!(found.archives_bytes, 13);
    assert_eq!(found.backups_bytes, 14);
    assert_eq!(found.attempts_bytes, 8);
    assert!(found.partial);
    assert_eq!(
        found.incomplete,
        BTreeMap::from([("attempts".into(), "partial".into())])
    );
}

#[test]
fn state_volume_entry_handles_a_file_removed_after_listing() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    fs::write(&path, [0; 9]).unwrap();
    let entry = fs::read_dir(root.path()).unwrap().next().unwrap().unwrap();
    fs::remove_file(path).unwrap();
    let mut scan = Scan {
        remaining: 1,
        deadline: Instant::now() + Duration::from_secs(2),
        bytes: None,
        partial: false,
    };
    assert_eq!(
        scan.listed(&entry, 1).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(scan.bytes, None);
}

#[test]
fn state_volume_watch_keeps_the_last_scan_until_the_next_interval() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    assert!(runner.state_volume_size().is_none());
    std::fs::write(root.path().join("state.sqlite"), [0; 9]).unwrap();
    runner.poll_state_volume(root.path());

    let mut watch = runner.state_volume.lock().unwrap();
    let started = watch.started.unwrap();
    while !watch.task.as_ref().unwrap().is_finished() {
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::yield_now();
    }
    assert_eq!(
        watch.poll(root.path(), started + INTERVAL / 2),
        INTERVAL / 2
    );
    assert_eq!(watch.latest.as_ref().unwrap().database_bytes, 9);
    assert!(watch.task.is_none());
    assert!(watch.poll(root.path(), started + INTERVAL) < INTERVAL);
    assert_eq!(watch.latest.as_ref().unwrap().database_bytes, 9);
    let task = watch.task.take().unwrap();
    assert_eq!(task.join().unwrap().database_bytes, 9);
}
