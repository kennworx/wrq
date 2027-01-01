#[test]
fn startup_falls_back_to_image_when_all_volume_versions_are_too_old() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    let schema = wrq_manager::LEDGER_SCHEMA;
    db.pragma_update(None, "user_version", schema).unwrap();
    let original = fs::read(dir.path().join("state.sqlite")).unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 23");
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains(&format!(
        "version 1.0.0 skipped: ledger_schema 1 is older than the ledger's {schema}; running image"
    )));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        schema
    );
    assert_eq!(fs::read(dir.path().join("state.sqlite")).unwrap(), original);
}

#[test]
fn image_refuses_legacy_ledger_without_staging_or_checkpointing() {
    for version in [21, 22] {
        assert_ledger_refused(version);
    }
}

fn assert_ledger_refused(version: u32) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join("state.sqlite");
    let wal = root.join("state.sqlite-wal");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.set_db_config(
        rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
        true,
    )
    .unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE jobs(id);")
        .unwrap();
    db.pragma_update(None, "user_version", version).unwrap();
    drop(db);
    let original = fs::read(&path).unwrap();
    let frames = fs::read(&wal).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains(&format!("ledger schema {version} is not supported")),
        "{error}"
    );
    assert!(!root.join("backup-pre-schema-1").exists());
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(fs::read(wal).unwrap(), frames);
}

#[test]
fn incompatible_database_does_not_mark_the_volume_build_failed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE sqliteBackup(id)").unwrap();
    version(root, "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 23");
    let build = root.join("versions/2.0.0");
    fs::write(
        build.join("manifest.toml"),
        format!(
            "version = '2.0.0'\nprotocol = {}\nledger_schema = {}\n",
            wrq_core::PROTOCOL_VERSION,
            wrq_manager::LEDGER_SCHEMA
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("ledger schema 0 is not supported"));
    assert!(!build.join("failed").exists());
}

#[test]
fn ledger_that_cannot_be_opened_does_not_start_a_candidate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(dir.path().join("state.sqlite")).unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 23");
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot read ledger"));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}

#[test]
fn unreadable_ledger_stops_without_starting_a_candidate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("state.sqlite"), "not a database").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 23");
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot read ledger schema"));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}

#[test]
fn startup_uses_the_newest_compatible_volume_version_before_reading_config() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 11");
    version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; printf '%s\\n' \"$@\"; exit 37",
    );
    version(dir.path(), "3.0.0", u32::MAX, "exit 33");
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args([
            "serve",
            "--config",
            "not-read-by-launcher",
            "--host",
            "fixture",
        ])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "serve\n--config\nnot-read-by-launcher\n--host\nfixture\n"
    );
    assert!(!dir.path().join("state.sqlite").exists());
}

#[test]
fn launcher_crash_loop_starts_only_the_previous_good_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    pin_aware_version(
        dir.path(),
        "0.5.0",
        wrq_core::PROTOCOL_VERSION,
        "echo oldest; exit 1",
    );
    pin_aware_version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; echo old",
    );
    pin_aware_version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "echo 'unknown field may_borrow_tla' >&2; exit 1",
    );
    history(&["1.0.0"], "", 0).save(dir.path()).unwrap();
    for attempt in 1..=4 {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", dir.path())
            .env("WRQ_READY_SECS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(u8::from(attempt < 3).into()),
            "{stderr}"
        );
        if attempt >= 3 {
            assert_eq!(output.stdout, b"old\n");
        }
    }
    assert!(fs::read_to_string(dir.path().join("versions/2.0.0/failed"))
        .unwrap()
        .contains("may_borrow_tla"));
}

#[test]
fn watchdog_exclusion_of_committed_predecessor_tries_the_image() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    pin_aware_version(root, "3.0.0", wrq_core::PROTOCOL_VERSION, "exit 13");
    pin_aware_version(root, "1.0.0", wrq_core::PROTOCOL_VERSION, "sleep 5");
    fs::write(root.join("versions/3.0.0/failed"), "fallback committed\n").unwrap();
    let mut fallback = history(&["1.0.0"], "", 0);
    fallback.fallback = Some(decision("3.0.0", "1.0.0", "fallback committed", "3.0.0"));
    fallback.save(root).unwrap();
    for _ in 0..2 {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .env("WRQ_READY_STALL_SECS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("from the runner image"), "{stderr}");
        assert!(
            !stderr.contains("committed fallback could not start"),
            "{stderr}"
        );
        assert!(fs::read_to_string(root.join("versions/1.0.0/failed"))
            .unwrap()
            .contains("no startup progress"));
    }
}

#[test]
fn a_probe_failure_after_commit_does_not_start_an_unproven_build() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    pin_aware_version(root, "3.0.0", protocol, "exit 13");
    pin_aware_version(root, "2.0.0", protocol, "ready; echo unproven");
    version(
        root,
        "1.0.0",
        protocol,
        &format!(
            r#"
if [ "$1" = version ]; then
    if [ -f "$WRQ_ROOT/probed" ]; then exit 1; fi
    touch "$WRQ_ROOT/probed"
    printf '%s\n' '{{"protocol":{protocol},"ledger_schema":1,"retention_pins":true}}'
    exit 0
fi
ready; echo known-good
"#
        ),
    );
    history(&["1.0.0"], "3.0.0", 2).save(root).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(70), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(
        stderr.contains("committed fallback could not start"),
        "{stderr}"
    );
    assert!(root.join("versions/3.0.0/failed").is_file());
    fs::remove_file(root.join("probed")).unwrap();
    assert_eq!(run().stdout, b"known-good\n");
}
