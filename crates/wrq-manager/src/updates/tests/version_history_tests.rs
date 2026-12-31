use crate::version_history::{create_schema, get, keep, keep_source_failure, PublicationConflict};
use crate::{finish_candidate, AppliedOutcome, SqliteStore, Trigger, VersionRecord, LEDGER_SCHEMA};
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
use wrq_runner::{Outcome, Pause, PauseKind, Phase, Runner, RunnerConfig};

const COMMIT: &str = "abcdef0123456789abcdef0123456789abcdef01";
const VERSION: &str = "0.1.0-abcdef0-20261202T133515Z";

#[test]
fn version_history_preserves_outcome_details_and_source_conflicts() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    create_schema(&db).unwrap();
    let mut record = VersionRecord {
        version: "2.0.0".into(),
        commit: Some("commit".into()),
        trigger: Some(Trigger::Api),
        job_id: Some("job".into()),
        build_started_ms: Some(11),
        build_finished_ms: Some(12),
        build_outcome: Some(Outcome::Paused(Pause::new(
            PauseKind::ResumeFailed,
            "retry",
        ))),
        build_failure: Some("build".into()),
        binary_sha256: Some("hash".into()),
        ledger_schema: Some(7),
        schema_changing: Some(false),
        applied_ms: Some(13),
        replaces: Some("1.0.0".into()),
        applied_outcome: AppliedOutcome::RolledBack("rollback".into()),
        ended_ms: Some(14),
        settled_ms: Some(u64::MAX),
        apply_failure: Some("apply".into()),
    };
    keep(&db, &record).unwrap();
    let before = serde_json::to_value(&record).unwrap();
    let tx = db.unchecked_transaction().unwrap();
    record.build_outcome = Some(Outcome::Failed(-12));
    let error = keep_source_failure(&tx, &record).unwrap_err();
    assert!(error.downcast_ref::<PublicationConflict>().is_some());
    tx.commit().unwrap();
    let stored = get(&db, &record.version).unwrap().unwrap();
    assert_eq!(serde_json::to_value(stored).unwrap(), before);

    keep(&db, &record).unwrap();
    let stored = get(&db, &record.version).unwrap().unwrap();
    assert_eq!(stored.build_outcome, Some(Outcome::Failed(-12)));
    record.build_outcome = Some(Outcome::Error("step failed".into()));
    record.applied_outcome = AppliedOutcome::Applied;
    keep(&db, &record).unwrap();
    let stored = get(&db, &record.version).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(stored).unwrap(),
        serde_json::to_value(record).unwrap()
    );
}

#[test]
fn version_history_rejects_unrecognized_stored_tags() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    create_schema(&db).unwrap();
    db.execute_batch(
        "PRAGMA ignore_check_constraints = ON;
         INSERT INTO runner_versions (version, trigger, applied_outcome)
         VALUES ('bad-trigger', 'timer', 'applied'), ('bad-outcome', 'api', 'pending');
         PRAGMA ignore_check_constraints = OFF;",
    )
    .unwrap();
    for (version, expected) in [
        ("bad-trigger", "unknown runner version trigger timer"),
        (
            "bad-outcome",
            "unknown runner version applied outcome pending",
        ),
    ] {
        let Err(error) = get(&db, version) else {
            panic!("accepted invalid history for {version}");
        };
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn version_history_keeps_latest_200_rows() {
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    for n in 0..201 {
        store
            .record_runner_version(&VersionRecord {
                version: n.to_string(),
                ..VersionRecord::default()
            })
            .unwrap();
    }
    assert!(store.runner_version("0").unwrap().is_none());
    assert_eq!(store.runner_version("200").unwrap().unwrap().version, "200");
}

#[test]
fn version_build_store_does_not_create_a_missing_ledger() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("missing.sqlite");
    assert!(SqliteStore::open_version_build(&path).is_err());
    assert!(SqliteStore::read_versions_now(&path).is_err());
    assert!(!path.exists());
}

#[test]
fn version_build_store_rejects_a_non_database_file_without_changing_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("broken.sqlite");
    let broken = [b'x'; 1024];
    fs::write(&path, broken).unwrap();
    assert!(SqliteStore::open_version_build(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), broken);
}

#[test]
fn version_history_rolls_back_the_insert_if_trim_fails() {
    let store = SqliteStore::open(":memory:".as_ref()).unwrap();
    for n in 0..200 {
        store
            .record_runner_version(&VersionRecord {
                version: n.to_string(),
                ..VersionRecord::default()
            })
            .unwrap();
    }
    store
        .version_build_db()
        .execute_batch(
            "CREATE TRIGGER reject_trim BEFORE DELETE ON runner_versions
         BEGIN SELECT RAISE(ABORT, 'fixture rejected trim'); END;",
        )
        .unwrap();
    let record = VersionRecord {
        version: "200".into(),
        ..VersionRecord::default()
    };
    let error = store.record_runner_version(&record).unwrap_err();
    assert!(error.to_string().contains("fixture rejected trim"));
    assert!(store.runner_version("200").unwrap().is_none());
    assert!(store.runner_version("0").unwrap().is_some());
    store
        .version_build_db()
        .execute_batch("DROP TRIGGER reject_trim")
        .unwrap();
    store.record_runner_version(&record).unwrap();
    assert!(store.runner_version("0").unwrap().is_none());
    assert!(store.runner_version("200").unwrap().is_some());
}

#[test]
fn version_history_reports_an_insert_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_version BEFORE INSERT ON runner_versions
         BEGIN SELECT RAISE(ABORT, 'fixture rejected version'); END;",
    )
    .unwrap();
    let record = VersionRecord {
        version: "1.0.0".into(),
        ..VersionRecord::default()
    };
    let error = store.record_runner_version(&record).unwrap_err();
    assert!(error.to_string().contains("fixture rejected version"));
    assert!(store.runner_version(&record.version).unwrap().is_none());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "both outcomes share one Fake Docker fixture"
)]
fn version_history_collects_only_a_successful_candidate() {
    use crate::version_build_service::{
        prepare,
        tests::{assert_redacted, git_for_commit, private_update},
    };
    use std::sync::atomic::AtomicBool;
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let fixture = root.join("fixture");
    let output = fixture.join("work/candidate");
    fs::create_dir_all(output.join("ui")).unwrap();
    fs::write(output.join("ui/index.html"), "<!doctype html>").unwrap();
    let binary = output.join("wrq");
    fs::write(&binary, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        output.join("manifest.toml"),
        format!(
            "version = {VERSION:?}\nprotocol = 5\nledger_schema = {}\n",
            LEDGER_SCHEMA + 1
        ),
    )
    .unwrap();
    let entry = fixture.join("usr/local/share/wrq-build/runner-version-build.sh");
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    fs::write(
        &entry,
        format!("#!/bin/sh\n[ \"$#\" = 4 ] && [ \"$1\" = https://forge.invalid/wrq ] && [ \"$3\" = {COMMIT} ] && [ \"$4\" = {VERSION} ] || exit 64\nif [ \"$2\" = broken ]; then echo failed >&2; exit 19; fi\n[ \"$2\" = main ] && [ \"$(cat wrq-source.tar)\" = source-only ] && [ ! -e .git ] && [ ! -e fetch-token ] && [ -z \"${{GIT_CONFIG_VALUE_0:-}}\" ]\n"),
    )
    .unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
    fake.image("wrq-version-fixture:latest", &fixture);
    let path = root.join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let runner = Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap();
    let (mut job, _) = crate::runner_service_tests::submitted(root);
    job.job_file = include_str!("../../../../../.wrq.toml")
        .replace("tools = true", "tools = false")
        .replace(
            "volumes = [\"cargo-registry\", \"sccache\"]",
            "volumes = []",
        );
    job.name = "runner-version".into();
    for (id, branch, expected) in [
        ("runner-version-good", "main", Outcome::Passed),
        ("runner-version-bad", "broken", Outcome::Failed(19)),
    ] {
        job.id = id.into();
        job.tree = root.join(id);
        job.cpu_ids = vec![0, 1];
        job.args = ["https://forge.invalid/wrq", branch, COMMIT, VERSION]
            .map(str::to_owned)
            .into();
        fs::create_dir_all(job.tree.join("docker.compose")).unwrap();
        if branch == "main" {
            let config = private_update(root);
            let build =
                crate::VersionBuild::new(&job.args[0], branch, COMMIT, VERSION, Trigger::Api)
                    .unwrap();
            let submission = prepare(
                id,
                &build,
                &job.tree,
                &AtomicBool::new(false),
                &git_for_commit(root, false, COMMIT),
                Some(&config),
            )
            .unwrap();
            assert_eq!(submission.args, job.args);
        } else {
            fs::write(job.tree.join("wrq-source.tar"), "source-only").unwrap();
        }
        assert!(!job.tree.join("fetch-token").exists());
        fs::write(
            job.tree.join("docker.compose/runner-version.yml"),
            "services:\n  job:\n    image: wrq-version-fixture:latest\n    working_dir: /work\n",
        )
        .unwrap();
        let admission = wrq_core::Admission {
            id: wrq_core::JobId::new(id),
            cpus: vec![0, 1],
            cpu_rounded_from: None,
            borrowed: vec![],
            memory_mib: 512,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: 0,
            tests_pool: (branch == "main").then(|| wrq_core::TestsShare {
                ids: vec![0, 1],
                cpus: 1,
                lent: false,
            }),
        };
        let mut marked = false;
        let started = crate::service::start_job(
            &crate::forge_adapter::Forgejo,
            &runner,
            &job,
            &admission,
            None,
            None,
            Some(&mut || {
                marked = true;
                Ok(())
            }),
        )
        .unwrap();
        assert!(
            marked,
            "version builds must record their fence before Compose create"
        );
        assert_eq!(started.timeout_ms, u64::MAX);
        assert_eq!(started.memory_limit, 512 << 20);
        let attempt = (0..30)
            .find_map(|_| {
                let attempt = runner.poll(id).unwrap();
                if attempt.phase == Phase::Ended {
                    return Some(attempt);
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
                None
            })
            .expect("build job did not settle");
        assert_eq!(attempt.outcome, Some(expected.clone()));
        assert_redacted(&format!("{:?}", fake.calls()));
        job.id = id.into();
        job.phase = attempt.phase;
        job.outcome.clone_from(&attempt.outcome);
        job.ended_ms = attempt.ended_ms;
        let version = if expected == Outcome::Passed {
            VERSION
        } else {
            "failed-test-version"
        };
        let target = root.join("versions");
        if expected == Outcome::Passed {
            // Fault after writing history and the marker, before the final rename.
            fs::write(&target, "not a directory").unwrap();
            assert!(finish_candidate(&store, root, &job, version, COMMIT, Trigger::Api).is_err());
            assert!(store.runner_version(version).unwrap().is_some());
            fs::remove_file(&target).unwrap();
            drop(store);
            store = SqliteStore::open(&path).unwrap();
        }
        let record = finish_candidate(&store, root, &job, version, COMMIT, Trigger::Api).unwrap();
        assert_eq!(record.job_id.as_deref(), Some(id));
        assert_eq!(record.build_outcome, Some(expected.clone()));
        let candidate = root.join(format!("candidate-{id}"));
        if expected == Outcome::Passed {
            assert_eq!(record.binary_sha256.as_deref().unwrap().len(), 64);
            assert_eq!(record.schema_changing, Some(true));
            let staged = root.join("versions").join(version);
            assert!(!candidate.exists());
            assert!(staged.join("ui/index.html").is_file());
            assert!(staged.join("manifest.toml").is_file());
            assert_eq!(
                fs::read_to_string(staged.join("failed")).unwrap(),
                "staged: not yet applied\n"
            );
            assert!(matches!(
                record.applied_outcome,
                crate::AppliedOutcome::NeverApplied
            ));
            assert_eq!(crate::switch::newer_than(root, "0.0.0").unwrap(), None);
            assert_eq!(
                fs::read(staged.join("wrq")).unwrap(),
                fs::read(&binary).unwrap()
            );
            assert_eq!(
                finish_candidate(&store, root, &job, version, COMMIT, Trigger::Api)
                    .unwrap()
                    .binary_sha256,
                record.binary_sha256
            );
            let mut other = job.clone();
            other.id = "different-build".into();
            let error = finish_candidate(&store, root, &other, version, COMMIT, Trigger::Api)
                .err()
                .unwrap();
            assert!(error.to_string().contains("different build"));
            fs::write(staged.join("wrq"), "changed binary").unwrap();
            let error = finish_candidate(&store, root, &job, version, COMMIT, Trigger::Api)
                .err()
                .unwrap();
            assert!(error.to_string().contains("does not match its record"));
            fs::copy(&binary, staged.join("wrq")).unwrap();
        } else {
            assert!(record.build_failure.unwrap().contains("19"));
            assert!(!candidate.exists());
            assert!(runner
                .logs(id)
                .unwrap()
                .iter()
                .any(|line| line.text == "failed"));
        }
    }
    job.id = "build-missing-output".into();
    job.outcome = Some(Outcome::Passed);
    let invalid =
        finish_candidate(&store, root, &job, "missing-output", COMMIT, Trigger::Api).unwrap();
    assert!(matches!(invalid.build_outcome, Some(Outcome::Error(_))));
    assert!(invalid.build_failure.is_some());
    assert!(!root.join("candidate-build-missing-output").exists());
    assert_eq!(fs::read_dir(root.join("versions")).unwrap().count(), 1);
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store
            .runner_version(VERSION)
            .unwrap()
            .unwrap()
            .commit
            .as_deref(),
        Some(COMMIT)
    );
    fake.docker(&["image", "rm", "wrq-version-fixture:latest"]);
}
