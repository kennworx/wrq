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

// r[verify storage.schema-confirmation]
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
    let mut history = crate::FallbackHistory::default();
    history.good.enroll("1.0.0", &crate::Facts::of_this_build());
    history.save(root).unwrap();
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
        let path = backup(
            root,
            &format!("1.0.{i}"),
            wrq_core::UnixMillis::from_millis(100),
        )
        .unwrap();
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
