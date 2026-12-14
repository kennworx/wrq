//! The image's startup launcher, against a disposable state volume.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their call site"
)]
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

fn version(root: &std::path::Path, name: &str, protocol: u32, script: &str) {
    let path = root.join("versions").join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("manifest.toml"),
        format!("version = '{name}'\nprotocol = {protocol}\nledger_schema = 1\n"),
    )
    .unwrap();
    fs::write(path.join("wrq"), format!(r#"#!/bin/sh
ready() {{
    printf '{{"pid":%s,"token":"%s","version":"%s","step":"service up","since_ms":1}}' "$$" "$WRQ_STARTUP_TOKEN" "$WRQ_VERSION" > "$WRQ_ROOT/startup.json"
}}
{script}
"#)).unwrap();
    fs::set_permissions(path.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn pin_aware_version(root: &std::path::Path, name: &str, protocol: u32, script: &str) {
    version(
        root,
        name,
        protocol,
        &format!(
            r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{protocol},"ledger_schema":1,"retention_pins":true}}'
    exit 0
fi
{script}"#
        ),
    );
}

fn cooperative(schema: u32, script: &str) -> String {
    format!(
        r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{},"ledger_schema":{schema},"handover":true,"working_ledger":true}}'
    exit 0
fi
{script}"#,
        wrq_core::PROTOCOL_VERSION
    )
}

#[test]
fn launcher_reports_a_silent_service_failure_after_ready() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 64",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("version 1.0.0 exited with status 64"),
        "{stderr}"
    );
}

#[test]
fn launcher_passes_its_protocol_to_the_child() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; printf '%s' \"$WRQ_LAUNCHER_PROTOCOL\"",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .env_remove("WRQ_LAUNCHER_PROTOCOL")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        wrq_core::PROTOCOL_VERSION.to_string()
    );
}

#[test]
fn launcher_passes_its_selected_version_to_the_child() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; printf '%s' \"$WRQ_LAUNCHER_VERSION\"",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .env_remove("WRQ_LAUNCHER_VERSION")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "1.0.0");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("starting version 1.0.0 from the state volume"),
        "{stderr}"
    );
}

#[test]
fn a_schema_incompatible_good_version_does_not_replace_the_current_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    pin_aware_version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; printf fallback",
    );
    pin_aware_version(dir.path(), "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 1");
    let root = dir.path();
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["1.0.0"],"failing":"2.0.0","count":2}"#,
    )
    .unwrap();
    let schema = wrq_coordinator::LEDGER_SCHEMA;
    for (name, version_schema) in [("1.0.0", schema - 1), ("2.0.0", schema)] {
        fs::write(
            root.join("versions").join(name).join("manifest.toml"),
            format!(
                "version = '{name}'\nprotocol = {}\nledger_schema = {version_schema}\n",
                wrq_core::PROTOCOL_VERSION
            ),
        )
        .unwrap();
    }
    rusqlite::Connection::open(root.join("state.sqlite"))
        .unwrap()
        .pragma_update(None, "user_version", schema)
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!root.join("versions/2.0.0/failed").exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("keeping 2.0.0: known-good version 1.0.0 has ledger schema"),
        "{stderr}"
    );
}

#[test]
fn launcher_settles_manual_rollback_only_after_predecessor_readiness() {
    const SOURCE: &str = "2.0.0";
    const TARGET: &str = "1.0.0";
    const ID: &str = "8da1eee2-1054-46e5-a9ec-03971251ca77";
    const NEXT: &str = "1.5.0";
    const NEXT_ID: &str = "8da1eee2-1054-46e5-a9ec-03971251ca78";
    for (healthy, busy, handover, interrupted) in [
        (true, false, false, false),
        (false, false, false, false),
        (true, true, false, false),
        (true, true, true, false),
        (false, true, false, false),
        (false, true, false, true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let db = wrq_coordinator::SqliteStore::open(&root.join("state.sqlite")).unwrap();
        let schema = wrq_coordinator::LEDGER_SCHEMA;
        rusqlite::Connection::open(root.join("state.sqlite"))
            .unwrap()
            .pragma_update(None, "user_version", schema)
            .unwrap();
        db.record_runner_version(&wrq_coordinator::VersionRecord {
            version: SOURCE.into(),
            replaces: Some(TARGET.into()),
            applied_outcome: wrq_coordinator::AppliedOutcome::Applied,
            ..Default::default()
        })
        .unwrap();
        version(
            &root,
            SOURCE,
            wrq_core::PROTOCOL_VERSION,
            &format!(
                r#"
if [ -e "$WRQ_ROOT/fallback" ]; then
    ready; echo fallback
    if [ -e "$WRQ_ROOT/busy" ]; then
        for attempt in $(seq 1 40); do
            [ -e "$WRQ_ROOT/update-rollback.json" ] || exit 0
            sleep 0.1
        done
    fi
    exit 0
fi
[ "$WRQ_HANDOVER_ROLLBACK" = 1 ] || exit 75
printf '{{"previous":"{SOURCE}","target":"{TARGET}","schema":{schema},"admitted":[]}}' > "$WRQ_ROOT/update-rollback.json"
printf '[{{"format":1,"token":"%s","pid":%s,"id":"{ID}","source":"{SOURCE}","target":"{TARGET}","exec_failed":null}}]' "$WRQ_STARTUP_TOKEN" "$$" > "$WRQ_ROOT/pending.json"
mv "$WRQ_ROOT/pending.json" "$WRQ_ROOT/handover.json"
exec "$WRQ_ROOT/versions/{TARGET}/wrq"
"#
            ),
        );
        let script = if healthy {
            format!(
                r#"printf '{{"pid":%s,"token":"%s","version":"{TARGET}","step":"service up","since_ms":1,"handover_id":"{ID}"}}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/startup.json"
echo predecessor
if [ -e "$WRQ_ROOT/second-handover" ]; then
    for attempt in $(seq 1 40); do
        [ ! -e "$WRQ_ROOT/versions/{SOURCE}/failed" ] || break
        sleep 0.025
    done
    printf '[{{"format":1,"token":"%s","pid":%s,"id":"{NEXT_ID}","source":"{TARGET}","target":"{NEXT}","exec_failed":null}}]' "$WRQ_STARTUP_TOKEN" "$$" > "$WRQ_ROOT/pending.json"
    mv "$WRQ_ROOT/pending.json" "$WRQ_ROOT/handover.json"
    exec "$WRQ_ROOT/versions/{NEXT}/wrq"
fi
if [ -e "$WRQ_ROOT/busy" ]; then
    for attempt in $(seq 1 75); do
        [ -e "$WRQ_ROOT/update-rollback.json" ] || exit 0
        sleep 0.1
    done
fi"#
            )
        } else {
            "touch \"$WRQ_ROOT/fallback\"; echo predecessor-broken >&2; exit 23".into()
        };
        version(&root, TARGET, wrq_core::PROTOCOL_VERSION, &script);
        if handover {
            fs::write(root.join("second-handover"), "").unwrap();
            version(
                &root,
                NEXT,
                wrq_core::PROTOCOL_VERSION,
                &format!(
                    r#"
printf '{{"pid":%s,"token":"%s","version":"{NEXT}","step":"service up","since_ms":1,"handover_id":"{NEXT_ID}"}}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/startup.json"
touch "$WRQ_ROOT/next-serving"
for attempt in $(seq 1 40); do
    [ -e "$WRQ_ROOT/update-rollback.json" ] || exit 0
    sleep 0.1
done
"#
                ),
            );
        }
        for name in [SOURCE, TARGET, NEXT]
            .into_iter()
            .filter(|name| handover || *name != NEXT)
        {
            fs::write(
                root.join(format!("versions/{name}/manifest.toml")),
                format!(
                    "version='{name}'\nprotocol={}\nledger_schema={}\n",
                    wrq_core::PROTOCOL_VERSION,
                    wrq_coordinator::LEDGER_SCHEMA
                ),
            )
            .unwrap();
        }
        if interrupted {
            fs::write(root.join("fallback"), "").unwrap();
            fs::write(
                root.join("update-rollback.json"),
                format!(
                    r#"{{"previous":"{SOURCE}","target":"{TARGET}","schema":{schema},"admitted":[]}}"#
                ),
            )
            .unwrap();
        }
        let mut launch = Command::new(env!("CARGO_BIN_EXE_wrq"));
        launch
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", &root)
            .env("WRQ_READY_SECS", "2");
        let output = if busy {
            fs::write(root.join("busy"), "").unwrap();
            let log = root.join("launcher.log");
            let writer = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            let child = launch
                .stdout(Stdio::piped())
                .stderr(fs::File::create(&log).unwrap())
                .spawn()
                .unwrap();
            // Wait for a real failed settlement, not merely a readiness report. The old
            // launcher spent five seconds in SQLite before emitting the diagnostic.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            while !fs::read_to_string(&log)
                .unwrap()
                .contains("database is locked")
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "first attempt did not fail"
                );
                wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
            }
            if handover || !healthy {
                while !(if handover {
                    root.join("next-serving").exists()
                } else {
                    wrq_coordinator::Startup::read(&root).is_some_and(|report| {
                        report.version == SOURCE && report.step == "service up"
                    })
                }) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "successor did not start while writer was held"
                    );
                    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
                }
            }
            assert!(root.join("update-rollback.json").exists());
            writer.execute_batch("ROLLBACK").unwrap();
            child.wait_with_output().unwrap()
        } else {
            launch.output().unwrap()
        };
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            if healthy { "predecessor" } else { "fallback" }
        );
        assert!(!root.join("update-rollback.json").exists());
        assert_eq!(
            root.join(format!("versions/{SOURCE}/failed")).exists(),
            healthy
        );
        let record = db.runner_version(SOURCE).unwrap().unwrap();
        if healthy {
            assert!(
                matches!(record.applied_outcome, wrq_coordinator::AppliedOutcome::RolledBack(reason) if reason.contains("requested by operator"))
            );
        } else {
            assert!(matches!(
                record.applied_outcome,
                wrq_coordinator::AppliedOutcome::Applied
            ));
            assert!(record.apply_failure.unwrap().contains(if interrupted {
                assert!(!root.join("handover.json").exists());
                assert!(!root.join(format!("versions/{TARGET}/failed")).exists());
                "runner restarted before the switch completed"
            } else {
                "predecessor-broken"
            }));
        }
    }
}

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
    let schema = wrq_coordinator::LEDGER_SCHEMA;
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

#[test]
fn startup_falls_back_to_image_when_all_volume_versions_are_too_old() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch("PRAGMA user_version=2;").unwrap();
    let original = fs::read(dir.path().join("state.sqlite")).unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 23");
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "version 1.0.0 skipped: ledger_schema 1 is older than the ledger's 2; running image"
    ));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, u32>(0))
            .unwrap(),
        2
    );
    assert_eq!(fs::read(dir.path().join("state.sqlite")).unwrap(), original);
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
    fs::write(
        dir.path().join("startup-fallback.json"),
        r#"{"good":["1.0.0"]}"#,
    )
    .unwrap();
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
    fs::write(root.join("startup-fallback.json"), r#"{"good":["1.0.0"],"fallback":{"source":"3.0.0","target":"1.0.0","message":"fallback committed","ordering_boundary":"3.0.0"}}"#).unwrap();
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
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["1.0.0"],"failing":"3.0.0","count":2}"#,
    )
    .unwrap();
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

#[test]
fn interrupted_successive_fallback_keeps_the_committed_predecessor() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    for (name, label) in [
        ("4.0.0", "source"),
        ("3.0.0", "unproven"),
        ("2.0.0", "first"),
        ("1.0.0", "second"),
    ] {
        pin_aware_version(
            root,
            name,
            wrq_core::PROTOCOL_VERSION,
            &format!("ready; echo {label}"),
        );
    }
    fs::write(root.join("versions/4.0.0/failed"), "first decision\n").unwrap();
    fs::write(root.join("startup-fallback.json"), r#"{
        "good":[],
        "fallback":{"source":"2.0.0","target":"1.0.0","message":"second decision","ordering_boundary":"4.0.0"},
        "previous_fallback":{"source":"4.0.0","target":"2.0.0","message":"first decision","ordering_boundary":"4.0.0"}
    }"#).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    assert_eq!(run().stdout, b"first\n");
    assert_eq!(run().stdout, b"first\n");
    fs::write(root.join("versions/2.0.0/failed"), "second decision\n").unwrap();
    assert_eq!(run().stdout, b"second\n");
}

#[test]
fn successive_fallbacks_keep_the_original_ordering_boundary() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    for (name, script) in [
        ("4.0.0", "exit 14"),
        ("3.0.0", "ready; echo unproven"),
        ("2.0.0", "exit 12"),
        ("1.0.0", "ready; echo known-good"),
    ] {
        pin_aware_version(root, name, protocol, script);
    }
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["2.0.0","1.0.0"],"failing":"4.0.0","count":2}"#,
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(run().status.code(), Some(12));
    }
    for _ in 0..2 {
        let output = run();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"known-good\n");
    }
    assert!(root.join("versions/4.0.0/failed").is_file());
    assert!(root.join("versions/2.0.0/failed").is_file());
}

#[test]
fn fallback_preference_survives_a_predecessor_early_exit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    pin_aware_version(root, "3.0.0", protocol, "exit 13");
    pin_aware_version(root, "2.0.0", protocol, "ready; echo unproven");
    pin_aware_version(root, "1.0.0", protocol, "if test ! -f \"$WRQ_ROOT/tried\"; then touch \"$WRQ_ROOT/tried\"; exit 14; fi; ready; echo known-good");
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["1.0.0"],"failing":"3.0.0","count":2}"#,
    )
    .unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap()
    };
    assert_eq!(run().status.code(), Some(14));
    let restarted = run();
    assert!(restarted.status.success());
    assert_eq!(restarted.stdout, b"known-good\n");
    let history: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("startup-fallback.json")).unwrap()).unwrap();
    assert_eq!(history["count"], 0);
}

#[test]
fn fallback_preference_requires_the_matching_exclusion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    for (name, script) in [
        ("3.0.0", "ready; echo source"),
        ("2.0.0", "ready; echo unproven"),
        ("1.0.0", "ready; echo known-good"),
    ] {
        pin_aware_version(root, name, protocol, script);
    }
    let marker = root.join("versions/3.0.0/failed");
    for (contents, expected) in [
        (None, "source\n"),
        (Some("unrelated\n"), "unproven\n"),
        (Some(""), "unproven\n"),
        (Some("fallback committed\n"), "known-good\n"),
    ] {
        fs::write(
            root.join("startup-fallback.json"),
            r#"{"good":[],"fallback":{"source":"3.0.0","target":"1.0.0","message":"fallback committed","ordering_boundary":"3.0.0"}}"#,
        )
        .unwrap();
        if let Some(contents) = contents {
            fs::write(&marker, contents).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config", "not-read-by-launcher"])
            .env("WRQ_ROOT", root)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, expected.as_bytes(), "marker: {contents:?}");
    }
}

#[test]
fn a_bad_predecessor_after_exclusion_cannot_trigger_fallback() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let protocol = wrq_core::PROTOCOL_VERSION;
    pin_aware_version(root, "3.0.0", protocol, "exit 13");
    pin_aware_version(root, "2.0.0", protocol, "ready; echo known-good");
    pin_aware_version(root, "1.0.0", protocol, "ready; echo unproven");
    fs::write(root.join("versions/2.0.0/bad"), "2.0.0\nprevious refusal\n").unwrap();
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["2.0.0"],"failing":"3.0.0","count":2}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(13), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(stderr.contains("keeping 3.0.0"), "{stderr}");
    assert!(!root.join("versions/3.0.0/failed").exists());
}

#[test]
fn a_version_that_has_served_exits_with_its_status_without_being_marked_bad() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 37",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(37));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}

#[test]
fn repeated_refusal_without_an_older_good_version_keeps_the_current_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    pin_aware_version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 13");
    fs::write(
        dir.path().join("startup-fallback.json"),
        r#"{"good":["0.5.0"],"failing":"1.0.0","count":2}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(13));
    assert!(
        stderr.contains("keeping 1.0.0: no older known-good version is available"),
        "{stderr}"
    );
    assert!(!dir.path().join("versions/1.0.0/failed").exists());
}

#[test]
fn early_refusal_does_not_wait_for_a_descendant_holding_stderr() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "ready");
    version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "sleep 4 >/dev/null & echo $! > \"$WRQ_ROOT/pid\"; exit 1",
    );
    let start = std::time::Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let pid = fs::read_to_string(dir.path().join("pid")).unwrap();
    let _status = Command::new("kill").args(["-TERM", pid.trim()]).status();
    assert_eq!(output.status.code(), Some(1));
    assert!(elapsed < std::time::Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn a_newer_version_allows_retry_of_an_earlier_bad_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 11");
    version(
        dir.path(),
        "2.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; echo retried",
    );
    fs::write(dir.path().join("versions/2.0.0/bad"), "2.0.0\nold reason\n").unwrap();
    version(dir.path(), "3.0.0", wrq_core::PROTOCOL_VERSION, "exit 3");
    fs::write(dir.path().join("versions/3.0.0/wrq"), "#!/nonexistent\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "retried\n");
    assert!(!dir.path().join("versions/2.0.0/bad").exists());
}

#[test]
fn startup_skips_versions_given_up_by_a_live_switch_or_staged_for_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 11",
    );
    version(dir.path(), "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 22");
    fs::write(dir.path().join("versions/2.0.0/failed"), "not ready").unwrap();
    version(dir.path(), "3.0.0", wrq_core::PROTOCOL_VERSION, "exit 33");
    fs::write(
        dir.path().join("versions/3.0.0/failed"),
        "staged: not yet applied\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(11));
}

#[test]
fn startup_reports_an_unreadable_versions_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("versions"), "not a directory").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Not a directory"));
}

#[test]
fn startup_propagates_a_child_killed_by_a_signal() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; kill -KILL $$",
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(137));
}

#[test]
fn startup_uses_image_when_no_volume_version_is_usable() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 33");
    fs::write(dir.path().join("versions/1.0.0/manifest.toml"), "invalid").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("No such file"));
}

// The 8de3839a daily rule, over this fixture's complete single-digit version directories:
// keep the newest three, the running version, and the initial launcher selection. No markers.
fn mixed_retention_volume(root: &std::path::Path, pin_aware: bool) {
    let protocol = wrq_core::PROTOCOL_VERSION;
    version(root, "1.0.0", protocol, "exit 33");
    let good = format!(
        r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{protocol},"ledger_schema":1,"retention_pins":true}}'
    exit 0
fi
ready; printf '%s/%s' "$WRQ_LAUNCHER_VERSION" "$WRQ_LAUNCHER_PROTOCOL"; exit 23"#
    );
    version(
        root,
        "2.0.0",
        protocol,
        if pin_aware { &good } else { "exit 33" },
    );
    version(
        root,
        "3.0.0",
        protocol,
        r#"
[ "$1" != version ] || exit 1
set -- "$WRQ_ROOT"/versions/*/
while [ "$#" -gt 3 ]; do
    dir=${1%/}
    name=${dir##*/}
    if [ -n "$WRQ_LAUNCHER_VERSION" ] && [ "$name" != "$WRQ_VERSION" ] && [ "$name" != "$WRQ_LAUNCHER_VERSION" ]; then
        rm -rf -- "$dir"
    fi
    shift
done
ready; exit 33"#,
    );
    for name in ["4.0.0", "5.0.0", "6.0.0"] {
        version(root, name, protocol, "exit 99");
        fs::write(root.join("versions").join(name).join("failed"), "given up").unwrap();
    }
}

fn start_mixed_retention_volume(root: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap()
}

#[test]
fn startup_with_pins_skips_a_newer_legacy_pruner() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    mixed_retention_volume(root, true);
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["2.0.0","1.0.0"]}"#,
    )
    .unwrap();
    let output = start_mixed_retention_volume(root);
    assert!(
        root.join("versions/1.0.0/wrq").is_file(),
        "legacy prune removed the first pin"
    );
    assert!(
        root.join("versions/2.0.0/wrq").is_file(),
        "legacy prune removed the second pin"
    );
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("2.0.0/{}", wrq_core::PROTOCOL_VERSION)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("version 3.0.0 skipped: cannot honor known-good build pins"),
        "{stderr}"
    );
}

#[test]
fn startup_with_no_pins_still_starts_the_legacy_pruner() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    mixed_retention_volume(root, true);
    fs::write(root.join("startup-fallback.json"), r#"{"good":[]}"#).unwrap();
    let output = start_mixed_retention_volume(root);
    assert_eq!(output.status.code(), Some(33));
    assert!(!root.join("versions/1.0.0").exists());
    assert!(!root.join("versions/2.0.0").exists());
}

#[test]
fn startup_with_pins_uses_the_image_when_all_volume_candidates_are_legacy() {
    for history in [
        r#"{"good":["2.0.0","1.0.0"]}"#,
        r#"{"goood":[]}"#,
        r#"{"good":["2.0.0","1.0.0"],"good":[]}"#,
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        mixed_retention_volume(root, false);
        fs::write(root.join("startup-fallback.json"), history).unwrap();
        let output = start_mixed_retention_volume(root);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("from the runner image"), "{stderr}");
        assert!(
            stderr.contains("No such file"),
            "image service must reach its config: {stderr}"
        );
        assert!(root.join("versions/1.0.0/wrq").is_file());
        assert!(root.join("versions/2.0.0/wrq").is_file());
    }
}

#[test]
fn startup_skips_invalid_entries_and_falls_back_after_spawn_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let versions = dir.path().join("versions");
    fs::create_dir_all(versions.join("not-a-version")).unwrap();
    fs::create_dir_all(versions.join("9.0.0")).unwrap();
    version(dir.path(), "8.0.0", wrq_core::PROTOCOL_VERSION, "exit 8");
    fs::set_permissions(
        versions.join("8.0.0/wrq"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    version(dir.path(), "7.0.0", wrq_core::PROTOCOL_VERSION, "exit 7");
    fs::remove_file(versions.join("7.0.0/manifest.toml")).unwrap();
    version(dir.path(), "6.0.0", wrq_core::PROTOCOL_VERSION, "exit 6");
    fs::write(
        versions.join("6.0.0/manifest.toml"),
        format!(
            "version='different'\nprotocol={}\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    version(dir.path(), "1.0.0", wrq_core::PROTOCOL_VERSION, "exit 1");
    fs::write(versions.join("1.0.0/wrq"), "#!/no-such-interpreter\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot start version 1.0.0"));
}

#[test]
fn startup_skips_an_unstartable_binary_and_uses_the_next_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "ready; exit 23",
    );
    version(dir.path(), "2.0.0", wrq_core::PROTOCOL_VERSION, "exit 0");
    fs::write(
        dir.path().join("versions/2.0.0/wrq"),
        "#!/no-such-interpreter\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn startup_forwards_term_and_reaps_the_selected_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    version(
        dir.path(),
        "1.0.0",
        wrq_core::PROTOCOL_VERSION,
        "trap 'exit 42' TERM; echo ready; while :; do read line || :; done",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-read-by-launcher"])
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_SECS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert_eq!(child.wait().unwrap().code(), Some(42));
    assert!(!dir.path().join("versions/1.0.0/bad").exists());
}
