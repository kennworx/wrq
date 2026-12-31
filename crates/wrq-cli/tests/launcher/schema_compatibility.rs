use crate::*;

// r[verify storage.schema-selection]
#[test]
fn startup_skips_old_schema_against_a_ledger_with_uncheckpointed_wal() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA user_version=2;
         CREATE TABLE proof(value TEXT); INSERT INTO proof VALUES ('committed in WAL');",
    )
    .unwrap();
    for (name, schema, code) in [
        ("0.9.0", 2, 9),
        ("1.0.0", 3, 11),
        ("2.0.0", 2, 22),
        ("3.0.0", 1, 33),
    ] {
        version(
            dir.path(),
            name,
            wrq_core::PROTOCOL_VERSION,
            &cooperative(schema, &format!(
                "if [ {code} = 11 ]; then test -f \"$WRQ_ROOT/backup-pre-schema-1/state.sqlite\" || exit 99; exit 11; fi; ready; exit {code}"
            )),
        );
        fs::write(
            dir.path().join("versions").join(name).join("manifest.toml"),
            format!(
                "version='{name}'\nprotocol={}\nledger_schema={schema}\n",
                wrq_core::PROTOCOL_VERSION
            ),
        )
        .unwrap();
    }
    for (expected, marker) in [(22, None), (9, Some("2.0.0"))] {
        if let Some(name) = marker {
            fs::write(
                dir.path().join("versions").join(name).join("failed"),
                "test",
            )
            .unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", dir.path())
            .env("WRQ_READY_SECS", "0")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("version 3.0.0 skipped: ledger_schema 1 is older than the ledger's 2"));
        assert!(!dir.path().join("versions/3.0.0/bad").exists());
        let backup = dir.path().join("backup-pre-schema-1/state.sqlite");
        assert_eq!(backup.exists(), marker.is_some());
        if marker.is_some() {
            let snapshot = rusqlite::Connection::open(&backup).unwrap();
            let proof: String = snapshot
                .query_row("SELECT value FROM proof", [], |row| row.get(0))
                .unwrap();
            assert_eq!(proof, "committed in WAL");
        }
    }
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        2
    );
}

// r[verify storage.schema-selection]
#[test]
fn startup_rechecks_schema_after_an_external_commit_during_failed_startup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch("PRAGMA user_version=1;").unwrap();
    for (name, schema, script) in [
        ("1.0.0", 2, "ready; echo safe"),
        ("2.0.0", 1, "echo unsafe; exit 1"),
        (
            "3.0.0",
            2,
            "echo ready; read line; echo refused >&2; exit 1",
        ),
    ] {
        version(
            dir.path(),
            name,
            wrq_core::PROTOCOL_VERSION,
            &cooperative(schema, script),
        );
        fs::write(
            dir.path().join("versions").join(name).join("manifest.toml"),
            format!(
                "version='{name}'\nprotocol={}\nledger_schema={schema}\n",
                wrq_core::PROTOCOL_VERSION
            ),
        )
        .unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    db.execute_batch("PRAGMA user_version=2;").unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"continue\n")
        .unwrap();
    let mut remaining = String::new();
    stdout.read_to_string(&mut remaining).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(remaining, "safe\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "version 2.0.0 skipped: ledger_schema 1 is older than the ledger's 2; running 1.0.0"
    ));
    assert!(!dir.path().join("versions/2.0.0/bad").exists());
    let failure = fs::read_to_string(dir.path().join("versions/3.0.0/failed")).unwrap();
    assert!(failure.contains("backup-pre-schema-1"));
    assert!(failure.contains("not restored"));
}

#[test]
fn marker_write_failure_skips_a_legacy_volume_fallback() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    let protocol = wrq_core::PROTOCOL_VERSION;
    let schema = wrq_manager::LEDGER_SCHEMA;
    db.pragma_update(None, "user_version", schema).unwrap();
    for (name, version_schema) in [("1.0.0", schema), ("2.0.0", schema + 1)] {
        version(root, name, protocol, "ready; echo volume candidate started");
        fs::write(
            root.join("versions").join(name).join("manifest.toml"),
            format!("version='{name}'\nprotocol={protocol}\nledger_schema={version_schema}\n"),
        )
        .unwrap();
    }
    fs::write(root.join("backup-pre-schema-1"), "operator file").unwrap();
    std::os::unix::fs::symlink("missing", root.join("versions/2.0.0/failed")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"");
    assert!(String::from_utf8_lossy(&output.stderr).contains("using only the image fallback"));
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        schema
    );
}
