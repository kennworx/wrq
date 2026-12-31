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
    let schema = wrq_manager::LEDGER_SCHEMA;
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
        let db = wrq_manager::SqliteStore::open(&root.join("state.sqlite")).unwrap();
        let schema = wrq_manager::LEDGER_SCHEMA;
        rusqlite::Connection::open(root.join("state.sqlite"))
            .unwrap()
            .pragma_update(None, "user_version", schema)
            .unwrap();
        db.record_runner_version(&wrq_manager::VersionRecord {
            version: SOURCE.into(),
            replaces: Some(TARGET.into()),
            applied_outcome: wrq_manager::AppliedOutcome::Applied,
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
                r#"printf '{{"pid":%s,"token":"%s","version":"{TARGET}","step":"service up","since":"1970-01-01T00:00:00.001Z","handover_id":"{ID}"}}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/startup.json"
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
printf '{{"pid":%s,"token":"%s","version":"{NEXT}","step":"service up","since":"1970-01-01T00:00:00.001Z","handover_id":"{NEXT_ID}"}}' "$$" "$WRQ_STARTUP_TOKEN" > "$WRQ_ROOT/startup.json"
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
                    wrq_manager::LEDGER_SCHEMA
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
                    wrq_manager::Startup::read(&root).is_some_and(|report| {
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
                matches!(record.applied_outcome, wrq_manager::AppliedOutcome::RolledBack(reason) if reason.contains("requested by operator"))
            );
        } else {
            assert!(matches!(
                record.applied_outcome,
                wrq_manager::AppliedOutcome::Applied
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
