use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn manual_rollback_history_distinguishes_interruption_from_completion() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let source = "2.0.0";
    db.record_runner_version(&VersionRecord {
        version: source.into(),
        applied_outcome: crate::AppliedOutcome::Applied,
        ..Default::default()
    })
    .unwrap();
    record_rollback(root, source, Some("interrupted")).unwrap();
    let record = db.runner_version(source).unwrap().unwrap();
    assert!(matches!(
        record.applied_outcome,
        crate::AppliedOutcome::Applied
    ));
    assert!(record.ended_ms.is_none());
    assert_eq!(
        record.apply_failure.as_deref(),
        Some("operator rollback did not complete: interrupted")
    );
    record_rollback(root, source, None).unwrap();
    let record = db.runner_version(source).unwrap().unwrap();
    assert!(
        matches!(record.applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason == OPERATOR_ROLLBACK)
    );
    assert!(record.apply_failure.is_none());
    assert!(record.ended_ms.is_some());
}

pub(crate) fn install(root: &Path, version: &str, schema: u32, staged: bool) {
    let binary = switch::binary_of(root, version);
    let dir = binary.parent().unwrap();
    fs::create_dir_all(dir.join("ui")).unwrap();
    fs::write(dir.join("ui/index.html"), "index").unwrap();
    let protocol = wrq_core::PROTOCOL_VERSION;
    fs::write(
        dir.join("manifest.toml"),
        format!("version = '{version}'\nledger_schema = {schema}\nprotocol = {protocol}\n"),
    )
    .unwrap();
    fs::write(
        &binary,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{{\"ledger_schema\":{schema},\"protocol\":{protocol},\"handover\":true}}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    if staged {
        fs::write(dir.join(switch::FAILED), "staged: not yet applied\n").unwrap();
    }
}

#[test]
fn image_only_refusal_keeps_the_staged_marker_and_records_the_bootstrap_instruction() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, "2.0.0", crate::LEDGER_SCHEMA, true);
    let Err(error) = PreparedApply::prepare(root, Some("2.0.0"), false) else {
        panic!("image-only apply passed");
    };
    assert_eq!(error.to_string(), BOOTSTRAP);
    assert_eq!(
        db.runner_version(&switch::running_version())
            .unwrap()
            .unwrap()
            .apply_failure
            .as_deref(),
        Some(BOOTSTRAP)
    );
    assert!(version_history::is_staged(&root.join("versions/2.0.0")));
    assert!(!root.join("ledger-backups").exists());
}

#[test]
fn schema_change_needs_confirmation_before_backup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let _store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(
        root,
        &switch::running_version(),
        crate::LEDGER_SCHEMA,
        false,
    );
    install(root, "2.0.0", crate::LEDGER_SCHEMA + 1, true);
    let prepare = |confirm| PreparedApply::prepare(root, Some("2.0.0"), confirm);
    let Err(error) = prepare(false) else {
        panic!("schema-changing apply passed without confirmation");
    };
    assert!(error.to_string().contains("schema-changing"));
    assert!(!root.join("ledger-backups").exists());
    assert_eq!(prepare(true).unwrap().target, "2.0.0");
}

#[test]
fn apply_and_manual_rollback_refuse_pin_unaware_target_before_backup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    std::env::set_var("WRQ_VERSION", "3.0.0");
    std::env::set_var(crate::handover::TOKEN_ENV, "pin-test");
    std::env::set_var(crate::HANDOVER_SUPPORTED, "1");
    std::env::set_var(crate::HANDOVER_ROLLBACK, "1");
    install(root, "3.0.0", crate::LEDGER_SCHEMA, false);
    install(root, "4.0.0", crate::LEDGER_SCHEMA, true);
    install(root, "2.0.0", crate::LEDGER_SCHEMA, false);
    store
        .record_runner_version(&VersionRecord {
            version: "3.0.0".into(),
            replaces: Some("2.0.0".into()),
            ..VersionRecord::default()
        })
        .unwrap();
    fs::write(
        root.join(crate::STARTUP_FALLBACK_FILE),
        r#"{"good":["1.0.0"]}"#,
    )
    .unwrap();
    for prepared in [
        PreparedApply::prepare(root, Some("4.0.0"), false),
        PreparedApply::rollback(root),
    ] {
        let Err(error) = prepared else {
            panic!("pin-unaware target passed");
        };
        assert!(
            error
                .to_string()
                .contains("cannot honor known-good build pins"),
            "{error:#}"
        );
    }
    assert!(version_history::is_staged(&root.join("versions/4.0.0")));
    assert!(!root.join("ledger-backups").exists());
}

#[test]
fn backup_has_a_consistent_ledger_and_retains_the_newest_three() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    for i in 1..=4 {
        db.version_build_db()
            .execute_batch(&format!("CREATE TABLE canary{i}(value INT);"))
            .unwrap();
        let path = backup(root, &format!("1.0.{i}"), 100).unwrap();
        assert!(path.join("state.sqlite").is_file());
    }
    let mut backups = fs::read_dir(root.join("ledger-backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    backups.sort();
    assert_eq!(backups.len(), 3);
    assert!(backups[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .ends_with("-1.0.2"));
    let reopened = rusqlite::Connection::open(backups[2].join("state.sqlite")).unwrap();
    reopened.prepare("SELECT value FROM canary4").unwrap();
}

#[test]
fn backup_sequence_rejects_unmanaged_names() {
    for name in [
        "rotation.lock",
        "123-1.2.3",
        "00000000000000000123-not-a-version",
    ] {
        assert_eq!(backup_sequence(name.as_ref()), None, "{name}");
    }
    assert_eq!(
        backup_sequence("00000000000000000123-1.2.3".as_ref()),
        Some(123)
    );
}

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

#[test]
fn published_startup_failure_records_incompatible_rollback_and_reselects() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    db.version_build_db()
        .pragma_update(None, "user_version", crate::LEDGER_SCHEMA)
        .unwrap();
    let version = "2.3.4";
    install(root, version, crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":version, "schema": crate::LEDGER_SCHEMA - 1, "admitted": []}).to_string()).unwrap();
    assert!(super::settle_apply_startup_failure(
        root,
        version,
        "watchdog timeout",
        "; published ledger retained",
        true
    )
    .unwrap());
    assert!(!journal.exists());
    let reason = db
        .runner_version(version)
        .unwrap()
        .unwrap()
        .apply_failure
        .unwrap();
    assert!(
        reason.contains("rollback refused") && reason.contains("watchdog timeout"),
        "{reason}"
    );
    let failed =
        fs::read_to_string(switch::binary_of(root, version).with_file_name(switch::FAILED))
            .unwrap();
    assert!(failed.contains("watchdog timeout") && failed.contains("published ledger retained"));
}

#[test]
fn unrelated_startup_failure_does_not_settle_open_apply() {
    const PREVIOUS: &str = "1.2.3";
    const TARGET: &str = "2.3.4";
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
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
    assert!(
        !super::settle_apply_startup_failure(root, PREVIOUS, "unrelated failure", "", false)
            .unwrap()
    );
    assert!(journal.exists());
}

#[test]
fn restart_never_requalifies_a_target_with_a_failed_intent() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":"2.3.4", "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string()).unwrap();
    let marker = switch::binary_of(root, "2.3.4").with_file_name(switch::FAILED);
    fs::write(&marker, [0xff]).unwrap();
    let error = OpenApply::recover(root, "2.3.4").err().unwrap();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(journal.exists());
    assert!(db.runner_version("2.3.4").unwrap().is_none());
    fs::write(marker, "deadline during ledger open\n").unwrap();
    let error = OpenApply::recover(root, "2.3.4").err().unwrap();
    assert!(error.to_string().contains("deadline during ledger open"));
    assert!(OpenApply::recover(root, "1.2.3").unwrap().is_none());
    assert!(
        matches!(db.runner_version("2.3.4").unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::RolledBack(reason) if reason == "deadline during ledger open")
    );
}

#[test]
fn restart_recovers_an_open_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":"2.3.4", "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string()).unwrap();
    let apply = OpenApply::recover(root, "2.3.4").unwrap().unwrap();
    assert_eq!(apply.armed(root).version, "1.2.3");
    assert!(apply.protects("1.2.3") && apply.protects("2.3.4"));
    assert!(OpenApply::recover(root, "1.2.3").unwrap().is_none());
    assert!(
        matches!(db.runner_version("2.3.4").unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::RolledBack(reason) if reason.contains("restarted"))
    );
    assert!(!journal.exists());
    serde_json::to_writer(File::create(&journal).unwrap(), &apply).unwrap();
    db.version_build_db()
        .pragma_update(None, "user_version", crate::LEDGER_SCHEMA + 1)
        .unwrap();
    let error = settle_failed_apply(root, "1.2.3", "2.3.4", "timeout").unwrap_err();
    assert!(error.to_string().contains("rollback refused"));
    assert_eq!(
        db.runner_version("2.3.4").unwrap().unwrap().apply_failure,
        Some(error.to_string())
    );
    assert!(!journal.exists());
}

#[test]
fn apply_settlement_healthy_candidate_records_success() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    drop(db);
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let apply = OpenApply {
        previous: "1.2.3".into(),
        target: "2.3.4".into(),
        schema: crate::LEDGER_SCHEMA,
        interrupted: false,
        admitted: vec!["survivor".into()],
    };
    let journal = root.join("update-switch.json");
    serde_json::to_writer(File::create(&journal).unwrap(), &apply).unwrap();
    OpenApply::activate(root, "1.2.3", "2.3.4").unwrap();
    assert!(!version_history::is_staged(&root.join("versions/2.3.4")));
    let mut startup = crate::update_startup::open(
        root,
        "2.3.4",
        &wrq_runner::RunnerConfig::default(),
        config,
        0,
        None,
    )
    .unwrap();
    let c = &mut startup.coordinator;
    let job = crate::fixtures::container_submission("survivor").unwrap();
    crate::fixtures::submit(c, job, 0).unwrap();
    let survivor = c.state.jobs.get_mut("survivor").unwrap();
    survivor.phase = wrq_runner::Phase::Ended;
    survivor.outcome = Some(wrq_runner::Outcome::Error(wrq_runner::HOST_RESTART.into()));
    let mut announced = false;
    let error = crate::update_startup::announce(root, &mut announced, startup.apply.as_ref(), c)
        .unwrap_err();
    assert!(error.to_string().contains("admitted Job survivor was lost"));
    assert!(!announced && journal.exists());
    c.state.jobs.get_mut("survivor").unwrap().outcome = Some(wrq_runner::Outcome::Passed);
    assert!(
        !crate::update_startup::announce(root, &mut announced, startup.apply.as_ref(), c).unwrap()
    );
    assert!(announced);
    let late = crate::switch_guard::open_update_ledger::<()>(|| {
        panic!("settled update reopened the ledger")
    });
    assert!(late.unwrap_err().to_string().contains("already settled"));
    let db = SqliteStore::open_version_build(&root.join("state.sqlite")).unwrap();
    let record = db.runner_version("2.3.4").unwrap().unwrap();
    assert!(matches!(
        record.applied_outcome,
        crate::AppliedOutcome::Applied
    ));
    assert_eq!(record.replaces.as_deref(), Some("1.2.3"));
    assert!(!journal.exists());
    assert!(!version_history::is_staged(&root.join("versions/2.3.4")));
}

#[test]
fn readiness_failure_leaves_the_intent_for_armed_rollback() {
    check_staged_health(false, true);
}

#[test]
fn health_finalizes_a_staged_target_after_restart() {
    check_staged_health(false, false);
}

#[test]
fn health_refuses_a_recovering_coordinator_and_records_the_reason() {
    check_staged_health(true, false);
}

fn check_staged_health(recovering: bool, blocked_report: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let previous = "1.2.3";
    let target = "2.3.4";
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    install(root, target, crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    serde_json::to_writer(
        File::create(&journal).unwrap(),
        &OpenApply {
            previous: previous.into(),
            target: target.into(),
            schema: crate::LEDGER_SCHEMA,
            interrupted: false,
            admitted: vec![],
        },
    )
    .unwrap();
    let mut startup = crate::update_startup::open(
        root,
        target,
        &wrq_runner::RunnerConfig::default(),
        config,
        0,
        None,
    )
    .unwrap();
    let apply = startup.apply.as_ref().unwrap();
    let directory = root.join("versions").join(target);
    assert!(version_history::is_staged(&directory));
    if recovering || blocked_report {
        startup.coordinator.recovering = recovering.then_some(1);
        if blocked_report {
            fs::create_dir(root.join(format!("startup.{}.tmp", std::process::id()))).unwrap();
        }
        let error = apply.confirm_health(&mut startup.coordinator).unwrap_err();
        assert_eq!(
            error.to_string(),
            if blocked_report {
                "cannot publish startup readiness"
            } else {
                "runner status is not ready"
            }
        );
        assert!(journal.exists());
        assert_eq!(version_history::is_staged(&directory), recovering);
        assert_eq!(db.runner_version(target).unwrap().unwrap().applied_ms, None);
        assert!(settle_failed_apply(root, previous, target, &error.to_string()).unwrap());
        let record = db.runner_version(target).unwrap().unwrap();
        assert!(
            matches!(record.applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason == error.to_string())
        );
        assert_eq!(
            fs::read_to_string(directory.join(switch::FAILED))
                .unwrap()
                .trim(),
            error.to_string()
        );
    } else {
        // Recover even when the imported history row was trimmed before settlement.
        assert_eq!(
            db.version_build_db()
                .execute("DELETE FROM runner_versions WHERE version = ?1", [target])
                .unwrap(),
            1
        );
        let mut announced = false;
        assert!(!crate::update_startup::announce(
            root,
            &mut announced,
            Some(apply),
            &mut startup.coordinator
        )
        .unwrap());
        let record = db.runner_version(target).unwrap().unwrap();
        assert!(announced && matches!(record.applied_outcome, crate::AppliedOutcome::Applied));
        assert_eq!(record.replaces.as_deref(), Some(previous));
        assert!(record.applied_ms.is_some() && record.apply_failure.is_none());
        assert!(!directory.join(switch::FAILED).exists());
    }
    assert!(!journal.exists());
}

#[test]
fn switch_errors_preserve_the_open_apply_until_settlement() {
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let previous = switch::running_version();
    let target = "2.3.4";
    let listener = UnixListener::bind(root.join("socket")).unwrap();
    let handoff = || {
        let mut switch = switch::Switch::new(root, target.into(), listener.try_clone().unwrap());
        switch.previous = Some(root.join("missing-predecessor"));
        switch.exec(["wrq".into()]).to_string()
    };
    let journal = root.join("update-switch.json");
    assert_eq!(
        OpenApply::read(&root.join("socket"))
            .err()
            .unwrap()
            .downcast::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotADirectory
    );
    serde_json::to_writer(
        File::create(&journal).unwrap(),
        &OpenApply {
            previous: previous.clone(),
            target: target.into(),
            schema: crate::LEDGER_SCHEMA,
            interrupted: false,
            admitted: vec![],
        },
    )
    .unwrap();
    assert!(handoff().contains("cannot activate staged runner version"));
    assert!(journal.exists());
    let marker = switch::binary_of(root, target).with_file_name(switch::FAILED);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "staged: not yet applied\n").unwrap();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    db.version_build_db()
        .pragma_update(None, "user_version", crate::LEDGER_SCHEMA + 1)
        .unwrap();
    assert!(handoff().contains("rollback refused"));
    let record = db.runner_version(target).unwrap().unwrap();
    assert!(record
        .apply_failure
        .unwrap()
        .contains("cannot start version"));
    assert!(marker.exists() && !journal.exists());
}

#[test]
fn watchdog_records_rollback_even_when_previous_exec_cannot_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let target = switch::running_version();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let marker = switch::binary_of(root, &target).with_file_name(switch::FAILED);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let apply = OpenApply {
        previous: "1.2.3".into(),
        target: target.clone(),
        schema: crate::LEDGER_SCHEMA,
        interrupted: false,
        admitted: vec![],
    };
    let journal = root.join("update-switch.json");
    serde_json::to_writer(File::create(&journal).unwrap(), &apply).unwrap();
    let error = apply.armed(root).rollback(root, "health deadline", None);
    assert!(error
        .to_string()
        .contains("cannot go back to version 1.2.3"));
    assert!(
        matches!(db.runner_version(&target).unwrap().unwrap().applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason == "health deadline")
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "health deadline\n");
    assert!(!journal.exists());
}

#[test]
fn latest_ignores_nonstaged_and_invalid_names() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    for (name, staged) in [
        ("2.0.0-9", true),
        ("2.0.0-10", true),
        ("3.0.0", false),
        ("999-invalid", true),
    ] {
        install(root, name, crate::LEDGER_SCHEMA, staged);
    }
    assert_eq!(latest(root).unwrap().as_deref(), Some("2.0.0-10"));
}

#[test]
fn schedule_requires_a_quiet_point_and_hands_off_only_after_backup() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let current = switch::running_version();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, &current, crate::LEDGER_SCHEMA, false);
    install(root, "2.0.0", crate::LEDGER_SCHEMA, true);
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(store, root.into(), config, 0).unwrap();
    let runner =
        Arc::new(wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap());
    let prepare = || PreparedApply::prepare(root, None, false).unwrap();
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    crate::base_prune_tests::delay_call(&fake, engine.path(), "image ls");
    let (client, socket) = std::os::unix::net::UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut request = crate::Request::new("images-base-prune");
    request.id = Some("prune".into());
    crate::base_prune::dispatch(&mut coordinator, &request, socket);
    assert!(coordinator.base_prune_apply.strong_count() > 0);
    let refusal = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    fs::write(engine.path().join("release"), "").unwrap();
    let reply: crate::Response = serde_json::from_reader(client).unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert!(refusal.to_string().contains("prune apply"));
    let lock = coordinator.admission_lock.clone();
    let admission = lock.read().unwrap();
    assert!(prepare()
        .schedule(&mut coordinator, &runner)
        .unwrap_err()
        .to_string()
        .contains("admission"));
    assert_eq!(coordinator.switching_to, None);
    drop(admission);
    let reservation = Arc::clone(&coordinator.dispatched_starts);
    let (resume, parked) = std::sync::mpsc::channel();
    let start = std::thread::spawn(move || {
        let _dispatched = reservation;
        parked
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let _admission = crate::service::admission_guard(&lock).unwrap();
    });
    let pending = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    resume.send(()).unwrap();
    start.join().unwrap();
    assert!(pending.to_string().contains("dispatched start"));

    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='1m'\nimage='test'\n[images.test]\ndockerfile='Dockerfile'\n").unwrap();
    let inputs = wrq_runner::BuildInputs::declared(&source, file.job("test").unwrap())
        .unwrap()
        .unwrap();
    let release = root.join("release-build");
    let release_clone = release.clone();
    fake.on_call(move |_, op| {
        if op.starts_with("build ") {
            while !release_clone.is_file() {
                wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(20));
            }
            return Some(Err(std::io::Error::other("simulated build stop")));
        }
        None
    });
    let mut submission = crate::fixtures::container_submission("probe").unwrap();
    submission.lease = None;
    crate::fixtures::submit(&mut coordinator, submission, crate::service::now()).unwrap();
    let job = coordinator.state.jobs.get("probe").unwrap();
    let (wake, parked) = std::sync::mpsc::channel();
    let (send, received) = std::sync::mpsc::channel();
    let probing_runner = Arc::clone(&runner);
    coordinator.image_checks.track(job, || {
        std::thread::spawn(move || {
            parked.recv_timeout(std::time::Duration::from_secs(2))?;
            send.send(
                probing_runner
                    .builds
                    .request(&inputs, &Default::default())?,
            )?;
            anyhow::bail!("fixture probe finished")
        })
    });
    let pending = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    wake.send(()).unwrap();
    let build = received
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(pending.to_string().contains("image build"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while coordinator.image_checks.probing() {
        assert!(std::time::Instant::now() < deadline, "probe did not return");
        std::thread::yield_now();
    }
    assert!(runner.builds.in_flight());
    let refusal = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    fs::write(release, "").unwrap();
    assert!(refusal.to_string().contains("image build"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while build.result().is_none() {
        assert!(std::time::Instant::now() < deadline, "build did not settle");
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(20));
    }
    let stale = prepare();
    let _newer = [prepare(), prepare()];
    let plan = prepare();
    assert_eq!(
        fs::read_dir(root.join("ledger-backups")).unwrap().count(),
        4
    ); // three copies and the lock
    let refusal = stale.schedule(&mut coordinator, &runner).unwrap_err();
    assert!(refusal.to_string().contains("backup"));
    assert_eq!(coordinator.switching_to, None);
    plan.schedule(&mut coordinator, &runner).unwrap();
    assert_eq!(coordinator.switching_to.as_deref(), Some("2.0.0"));
    assert!(version_history::is_staged(&root.join("versions/2.0.0")));
    let mut tasks = std::collections::BTreeMap::new();
    crate::service::tick(&mut coordinator, &runner, &mut tasks, &mut 0, true, 0).unwrap();
    assert!(tasks.is_empty());
    assert_eq!(
        coordinator.state.jobs["probe"].phase,
        wrq_runner::Phase::Queued
    );

    // The socket acceptor can still serve a queued reload while draining.
    let config_path = root.join("host.toml");
    fs::write(
        &config_path,
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    coordinator.config_path = Some(config_path);
    assert!(coordinator
        .handle(&crate::Request::new("reload"), crate::service::now())
        .unwrap_err()
        .to_string()
        .contains("switch already planned"));
    coordinator.reload_on_signal();
    assert_eq!(
        coordinator
            .take_switch(&std::sync::atomic::AtomicBool::new(false))
            .as_deref(),
        Some("2.0.0")
    );
}
