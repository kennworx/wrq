#[test]
fn classify_unreadable_attempt_preserves_path_and_requires_confirmed_absence() {
    use crate::retention::{classify_unreadable_attempt, UnreadableAttemptAction};
    use std::path::PathBuf;

    let path = PathBuf::from("/attempt/attempts.sqlite");
    for presence in [Ok(true), Err("Docker unavailable")] {
        assert_eq!(
            classify_unreadable_attempt(presence, path.clone()),
            UnreadableAttemptAction::KeepRunningWithFault { path: path.clone() }
        );
    }
    assert_eq!(
        classify_unreadable_attempt(Ok::<_, &str>(false), path.clone()),
        UnreadableAttemptAction::SettleError { path }
    );
}

#[test]
fn listing_preserves_readable_and_unreadable_attempts() {
    use crate::retention::ListedAttempt;

    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let mut good = crate::retention_tests::attempt();
    good.id = "good".into();
    good.phase = crate::Phase::Ended;
    good.cleaned = true;
    std::fs::create_dir(runner.directory("good")).unwrap();
    runner.save(&good).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    let attempts = runner.directory("broken").parent().unwrap().to_path_buf();
    let _ = crate::SqliteAttemptDb::open(&attempts).unwrap();
    let db_path = attempts.join("attempts.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('broken', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    std::fs::create_dir(runner.directory("missing")).unwrap();

    let listed = runner.list_attempts(None, |_| {}).unwrap();
    assert!(listed
        .iter()
        .any(|entry| matches!(entry, ListedAttempt::Readable(attempt) if attempt.id == "good")));
    assert!(listed.iter().any(|entry| matches!(entry, ListedAttempt::Unreadable { id, path: found, .. } if id == "broken" && found == &db_path)));
    assert!(listed.iter().any(|entry| matches!(entry, ListedAttempt::Unreadable { id, path: found, error } if id == "missing" && found == &db_path && error.contains("read attempt state"))));

    std::fs::create_dir(runner.directory("INVALID")).unwrap();
    assert!(matches!(
        runner.list_attempts(None, |_| {}),
        Err(crate::Error::Invalid(_))
    ));
}

#[test]
fn listing_reports_unreadable_before_a_later_fatal_error() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    let attempts = runner.directory("broken").parent().unwrap().to_path_buf();
    let _ = crate::SqliteAttemptDb::open(&attempts).unwrap();
    let db_path = attempts.join("attempts.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('broken', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    let mut reports = Vec::new();
    let result = runner.list_attempts_from(
        vec!["broken".into(), "INVALID".into()],
        None,
        |_| {},
        |id, path, error| {
            reports.push((id.to_owned(), path.to_path_buf(), error.to_owned()));
        },
    );
    assert!(matches!(result, Err(crate::Error::Invalid(_))));
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].0, "broken");
    assert_eq!(reports[0].1, db_path);
}

#[test]
fn maintenance_skips_an_unreadable_attempt() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let broken = runner.directory("broken");
    std::fs::create_dir(&broken).unwrap();
    let attempts = runner.directory("broken").parent().unwrap().to_path_buf();
    let _ = crate::SqliteAttemptDb::open(&attempts).unwrap();
    let db_path = attempts.join("attempts.sqlite");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('broken', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    let error = runner.recover_attempt("broken").unwrap_err().to_string();
    assert!(!error.is_empty(), "{error}");
    runner.maintain_with(|| {}).unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "keep both timed passes and their Docker fixture together"
)]
fn startup_checks_thirteen_jobs_in_parallel_without_reordering_or_hiding_inspect_faults() {
    use crate::retention::{ListedAttempt, Startup};
    use std::{
        collections::BTreeSet,
        fs,
        num::NonZeroUsize,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let tree = dir.path().canonicalize().unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let ids: Vec<_> = (0..13).rev().map(|n| format!("job-{n:02}")).collect();
    let start = |id: &String| {
        runner
            .start(crate::RunRequest {
                id,
                tree: &tree,
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap()
            .main_container_id
            .unwrap()
    };
    let containers = std::thread::scope(|scope| {
        let tasks: Vec<_> = ids.iter().map(|id| scope.spawn(|| start(id))).collect();
        tasks
            .into_iter()
            .map(|task| task.join().unwrap())
            .collect::<Vec<_>>()
    });
    let bad = containers[5].clone();
    fake.corrupt_container_json(&bad);
    fake.on_call(move |_engine, op| {
        if op.starts_with("inspect ") {
            crate::clock::sleep_blocking(std::time::Duration::from_millis(120));
        }
        None
    });
    let running: BTreeSet<_> = ids.iter().cloned().chain(["missing".into()]).collect();
    let check = |bound| {
        let checked = AtomicUsize::new(0);
        let start = Instant::now();
        let listed = runner
            .list_attempts_from(
                ids.clone(),
                Some(Startup {
                    running: &running,
                    withdraw_freezes: &BTreeSet::new(),
                    parallelism: NonZeroUsize::new(bound).unwrap(),
                    checked: &|| {
                        checked.fetch_add(1, Ordering::Relaxed);
                    },
                }),
                |_| {},
                |_, _, _| {},
            )
            .unwrap();
        let elapsed = start.elapsed();
        assert_eq!(checked.load(Ordering::Relaxed), running.len());
        let facts: Vec<_> = listed
            .into_iter()
            .map(|entry| match entry {
                ListedAttempt::Readable(attempt) => {
                    (attempt.id, Some((attempt.phase, attempt.outcome)))
                }
                ListedAttempt::Unreadable { id, path, .. } => {
                    assert_eq!(path, runner.directory(&id));
                    (id, None)
                }
                ListedAttempt::Quarantined(path) => panic!("unexpected quarantine: {path:?}"),
            })
            .collect();
        (elapsed, facts)
    };
    let (serial, expected) = check(1);
    let (parallel, actual) = check(8);
    fake.clear_hook();
    std::thread::scope(|scope| {
        for id in &ids {
            scope.spawn(|| {
                runner
                    .stop(&mut runner.attempt(id).unwrap(), crate::Outcome::Cancelled)
                    .unwrap()
            });
        }
    });
    assert!(serial >= Duration::from_millis(13 * 100), "{serial:?}");
    assert!(
        parallel < serial / 2,
        "parallel {parallel:?}, serial {serial:?}"
    );
    assert_eq!(actual, expected);
    assert_eq!(actual[5], (ids[5].clone(), None));
    for (index, (id, facts)) in actual.into_iter().enumerate() {
        assert_eq!(id, ids[index]);
        if index != 5 {
            assert_eq!(facts, Some((crate::Phase::Running, None)));
        }
    }
}

// r[verify jobs.runner-recovery]
#[test]
fn startup_publishes_completed_attempts_in_legacy_serial_order() {
    use crate::retention::Startup;
    use std::{collections::BTreeSet, fs, num::NonZeroUsize, time::Duration};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let check = |name: &str, parallel: bool| {
        let state = root.join(name);
        let config = crate::RunnerConfig::default();
        let runner = crate::Runner::open(state.clone(), config.clone()).unwrap();
        let ids = vec!["first".to_owned(), "second".to_owned()];
        let mut containers = Vec::new();
        for id in &ids {
            let attempt = runner
                .start(crate::RunRequest {
                    id,
                    tree: &root,
                    job: file.job("probe").unwrap(),
                    cpu_ids: &[0],
                    args: &[],
                    project: "test",
                    worktree: "/test",
                    owner: None,
                    tests_pool: None,
                })
                .unwrap();
            let container = attempt.main_container_id.unwrap();
            fake.kill_for_memory(&container);
            containers.push(container);
        }
        drop(runner);
        let runner = crate::Runner::open(state, config).unwrap();
        let checked = root.join("first-completion");
        let overtook = root.join("second-overtook-first");
        if parallel {
            let first = containers[0].clone();
            let checked = checked.clone();
            let overtook = overtook.clone();
            fake.on_call(move |_engine, op| {
                if op == format!("inspect {first}") {
                    for _ in 0..150 {
                        if checked.exists() {
                            let _ = fs::write(&overtook, "");
                            break;
                        }
                        crate::clock::sleep_blocking(Duration::from_millis(10));
                    }
                }
                None
            });
        }
        let running: BTreeSet<_> = ids.iter().cloned().collect();
        let note_checked = || {
            fs::write(&checked, "").unwrap();
        };
        let mut settled = Vec::new();
        runner
            .list_attempts_from(
                ids,
                parallel.then_some(Startup {
                    running: &running,
                    withdraw_freezes: &BTreeSet::new(),
                    parallelism: NonZeroUsize::new(2).unwrap(),
                    checked: &note_checked,
                }),
                |attempt| settled.push((attempt.id.clone(), attempt.outcome.clone())),
                |_, _, _| {},
            )
            .unwrap();
        fake.clear_hook();
        if parallel {
            assert!(
                overtook.exists(),
                "the second check must complete before the first"
            );
        }
        settled
    };
    let serial = check("serial", false);
    assert_eq!(
        serial,
        [
            ("first".into(), Some(crate::Outcome::Oom)),
            ("second".into(), Some(crate::Outcome::Oom)),
        ]
    );
    assert_eq!(check("parallel", true), serial);
}

// r[verify jobs.unreadable-attempt]
#[test]
fn unreadable_attempt_stops_sweep_until_directory_is_removed() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = std::fs::canonicalize(dir.path()).unwrap().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let runner = crate::Runner::open(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            scratch_dir: Some(scratch.clone()),
            orphan_grace: std::time::Duration::ZERO,
            ..Default::default()
        },
    )
    .unwrap();
    let stale = scratch
        .join(runner.instance())
        .join("project/readable/target");
    std::fs::create_dir_all(&stale).unwrap();
    let label_runner = format!("wrq.runner={}", runner.instance());
    let label_host = format!("wrq.host={}", runner.config().host);
    let created = fake.docker(&[
        "create",
        "--name",
        "old",
        "--label",
        &label_runner,
        "--label",
        &label_host,
        "--label",
        "wrq.job=readable",
        "--label",
        "wrq.created=1",
        "alpine:3.20",
    ]);
    assert_eq!(created.code, 0);
    let mut readable = crate::retention_tests::attempt();
    readable.id = "readable".into();
    readable.phase = crate::Phase::Ended;
    readable.cleaned = true;
    std::fs::create_dir(runner.directory(&readable.id)).unwrap();
    runner.save(&readable).unwrap();
    let broken = runner.directory("broken");
    std::fs::create_dir(&broken).unwrap();
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "broken-live",
            "--label",
            &label_runner,
            "--label",
            &label_host,
            "--label",
            "wrq.job=broken",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(stale.exists());
    assert_eq!(fake.docker(&["inspect", "old"]).code, 0);
    assert_eq!(fake.docker(&["rm", "-f", "broken-live"]).code, 0);
    std::fs::remove_dir(&broken).unwrap();
    runner.maintain_with(|| {}).unwrap();
    assert!(!stale.exists());
    assert_ne!(fake.docker(&["inspect", "old"]).code, 0);
}

#[test]
fn unreadable_attempt_without_container_allows_orphan_sweep() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            orphan_grace: std::time::Duration::ZERO,
            ..Default::default()
        },
    )
    .unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    let attempts = runner.directory("broken").parent().unwrap().to_path_buf();
    let _ = crate::SqliteAttemptDb::open(&attempts).unwrap();
    let path = attempts.join("attempts.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('broken', 'invalid', 0, 0, 0, 1)",
        [],
    )
    .unwrap();
    std::fs::write(
        runner.directory("broken").join(crate::retention::UNREADABLE_EVIDENCE),
        "interrupted",
    )
    .unwrap();
    std::fs::create_dir(runner.directory("broken.unreadable")).unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "old",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=orphan",
            "--label",
            "wrq.created=1",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(
        !runner.has_attempt("broken").unwrap(),
        "the unreadable row must be quarantined when Docker confirms no owner; calls: {:?}",
        fake.calls()
    );
    let swept = fake.docker(&["inspect", "old"]).code != 0;
    if !swept {
        fake.docker(&["rm", "-f", "old"]);
    }
    assert!(
        swept,
        "unreadable {} still blocked the sweep",
        path.display()
    );
    let quarantine = runner.directory("broken.unreadable.1");
    let (source, error, observed): (String, String, i64) = crate::snapshot_db::load(
        &quarantine.join(crate::retention::UNREADABLE_EVIDENCE),
        |db| db.query_row("SELECT path, error, observed_at_ms FROM unreadable_attempt", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        }),
    ).unwrap();
    assert_eq!(source, path.to_string_lossy());
    assert!(error.contains("invalid attempt phase"));
    assert!(observed >= 0);
    runner.maintain_with(|| {}).unwrap();
    assert!(quarantine.is_dir());
    assert!(!runner.directory("broken.unreadable.2").exists());
}
