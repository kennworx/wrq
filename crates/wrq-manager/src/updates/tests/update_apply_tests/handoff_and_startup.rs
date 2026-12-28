#[test]
fn failed_apply_settles_before_exec_to_a_legacy_predecessor() {
    legacy_handoff(false);
}

#[test]
fn apply_settlement_health_failure_rolls_back_with_reason() {
    legacy_handoff(true);
}

fn legacy_handoff(health_failure: bool) {
    use std::{os::unix::net::UnixListener, process::Command};
    let test = if health_failure {
        "updates::update_apply::tests::apply_settlement_health_failure_rolls_back_with_reason"
    } else {
        "updates::update_apply::tests::failed_apply_settles_before_exec_to_a_legacy_predecessor"
    };
    const ROOT: &str = "WRQ_TEST_FAILED_APPLY_ROOT";
    const PREVIOUS: &str = "1.2.3";
    const TARGET: &str = "2.3.4";
    if let Some(root) = std::env::var_os(ROOT) {
        let _fake = wrq_runner::MockEngine::install();
        let root = Path::new(&root);
        if health_failure {
            let config = wrq_core::HostConfig::parse(
                "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
            )
            .unwrap();
            let ended = crate::service::serve(
                root,
                config,
                wrq_runner::RunnerConfig::default(),
                0,
                crate::ArchiveLimits::default(),
                &Arc::default(),
                None,
            );
            panic!(
                "expected health failure to exec predecessor: {}",
                ended.err().unwrap()
            );
        }
        let listener = UnixListener::bind(root.join("socket")).unwrap();
        let mut handoff = switch::Switch::new(root, TARGET.into(), listener);
        handoff.previous = Some(switch::binary_of(root, PREVIOUS));
        panic!(
            "expected exec of predecessor: {}",
            handoff.exec(["wrq".into()])
        );
    }

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let previous = switch::binary_of(root, PREVIOUS);
    fs::create_dir_all(previous.parent().unwrap()).unwrap();
    fs::write(&previous, "#!/bin/sh\nexit 23\n").unwrap();
    fs::set_permissions(&previous, fs::Permissions::from_mode(0o755)).unwrap();
    let marker = switch::binary_of(root, TARGET).with_file_name(switch::FAILED);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "staged: not yet applied\n").unwrap();
    db.import_versions(root, PREVIOUS).unwrap();
    db.record_runner_version(&VersionRecord {
        version: TARGET.into(),
        commit: Some("keep".into()),
        ..VersionRecord::default()
    })
    .unwrap();
    let journal = root.join("update-switch.json");
    fs::write(
        &journal,
        serde_json::json!({"previous": PREVIOUS, "target": TARGET, "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string(),
    )
    .unwrap();

    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", test])
        .env(ROOT, root)
        .env("WRQ_VERSION", PREVIOUS);
    if health_failure {
        fs::write(&journal, serde_json::json!({"previous": PREVIOUS, "target": TARGET, "schema": crate::LEDGER_SCHEMA, "admitted": ["missing-job"]}).to_string()).unwrap();
        command
            .env("WRQ_CONTAINER_SOCKET", "")
            .env("WRQ_VERSION", TARGET)
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .env(switch::ROLLBACK_TO, fs::canonicalize(previous).unwrap())
            .env(switch::ROLLBACK_VERSION, PREVIOUS);
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(23), "{output:?}");
    let record = db.runner_version(TARGET).unwrap().unwrap();
    let crate::AppliedOutcome::RolledBack(reason) = record.applied_outcome else {
        panic!("the predecessor never settled the open apply record");
    };
    assert!(
        reason.contains(if health_failure {
            "admitted Job missing-job was lost"
        } else {
            "cannot start version 2.3.4"
        }),
        "{reason}"
    );
    assert_eq!(fs::read_to_string(marker).unwrap().trim(), reason);
    assert_eq!(record.replaces.as_deref(), Some(PREVIOUS));
    assert_eq!(record.commit.as_deref(), Some("keep"));
    assert!(!journal.exists());
}

#[test]
fn competing_start_cannot_settle_the_owners_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let target = switch::running_version();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, &target, crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    let intent = serde_json::json!({"previous":"1.2.3", "target":target, "schema": crate::LEDGER_SCHEMA, "admitted": []});
    fs::write(&journal, intent.to_string()).unwrap();
    let _owner = crate::service::claim(root).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let error = crate::service::serve(
        root,
        config,
        wrq_runner::RunnerConfig::default(),
        0,
        crate::ArchiveLimits::default(),
        &Arc::default(),
        None,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("another coordinator owns"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(journal).unwrap()).unwrap(),
        intent
    );
    assert!(db.runner_version(&target).unwrap().is_none());
    assert!(version_history::is_staged(
        &root.join("versions").join(target)
    ));
}

#[test]
fn ledger_deadline_exits_without_exec_and_rechecks_committed_schema() {
    use std::{process::Command, sync::atomic::AtomicBool, time::Duration};
    const ROOT: &str = "WRQ_TEST_LEDGER_DEADLINE_ROOT";
    const PREVIOUS: &str = "1.2.3";
    const TARGET: &str = "2.3.4";
    if let Some(root) = std::env::var_os(ROOT) {
        let _fake = wrq_runner::MockEngine::install();
        let root = Path::new(&root);
        if std::env::var_os("WRQ_TEST_RESTART_AFTER_DEADLINE").is_some() {
            let config = wrq_core::HostConfig::parse(
                "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
            )
            .unwrap();
            let error = crate::service::serve(
                root,
                config,
                wrq_runner::RunnerConfig::default(),
                0,
                crate::ArchiveLimits::default(),
                &Arc::default(),
                None,
            )
            .err()
            .unwrap();
            assert!(error
                .to_string()
                .contains("rollback refused: ledger schema"));
            return;
        }
        let apply = OpenApply::read(root).unwrap().unwrap();
        if std::env::var_os("WRQ_TEST_POST_OPEN_DEADLINE").is_some() {
            crate::switch_guard::open_update_ledger(|| Ok(())).unwrap();
            apply
                .armed(root)
                .watch_with(root, Duration::ZERO, true)
                .join()
                .unwrap();
            panic!("the watchdog left the stalled candidate alive");
        }
        crate::switch_guard::open_update_ledger::<()>(|| {
            let error = apply
                .armed(root)
                .expire(root, &AtomicBool::new(false), Duration::ZERO);
            panic!("deadline returned instead of exiting: {error:?}");
        })
        .unwrap();
        return;
    }
    for migrated in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
        install(root, TARGET, crate::LEDGER_SCHEMA, true);
        let previous = switch::binary_of(root, PREVIOUS);
        fs::create_dir_all(previous.parent().unwrap()).unwrap();
        let exec = root.join("exec-called");
        fs::write(
            &previous,
            format!("#!/bin/sh\ntouch '{}'\nexit 23\n", exec.display()),
        )
        .unwrap();
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o755)).unwrap();
        let journal = root.join("update-switch.json");
        serde_json::to_writer(
            File::create(&journal).unwrap(),
            &OpenApply {
                previous: PREVIOUS.into(),
                target: TARGET.into(),
                schema: crate::LEDGER_SCHEMA,
                interrupted: false,
                admitted: vec![],
            },
        )
        .unwrap();
        OpenApply::activate(root, PREVIOUS, TARGET).unwrap();
        db.version_build_db()
            .pragma_update(
                None,
                "user_version",
                crate::LEDGER_SCHEMA + u32::from(migrated),
            )
            .unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "updates::update_apply::tests::ledger_deadline_exits_without_exec_and_rechecks_committed_schema"])
            .env(ROOT, root).env("WRQ_VERSION", TARGET).env("WRQ_HTTP_ADDR", "127.0.0.1:0");
        let output = child.output().unwrap();
        assert_eq!(output.status.code(), Some(70), "{output:?}");
        assert!(!exec.exists() && journal.exists());
        assert!(db.runner_version(TARGET).unwrap().is_none());
        let marker = switch::binary_of(root, TARGET).with_file_name(switch::FAILED);
        let reason = fs::read_to_string(&marker).unwrap();
        assert!(reason.contains("did not become ready"));
        let refusal = OpenApply::recover(root, TARGET).err().unwrap();
        assert_eq!(refusal.to_string(), reason.trim());
        let restarted = child
            .env("WRQ_TEST_RESTART_AFTER_DEADLINE", "1")
            .output()
            .unwrap();
        assert_eq!(
            restarted.status.code(),
            Some(if migrated { 0 } else { 23 }),
            "{restarted:?}"
        );
        assert_eq!(exec.exists(), !migrated);
        let record = db.runner_version(TARGET).unwrap().unwrap();
        if migrated {
            let refusal = record.apply_failure.unwrap();
            assert!(refusal.contains("rollback refused: ledger schema"));
            assert!(refusal.contains(reason.trim()));
        } else {
            assert!(
                matches!(record.applied_outcome, crate::AppliedOutcome::RolledBack(text) if text == reason.trim())
            );
        }
        assert!(!journal.exists() && marker.exists());
        if migrated {
            assert!(!exec.exists());
            fs::write(&journal, serde_json::json!({"previous":PREVIOUS, "target":TARGET, "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string()).unwrap();
            let exited = child
                .env_remove("WRQ_TEST_RESTART_AFTER_DEADLINE")
                .env("WRQ_TEST_POST_OPEN_DEADLINE", "1")
                .output()
                .unwrap();
            assert_eq!(exited.status.code(), Some(70), "{exited:?}");
            assert!(!journal.exists());
            assert!(db
                .runner_version(TARGET)
                .unwrap()
                .unwrap()
                .apply_failure
                .unwrap()
                .contains("rollback refused"));
        }
    }
}
