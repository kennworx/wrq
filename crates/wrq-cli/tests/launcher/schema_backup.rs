use crate::*;

#[test]
fn schema_backup_is_named_when_the_watchdog_gives_up_the_candidate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE proof(i INTEGER)").unwrap();
    version(
        root,
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        &cooperative(1, "exec sleep 30"),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_STALL_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    let failure = fs::read_to_string(root.join("versions/1.0.0/failed")).unwrap();
    assert!(failure.contains("no startup progress"), "{failure}");
    assert!(failure.contains("backup-pre-schema-1"), "{failure}");
    assert!(failure.contains("not restored"), "{failure}");
}

// r[verify storage.schema-backup]
#[test]
fn schema_backup_keeps_three_and_blocks_start_if_it_cannot_publish() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE proof(i INTEGER)").unwrap();
    version(
        root,
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        &cooperative(1, "exit 41"),
    );
    version(
        root,
        "0.9.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; echo predecessor",
    );
    fs::write(
        root.join("versions/0.9.0/manifest.toml"),
        format!(
            "version='0.9.0'\nprotocol={}\nledger_schema=0\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    // An operator's file is not a managed backup and must not be overwritten.
    let collision = root.join("backup-pre-schema-1");
    fs::write(&collision, "keep me").unwrap();
    let refused = run();
    assert!(refused.status.success());
    assert_eq!(refused.stdout, b"predecessor\n");
    assert!(String::from_utf8_lossy(&refused.stderr).contains("schema raise refused"));
    assert_eq!(fs::read_to_string(&collision).unwrap(), "keep me");
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        0
    );
    fs::remove_file(root.join("versions/1.0.0/failed")).unwrap();
    fs::remove_file(&collision).unwrap();
    fs::create_dir(&collision).unwrap();
    fs::write(collision.join("state.sqlite"), "operator copy").unwrap();
    fs::write(collision.join("notes"), "keep me").unwrap();
    let abandoned = root.join(".pre-schema-abandoned");
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join(".wrq-backup"), "wrq pre-schema backup v1\n").unwrap();
    fs::write(abandoned.join("state.sqlite-journal"), "partial").unwrap();
    let foreign = root.join(".pre-schema-operator");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("notes"), "keep me").unwrap();
    for _ in 0..4 {
        let output = run();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"predecessor\n");
        fs::remove_file(root.join("versions/1.0.0/failed")).unwrap();
    }
    assert_eq!(
        fs::read_to_string(collision.join("notes")).unwrap(),
        "keep me"
    );
    assert_eq!(
        fs::read_to_string(collision.join("state.sqlite")).unwrap(),
        "operator copy"
    );
    assert!(!abandoned.exists());
    assert_eq!(
        fs::read_to_string(foreign.join("notes")).unwrap(),
        "keep me"
    );
    assert!(!root.join("backup-pre-schema-2").exists());
    for n in 3..=5 {
        assert!(root
            .join(format!("backup-pre-schema-{n}/state.sqlite"))
            .is_file());
    }
}

#[test]
fn stop_during_schema_backup_does_not_start_the_candidate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE proof(blob); WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<128) INSERT INTO proof SELECT zeroblob(1048576) FROM n;").unwrap();
    drop(db);
    version(
        root,
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        &cooperative(1, "ready; echo started"),
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = std::time::Instant::now();
    while !fs::read_dir(root).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(".pre-schema-")
            && entry.path().join("state.sqlite").is_file()
    }) {
        if started.elapsed().as_secs() >= 3 {
            let _stopped = child.kill();
            let _reaped = child.wait();
            panic!("did not observe SQLite copying into a staging directory");
        }
        std::thread::yield_now();
    }
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("stopped before starting the candidate")
    );
    assert!(!root.join("backup-pre-schema-1").exists());
}
