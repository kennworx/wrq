use crate::runner::boot_id;

#[test]
fn startup_with_missing_scratch_root_continues_without_scratch() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = std::fs::canonicalize(dir.path()).unwrap().join("missing");
    let runner = crate::Runner::new(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            scratch_dir: Some(scratch),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(runner.scratch.is_none());
    assert!(runner.config().scratch_dir.is_some());
}

#[test]
fn startup_creates_instance_scratch_directory() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = std::fs::canonicalize(dir.path()).unwrap().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let runner = crate::Runner::new(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            scratch_dir: Some(scratch.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(scratch.join(runner.instance()).is_dir());
    assert!(runner.scratch.is_some());
}

#[test]
fn scratch_startup_diagnostics_name_the_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let missing = root.join("missing");
    let error = crate::scratch_dirs::startup(&missing, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&missing.display().to_string()) && error.contains("does not exist"));
    let file = root.join("file");
    std::fs::write(&file, "").unwrap();
    let error = crate::scratch_dirs::startup(&file, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&file.display().to_string()) && error.contains("not a directory"));
    let inaccessible = file.join("child");
    let error = crate::scratch_dirs::startup(&inaccessible, "instance")
        .err()
        .unwrap();
    assert!(
        error.contains(&inaccessible.display().to_string()) && error.contains("cannot inspect")
    );
    let instance = root.join("instance");
    std::fs::write(&instance, "").unwrap();
    let error = crate::scratch_dirs::startup(&root, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&instance.display().to_string()) && error.contains("cannot open"));
}

#[cfg(unix)]
#[test]
fn startup_disables_scratch_when_instance_is_inaccessible() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let instance = root.join("instance");
    std::fs::create_dir(&instance).unwrap();
    std::fs::set_permissions(&instance, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can access mode-000 directories; the procfs probe below covers the root-run gate.
    if std::fs::read_dir(&instance).is_err() {
        let error = crate::scratch_dirs::startup(&root, "instance")
            .err()
            .unwrap();
        assert!(error.contains(&instance.display().to_string()), "{error}");
    }
    std::fs::set_permissions(&instance, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn scratch_startup_reports_unwritable_root() {
    // procfs does not permit arbitrary files, even to a root process in the gate container.
    let root = std::path::Path::new("/proc");
    let error = crate::scratch_dirs::startup(root, "instance")
        .err()
        .unwrap();
    assert!(error.contains(&root.display().to_string()) && error.contains("not writable"));
    let error = crate::scratch_dirs::check_instance(root).unwrap_err();
    assert!(error.contains("/proc") && error.contains("not writable"));
    let error =
        crate::scratch_dirs::check_instance(&root.join("no-such-wrq-instance")).unwrap_err();
    assert!(error.contains("no-such-wrq-instance") && error.contains("not readable"));
}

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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid json')",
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid json')",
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid json')",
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('broken', 'Running', 0, 0, 0, 1, 'invalid json')",
        [],
    )
    .unwrap();
    std::fs::write(
        runner.directory("broken").join("unreadable-error.json"),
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
    let evidence: serde_json::Value =
        serde_json::from_slice(&std::fs::read(quarantine.join("unreadable-error.json")).unwrap())
            .unwrap();
    assert_eq!(evidence["path"], path.to_string_lossy().as_ref());
    assert!(evidence["error"]
        .as_str()
        .unwrap()
        .contains("expected value"));
    assert!(evidence["observed_at"].is_u64());
    runner.maintain_with(|| {}).unwrap();
    assert!(quarantine.is_dir());
    assert!(!runner.directory("broken.unreadable.2").exists());
}

#[test]
fn saving_attempt_state_coalesces_small_json_writes() {
    #[derive(Default)]
    struct CountWrites {
        calls: usize,
        bytes: Vec<u8>,
    }
    impl std::io::Write for CountWrites {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let attempt = crate::retention_tests::attempt();
    let mut writer = CountWrites::default();
    crate::runner::write_attempt_state(&mut writer, &attempt, std::path::Path::new("state.new"))
        .unwrap();
    assert_eq!(writer.bytes, serde_json::to_vec(&attempt).unwrap());
    assert_eq!(
        writer.calls,
        1,
        "a {}-byte attempt save",
        writer.bytes.len()
    );
}

#[test]
fn saving_attempt_state_reports_buffered_write_failure() {
    use std::io::{self, Write};

    struct FullDisk;
    impl Write for FullDisk {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // This small fixture fits in the buffer, so the write fails at the explicit flush.
    let attempt = crate::retention_tests::attempt();
    let staging = std::path::Path::new("attempts/job/state.new");
    let error = crate::runner::write_attempt_state(FullDisk, &attempt, staging).unwrap_err();
    assert!(matches!(
        &error,
        crate::Error::Io(error) if error.kind() == io::ErrorKind::StorageFull
    ));
    assert!(error
        .to_string()
        .contains("flush attempt state attempts/job/state.new:"));
}

#[test]
fn cleanup_io_failure_never_quarantines_readable_ended_attempt() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.id = "ended".into();
    attempt.host = runner.config().host.clone();
    attempt.phase = crate::Phase::Ended;
    attempt.outcome = Some(crate::Outcome::Passed);
    attempt.cleaned = false;
    std::fs::create_dir(runner.directory("ended")).unwrap();
    runner.save(&attempt).unwrap();
    std::fs::create_dir(runner.directory("ended").join("state.new")).unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "ended-container",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=ended",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert_ne!(fake.docker(&["inspect", "ended-container"]).code, 0);
    assert!(!runner.directory("ended.unreadable").exists());
    assert_eq!(
        runner.attempt("ended").unwrap().outcome,
        Some(crate::Outcome::Passed)
    );
}

#[test]
fn unreadable_attempt_with_container_is_not_quarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "live",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=broken",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(runner.directory("broken").exists());
    assert!(!runner.directory("broken.unreadable").exists());
    assert_eq!(fake.docker(&["rm", "-f", "live"]).code, 0);
}

#[test]
fn legacy_ci_socket_quarantine_is_ignored_until_its_container_is_gone() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let legacy = runner.directory("ci-sockets.unreadable");
    let socket_dir = legacy.join("ci-job/socket");
    std::fs::create_dir_all(&socket_dir).unwrap();
    std::fs::write(legacy.join("unreadable-error.json"), "{}").unwrap();
    let empty = runner.directory("ci-sockets.unreadable.1");
    std::fs::create_dir(&empty).unwrap();
    let placement = runner.directory("ci-sockets");
    std::fs::create_dir(&placement).unwrap();
    let other = runner.directory("broken.unreadable");
    std::fs::create_dir(&other).unwrap();
    let listed = runner.list_attempts(None, |_| {}).unwrap();
    assert!(
        matches!(&listed[..], [crate::retention::ListedAttempt::Quarantined(path)] if path == &other)
    );

    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    let mount = format!("{}:/run/wrq-ci", socket_dir.display());
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "one-job",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=ci-job",
            "-v",
            &mount,
            "alpine:3.20",
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(socket_dir.is_dir());
    assert!(!empty.exists());
    assert_eq!(fake.docker(&["rm", "-f", "one-job"]).code, 0);
    runner.maintain_with(|| {}).unwrap();
    assert!(!legacy.exists());
    assert!(placement.is_dir());
    assert!(other.is_dir());
}

#[test]
fn docker_failure_keeps_unreadable_attempt_unquarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    fake.on_call(|_, _| Some(Err(std::io::Error::other("docker failed"))));
    runner.maintain_with(|| {}).unwrap();
    assert!(runner.directory("broken").is_dir());
    assert!(!runner.directory("broken.unreadable").exists());
}

#[test]
fn symlink_faults_are_rate_limited_per_path() {
    let mut faults = std::collections::BTreeMap::new();
    let now = std::time::Instant::now();
    let a = std::path::Path::new("/a");
    let b = std::path::Path::new("/b");
    assert!(crate::retention::symlink_report_due(&mut faults, a, now));
    assert!(!crate::retention::symlink_report_due(
        &mut faults,
        a,
        now + std::time::Duration::from_secs(59)
    ));
    assert!(crate::retention::symlink_report_due(
        &mut faults,
        b,
        now + std::time::Duration::from_secs(59)
    ));
    assert!(crate::retention::symlink_report_due(
        &mut faults,
        a,
        now + std::time::Duration::from_secs(60)
    ));
}

#[test]
fn symlinked_unreadable_attempt_is_not_quarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let saved = b"outside-sentinel".to_vec();
    std::fs::write(outside.join("sentinel"), &saved).unwrap();
    let path = runner.directory("broken");
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    let mut messages = Vec::new();
    let listed = runner
        .list_attempts_from(
            vec!["broken".into()],
            None,
            |_| {},
            |_, path, error| messages.push((path.to_owned(), error.to_owned())),
        )
        .unwrap();
    assert!(matches!(
        &listed[0],
        crate::retention::ListedAttempt::Unreadable { .. }
    ));
    assert_eq!(messages[0].0, path);
    assert!(messages[0].1.contains("is a symlink"));
    assert!(messages[0].1.contains(&outside.display().to_string()));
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
    assert_eq!(fake.docker(&["inspect", "old"]).code, 0);
    assert_eq!(fake.docker(&["rm", "-f", "old"]).code, 0);
    assert_eq!(std::fs::read(outside.join("sentinel")).unwrap(), saved);
    assert!(runner.directory("broken").is_symlink());
    assert!(!outside.join("unreadable-error.json").exists());
    assert!(!runner.directory("broken.unreadable").exists());
}

#[test]
fn recovery_missing_state_names_step_and_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let attempt_dir = runner.directory("missing");
    std::fs::create_dir(&attempt_dir).unwrap();
    let error = runner.recover_attempt("missing").unwrap_err().to_string();
    assert!(error.contains("read attempt state"), "{error}");
    assert!(error.contains("attempts.sqlite"), "{error}");
}

#[test]
fn recovery_unreadable_attempts_names_step_and_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let root = runner
        .directory("placeholder")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&root).is_ok() {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let error = runner.maintain_with(|| {}).unwrap_err().to_string();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(error.contains("list attempt directory"), "{error}");
    assert!(error.contains(&root.display().to_string()), "{error}");
}

#[test]
fn startup_invalid_parent_names_step_and_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("not-a-directory");
    std::fs::write(&root, "file").unwrap();
    let path = root.join("attempts");
    let error = match crate::Runner::open(path.clone(), crate::RunnerConfig::default()) {
        Ok(_) => panic!("expected startup failure"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("create runner directory"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn startup_unreadable_directory_names_step_and_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let blocked = dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can traverse mode-000 directories; there is no permission failure to test then.
    if std::fs::read_dir(&blocked).is_ok() {
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let path = blocked.join("attempts");
    let error = match crate::Runner::open(path.clone(), crate::RunnerConfig::default()) {
        Ok(_) => panic!("expected startup failure"),
        Err(error) => error.to_string(),
    };
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(error.contains("create runner directory"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn cap_stop_uses_persisted_containers_before_listing() {
    check_cap_stop_container_identities(false, false, 0);
}

#[test]
fn cap_stop_legacy_attempt_lists_containers() {
    check_cap_stop_container_identities(true, false, 0);
}

#[test]
fn cap_stop_unfreezes_recorded_containers() {
    check_cap_stop_container_identities(false, true, 0);
}

#[test]
fn cap_stop_settles_when_a_recorded_sidecar_disappears() {
    check_cap_stop_container_identities(false, false, 1);
}

#[test]
fn cap_stop_settles_when_recorded_main_disappears() {
    check_cap_stop_container_identities(false, false, 2);
}

#[test]
fn cap_stop_unpause_completed_before_timeout_reconciles() {
    check_cap_stop_container_identities(false, true, 4);
}

#[test]
fn cap_stop_unpause_skips_running_sidecar() {
    check_cap_stop_container_identities(false, true, 3);
}

#[test]
fn cap_stop_unpause_skips_missing_sidecar() {
    check_cap_stop_container_identities(false, true, 5);
}

#[test]
fn cap_stop_frozen_inspection_timeout_retries() {
    check_cap_stop_container_identities(false, true, 6);
}

fn check_cap_stop_container_identities(legacy: bool, frozen: bool, missing: u8) {
    use crate::{Outcome, Pause, PauseKind, RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            docker_call_deadline: if missing == 3 || missing == 4 || missing == 6 {
                std::time::Duration::from_millis(200)
            } else {
                RunnerConfig::default().docker_call_deadline
            },
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-identity",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let ids = attempt
        .container_identities
        .as_ref()
        .unwrap()
        .iter()
        .map(|identity| identity.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let mut removed_id = None;
    if missing == 1 || missing == 2 {
        let main = attempt.main_container_id.as_ref().unwrap();
        let id = ids
            .iter()
            .find(|id| (**id == *main) == (missing == 2))
            .unwrap()
            .clone();
        fake.docker(&["rm", "--force", &id]);
        removed_id = Some(id);
    }
    if legacy {
        attempt.container_identities = None;
    }
    if frozen {
        attempt = runner.set_frozen("cap-identity", true).unwrap();
    }
    if missing == 3 || missing == 5 {
        let sidecar = ids
            .iter()
            .find(|id| Some(*id) != attempt.main_container_id.as_ref())
            .unwrap();
        if missing == 3 {
            fake.docker(&["unpause", sidecar]);
        } else {
            fake.docker(&["rm", "--force", sidecar]);
        }
    }
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let stalled = shim_dir.path().join("stalled");
    let stopped = shim_dir.path().join("stopped");
    fake.set_stop_finished_offset_ms(Some(1));
    let timeout_after = missing == 4;
    let inspect_stall = missing == 6;
    let stalled_hook = stalled.clone();
    let stopped_hook = stopped.clone();
    fake.on_call(move |engine, op| {
        if let Some(gone) = &removed_id {
            if op == format!("stop {gone}") {
                return Some(Err(std::io::Error::other(format!(
                    "Error response from daemon: No such container: {gone}"
                ))));
            }
        }
        if inspect_stall && op.starts_with("inspect ") && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "inspect timed out",
            )));
        }
        if timeout_after && op.starts_with("unpause ") && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            if let Some(id) = op.strip_prefix("unpause ") {
                let _ = engine.docker(&["unpause", id]);
            }
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "unpause timed out",
            )));
        }
        if op.starts_with("list_containers") && !stopped_hook.exists() && !stalled_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
        }
        if op.starts_with("stop ") {
            let _ = fs::write(&stopped_hook, "");
        }
        None
    });
    let before = fake.calls().len();
    let result = runner.stop(
        &mut attempt,
        Outcome::Paused(Pause::new(PauseKind::Cap, "cap")),
    );
    result.unwrap();
    if missing == 4 || missing == 6 {
        assert_ne!(attempt.phase, crate::Phase::Ended);
        runner
            .stop(
                &mut attempt,
                Outcome::Paused(Pause::new(PauseKind::Cap, "cap")),
            )
            .unwrap();
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
    }
    fake.clear_hook();
    if missing >= 3 {
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
        return;
    }
    if missing != 0 {
        assert_eq!(attempt.phase, crate::Phase::Ended, "log={:?}", attempt.log);
        return;
    }
    assert_eq!(stalled.exists(), legacy);
    let calls = fake.calls();
    let calls = &calls[before..];
    let stop = calls
        .iter()
        .position(|call| call.starts_with("stop -t "))
        .unwrap();
    for id in &ids {
        assert!(
            calls.iter().any(|call| call.starts_with("stop -t ")
                && call.split_whitespace().any(|word| word == id)),
            "{calls:?}"
        );
    }
    let listing = calls
        .iter()
        .position(|call| call.starts_with("list_containers"))
        .unwrap();
    if legacy {
        assert!(listing < stop, "{calls:?}");
    } else {
        assert!(stop < listing, "{calls:?}");
    }
}

#[test]
fn cap_inspect_stall_at_threshold_stops_first() {
    check_cap_inspection_deadline(true, false, 0);
}

#[test]
fn cap_inspect_normal_settles() {
    check_cap_inspection_deadline(false, false, 0);
}

#[test]
fn cap_inspect_legacy_start_retries() {
    check_cap_inspection_deadline(true, true, 0);
}

#[test]
fn cap_stop_full_grace_is_not_timed_out() {
    check_cap_inspection_deadline(false, false, 1);
}

#[test]
fn cap_stop_timeout_retries_with_first_request_time() {
    check_cap_inspection_deadline(false, false, 2);
}

#[test]
fn cap_stop_after_stalled_ordinary_inspect() {
    check_cap_inspection_deadline(false, false, 3);
}

#[test]
fn cap_stop_frozen_model_does_not_unpause() {
    check_cap_inspection_deadline(false, false, 4);
}

#[test]
fn cap_stop_stalled_legacy_listing_retries() {
    let start = std::time::Instant::now();
    check_cap_inspection_deadline(false, false, 5);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "legacy cap stop test exceeded its overall bound"
    );
}

#[test]
fn cap_stop_legacy_frozen_model_does_not_unpause() {
    check_cap_inspection_deadline(false, false, 6);
}

#[expect(
    clippy::too_many_lines,
    reason = "shared fixture covers both cap and legacy inspection retries"
)]
fn check_cap_inspection_deadline(stall: bool, legacy: bool, stop_delay: u8) {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            docker_call_deadline: Duration::from_millis(100),
            stop_grace: if stop_delay == 1 {
                // Keep the stop longer than the call deadline, with room for scheduling delays.
                Duration::from_secs(1)
            } else if stop_delay == 2 {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(10)
            },
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-inspect",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    if stop_delay == 4 || stop_delay == 6 {
        attempt = runner.set_frozen("cap-inspect", true).unwrap();
    }
    if stop_delay == 5 || stop_delay == 6 {
        attempt.container_identities = None;
    }
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = if legacy {
        0
    } else {
        attempt
            .started_ms
            .saturating_sub(if stop_delay == 3 { 300_000 } else { 340_000 })
    };
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap-inspect").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let stopped = shim_dir.path().join("stopped");
    let blocked = shim_dir.path().join("blocked");
    fake.set_stop_finished_offset_ms(Some(1));
    let released = shim_dir.path().join("listing-released");
    let stopped_hook = stopped.clone();
    let blocked_hook = blocked.clone();
    let released_hook = released.clone();
    fake.on_call(move |_engine, op| {
        if matches!(stop_delay, 4 | 6) && op.starts_with("unpause ") && !blocked_hook.exists() {
            let _ = fs::write(&blocked_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "unpause timed out",
            )));
        }
        if stop_delay == 5 && op.starts_with("list_containers") && !released_hook.exists() {
            let _ = fs::write(&blocked_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "list_containers timed out",
            )));
        }
        if op.starts_with("stop ") && !stopped_hook.exists() {
            let _ = fs::write(&stopped_hook, "");
            if stop_delay == 1 {
                crate::clock::sleep_blocking(Duration::from_millis(250));
            } else if stop_delay == 2 {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "stop timed out",
                )));
            }
        }
        if (stall || stop_delay == 3)
            && (op.starts_with("inspect ")
                || (stop_delay == 3 && op.starts_with("list_containers")))
            && (legacy || stop_delay == 3 || stopped_hook.exists())
            && !blocked_hook.exists()
        {
            let _ = fs::write(&blocked_hook, "");
            if stop_delay == 3 {
                crate::clock::sleep_blocking(Duration::from_millis(250));
            }
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "inspect timed out",
            )));
        }
        None
    });
    if stop_delay == 3 {
        let start = Instant::now();
        let before = runner.poll("cap-inspect").unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "ordinary inspection blocked"
        );
        assert!(before
            .log
            .iter()
            .any(|line| line.text.contains("docker inspect") && line.text.contains("retrying")));
        let mut advanced = runner.attempt("cap-inspect").unwrap();
        advanced.started_ms = advanced.started_ms.saturating_sub(40_000);
        runner.save(&advanced).unwrap();
    }
    if matches!(stop_delay, 4 | 6) {
        let result = poll_cap_until(&runner, Duration::from_secs(2), |_| blocked.exists());
        assert_eq!(result.phase, crate::Phase::Ended);
        assert!(result.cleaned);
        assert!(
            !blocked.exists(),
            "cap stop attempted to unpause a frozen model"
        );
        return;
    }
    if stop_delay == 5 {
        // Keep the legacy listing stalled until a poll has recorded the retry.
        let pending = poll_cap_until(&runner, Duration::from_secs(1), |_| blocked.exists());
        assert!(blocked.exists());
        assert_eq!(pending.phase, crate::Phase::Stopping);
        assert!(!stopped.exists(), "stop needs the legacy listing first");
        assert!(pending.log.iter().any(|line| {
            line.text.contains("docker inspect") && line.text.contains("retrying next poll")
        }));
        fs::write(released, "").unwrap();
        let ended = poll_cap_until(&runner, Duration::from_secs(2), |_| false);
        assert!(
            stopped.exists(),
            "the cap must stop the attempt after retrying"
        );
        assert_eq!(ended.phase, crate::Phase::Ended);
        assert!(ended.cleaned);
        fake.clear_hook();
        return;
    }
    let result = {
        let start = Instant::now();
        let result = runner.poll("cap-inspect").unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        result
    };
    if !legacy {
        assert!(stopped.exists(), "stop must precede inspect");
    }
    if stop_delay == 2 {
        assert_ne!(result.phase, crate::Phase::Ended);
        assert!(result
            .log
            .iter()
            .any(|line| line.text.contains("docker stop") && line.text.contains("retrying")));
        let first = result.cap_stop_requested_ms.unwrap();
        let retried = runner.poll("cap-inspect").unwrap();
        assert_eq!(retried.phase, crate::Phase::Ended);
        assert_eq!(retried.cap_stop_requested_ms, Some(first));
    } else if stall {
        assert!(blocked.exists());
        assert_ne!(result.phase, crate::Phase::Ended);
        assert!(result
            .log
            .iter()
            .any(|line| line.text.contains("docker inspect") && line.text.contains("retrying")));
        let retried = runner.poll("cap-inspect").unwrap();
        if legacy {
            assert_eq!(retried.phase, crate::Phase::Running);
            runner.cancel("cap-inspect").unwrap();
        } else {
            assert_eq!(retried.phase, crate::Phase::Ended);
        }
    } else {
        assert_eq!(result.phase, crate::Phase::Ended);
    }
    fake.clear_hook();
}

fn poll_cap_until(
    runner: &crate::Runner,
    bound: std::time::Duration,
    reached: impl Fn(&crate::Attempt) -> bool,
) -> crate::Attempt {
    let start = std::time::Instant::now();
    loop {
        let attempt = runner.poll("cap-inspect").unwrap();
        let reached = reached(&attempt) || attempt.phase == crate::Phase::Ended;
        assert!(
            start.elapsed() < bound,
            "cap poll exceeded {bound:?} in {:?}: {:?}",
            attempt.phase,
            attempt.log
        );
        if reached {
            return attempt;
        }
    }
}

#[test]
fn cap_stop_retry_keeps_first_request_time_after_reopening() {
    use crate::{Outcome, Pause, PauseKind, RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-retry",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let marker = shim_dir.path().join("failed");
    fake.set_stop_finished_offset_ms(Some(1));
    let marker_hook = marker.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("stop ") && !marker_hook.exists() {
            let _ = fs::write(&marker_hook, "");
            return Some(Err(std::io::Error::other("stop failed")));
        }
        None
    });
    let reason = Outcome::Paused(Pause::new(PauseKind::Cap, "cap"));
    runner.stop(&mut attempt, reason.clone()).unwrap();
    assert!(attempt
        .log
        .iter()
        .any(|line| line.text.contains("docker stop") && line.text.contains("retrying")));
    let first = runner
        .attempt("cap-retry")
        .unwrap()
        .cap_stop_requested_ms
        .expect("first request time saved");
    assert!(first > 0);
    drop(runner);
    let runner = Runner::new(root, RunnerConfig::default()).unwrap();
    let reopened = runner.attempt("cap-retry").unwrap();
    assert_eq!(reopened.phase, crate::Phase::Ended);
    fake.clear_hook();
    assert_eq!(reopened.cap_stop_requested_ms, Some(first));
}

#[test]
fn exited_attempt_captures_logs_once_after_the_exit_decision() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 0']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let started = runner
        .start(RunRequest {
            id: "slow-log",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    fake.docker(&["wait", started.main_container_id.as_deref().unwrap()]);
    std::env::set_var("FAKE_DOCKER_LOG_BLOCK_SECS", "1");
    let start = Instant::now();
    let result = runner.poll("slow-log").unwrap();
    let elapsed = start.elapsed();
    std::env::remove_var("FAKE_DOCKER_LOG_BLOCK_SECS");
    assert_eq!(result.phase, crate::Phase::Ended);
    assert!(
        elapsed < Duration::from_millis(3500),
        "poll took {elapsed:?}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers a blocked facts copy, log read and cap stop"
)]
fn a_quint_job_past_its_cap_is_stopped_within_a_minute() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{fs, time::Duration};
    let fake = crate::MockEngine::install();
    std::env::set_var("FAKE_DOCKER_IGNORE_STOP", "1");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            stop_grace: Duration::from_secs(10),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = attempt.started_ms.saturating_sub(310_000);
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "cp timed out",
            )));
        }
        if op.starts_with("logs ") {
            crate::clock::sleep_blocking(Duration::from_millis(200));
        }
        None
    });
    let started = std::time::Instant::now();
    let before_cap = runner.poll("cap").unwrap();
    let elapsed = started.elapsed();
    fake.clear_hook();
    assert!(
        elapsed < Duration::from_millis(4500),
        "blocked poll took {elapsed:?}"
    );
    assert_eq!(before_cap.phase, crate::Phase::Running);
    let mut advanced = runner.attempt("cap").unwrap();
    advanced.started_ms = advanced.started_ms.saturating_sub(25_000);
    runner.save(&advanced).unwrap();
    fake.set_stop_finished_offset_ms(Some(1));
    let stalled = shim_dir.path().join("stalled");
    let stopped = shim_dir.path().join("stopped");
    let stalled_hook = stalled.clone();
    let stopped_hook = stopped.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("list_containers") && !stopped_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
        }
        if op.starts_with("stop ") {
            let _ = fs::write(&stopped_hook, "");
        }
        None
    });
    let earlier_calls = fake.calls().len();
    let result = runner.poll("cap").unwrap();
    fake.clear_hook();
    assert!(!stalled.exists(), "inspection preceded the cap stop");
    let calls = fake.calls();
    let calls = &calls[earlier_calls..];
    let stop = calls
        .iter()
        .position(|call| call.starts_with("stop "))
        .unwrap();
    let logs = calls
        .iter()
        .position(|call| call.starts_with("logs "))
        .unwrap();
    assert!(stop < logs, "{calls:?}");
    assert_eq!(result.phase, crate::Phase::Ended);
    let end = result.end.unwrap();
    assert_eq!(end.reason, crate::EndReason::Cap);
    assert_eq!(end.exit_code, Some(137));
    assert!(fake.calls().iter().any(|call| call.starts_with("stop -t ")));
    std::env::remove_var("FAKE_DOCKER_IGNORE_STOP");
}

#[test]
fn running_jobs_carries_optional_service_and_kind_labels() {
    let entries = crate::docker::parse_running_jobs(
        "a\tj\tmain\ttla\t/task\nb\tj\t\t\tother\nc\tj\tdb\t\tsidecar\n",
    );
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].job, "j");
    assert_eq!(entries[0].name, "task");
    assert_eq!(entries[0].service.as_deref(), Some("main"));
    assert_eq!(entries[0].kind.as_deref(), Some("tla"));
    assert_eq!(entries[1].service, None);
    assert_eq!(entries[1].kind, None);
    assert_eq!(entries[2].service.as_deref(), Some("db"));
    assert_eq!(entries[2].kind, None);
}

#[test]
fn quint_cap_backstop_stops_a_container_that_ignores_term() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{fs, time::Duration};
    let fake = crate::MockEngine::install();
    std::env::set_var("FAKE_DOCKER_IGNORE_STOP", "1");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            stop_grace: Duration::from_secs(1),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = 0; // Legacy attempt without a saved start time.
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 600_000,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    fake.set_stop_finished_offset_ms(Some(1));
    let before = fake.calls().len();
    let result = runner.poll("cap").unwrap();
    let calls = fake.calls();
    let calls = &calls[before..];
    assert!(
        calls
            .iter()
            .position(|c| c.starts_with("list_containers"))
            .unwrap()
            < calls
                .iter()
                .position(|c| c.starts_with("stop -t "))
                .unwrap()
    );
    assert_eq!(result.phase, crate::Phase::Ended);
    let end = result.end.unwrap();
    assert_eq!(end.reason, crate::EndReason::Cap);
    assert_eq!(end.exit_code, Some(137));
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.starts_with("stop -t 1 ")));
    std::env::remove_var("FAKE_DOCKER_IGNORE_STOP");
}

#[test]
fn interrupted_model_start_recovers_without_exec_json() {
    use crate::{Outcome, Phase, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::open(root.clone(), RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.phase = Phase::Queued;
    attempt.host = runner.config().host.clone();
    attempt.boot_id = boot_id().unwrap();
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    let runner_label = format!("wrq.runner={}", runner.instance());
    let host_label = format!("wrq.host={}", runner.config().host);
    fake.docker(&[
        "volume",
        "create",
        "--label",
        &runner_label,
        "--label",
        &host_label,
        "--label",
        "wrq.job=j",
        "interrupted-volume",
    ]);
    drop(runner);
    let recovered = Runner::new(root, RunnerConfig::default()).unwrap();
    let attempt = recovered.attempt("j").unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert!(
        matches!(attempt.outcome, Some(Outcome::Error(ref reason)) if reason == "attempt container missing or start interrupted")
    );
    assert!(attempt.cleaned);
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.starts_with("remove_volume interrupted-volume")));
}

#[test]
fn cap_poll_settles_an_already_exited_main_as_an_exit() {
    check_cap_poll_exited(false, false);
}

#[test]
fn legacy_cap_poll_settles_an_already_exited_main_as_an_exit() {
    check_cap_poll_exited(true, false);
}

#[test]
fn cap_poll_after_restart_preserves_an_exit_before_stop_request() {
    check_cap_poll_exited(false, true);
}

fn check_cap_poll_exited(legacy: bool, retry: bool) {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 1']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-exit",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let main = runner.resources("cap-exit").unwrap().remove(0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = attempt.started_ms.saturating_sub(600_000);
    if legacy {
        attempt.container_identities = None;
    }
    if retry {
        attempt.stop_reason = Some(crate::Outcome::Paused(crate::Pause::new(
            crate::PauseKind::Cap,
            "cap",
        )));
        attempt.cap_stop_requested_ms = Some(crate::runner::now() + 1_000);
        attempt.phase = crate::Phase::Stopping;
    }
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap-exit").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let result = runner.poll("cap-exit").unwrap();
    assert_eq!(result.phase, crate::Phase::Ended);
    assert_eq!(result.end.unwrap().reason, crate::EndReason::Exited);
    assert!(result.stop_reason.is_none());
}

#[test]
fn model_scratch_override_rejects_malformed_documents_and_collisions() {
    for yaml in [
        "null",
        "{}",
        "services: {}",
        "services: {job: {}}",
        "services: {job: {labels: {}, volumes: bad}}",
        "services: {job: {labels: {}}}\nvolumes: bad",
        "services: {job: {labels: {}}}\nvolumes: {scratch: {}}",
    ] {
        let mut doc: serde_norway::Value = serde_norway::from_str(yaml).unwrap();
        assert!(
            crate::Runner::add_model_scratch(&mut doc, "job").is_err(),
            "{yaml}"
        );
    }
}

#[test]
fn disposable_volume_is_prepared_before_start_and_removed_on_cancel() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/work/target]\nvolumes:\n  target:\n    driver_opts: {old: stale}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let config = RunnerConfig {
        scratch_dir: Some(scratch.clone()),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config.clone()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "scratch-test",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let run_dir = attempt.scratch_dir.as_ref().unwrap();
    assert_eq!(
        runner.attempt("scratch-test").unwrap().scratch_dir.as_ref(),
        Some(run_dir)
    );
    assert!(run_dir.join("target").is_dir());
    let override_doc =
        std::fs::read_to_string(runner.directory("scratch-test").join("override.yml")).unwrap();
    assert!(override_doc.contains(&run_dir.join("target").to_string_lossy().to_string()));
    assert!(override_doc.contains("driver_opts: !override"));
    let output = runner
        .compose_output(&attempt, &["config", "--format", "json"])
        .unwrap();
    let resolved: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(resolved["volumes"]["target"]["driver_opts"]
        .get("old")
        .is_none());
    drop(runner);
    let orphan = run_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("orphan/run/target");
    std::fs::create_dir_all(&orphan).unwrap();
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    runner.maintain().unwrap();
    assert!(run_dir.join("target").is_dir());
    assert!(!orphan.exists());
    drop(runner);
    let replacement = dir.path().join("replacement");
    std::fs::create_dir(&replacement).unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(std::fs::canonicalize(replacement).unwrap()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner.cancel("scratch-test").unwrap();
    assert!(!run_dir.exists());
    runner.maintain().unwrap();
    assert!(!run_dir.exists());
}

#[test]
fn start_confirmation_deadline_file_faults_are_not_treated_as_absence() {
    use crate::{Error, Runner, RunnerConfig};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let id = "deadline-io";
    let installed = runner.directory(id).join("start-confirm-deadline.json");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(runner.staged_start_confirmation(id), "1").unwrap();

    assert!(matches!(
        runner.install_start_confirmation(id),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        runner.check_start_confirmation(id),
        Err(Error::Io(_))
    ));
}

#[test]
fn prepared_start_confirmation_receipt_cannot_survive_runner_restart() {
    use crate::{Runner, RunnerConfig};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let runner = open();
    let id = "budget";
    std::fs::create_dir(runner.directory(id)).unwrap();
    runner
        .stage_start_confirmation(id, std::time::Instant::now(), 60)
        .unwrap();
    runner.install_start_confirmation(id).unwrap();
    runner.check_start_confirmation(id).unwrap();
    drop(runner);

    let reopened = open();
    reopened
        .stage_start_confirmation(id, std::time::Instant::now(), 60)
        .unwrap();
    assert!(reopened
        .check_start_confirmation(id)
        .unwrap_err()
        .to_string()
        .contains("receipt lost on restart"));
    reopened
        .check_start_confirmation("legacy-without-budget")
        .unwrap();
}

#[test]
fn placement_prepare_creates_without_starting_and_survives_restart() {
    use crate::{Outcome, Phase, RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let runner = Runner::new(attempts.clone(), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = || RunRequest {
        id: "prepared",
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    let prepared = runner.prepare_placement(request(), u64::MAX).unwrap();
    let [container]: [String; 1] = runner.resources("prepared").unwrap().try_into().unwrap();
    let inspect = fake.docker(&["container", "inspect", &container]);
    let object: serde_json::Value = serde_json::from_str(&inspect.text()).unwrap();
    let runner = Runner::open(attempts, Default::default()).unwrap();
    let recovered = runner.poll("prepared").unwrap();
    let replay = runner.prepare_placement(request(), u64::MAX);
    let started = fake.calls().iter().any(|call| call.contains(" start job"));
    let legacy = runner.start(request());
    let cancelled = runner.cancel("prepared").unwrap();
    assert!(!started, "preparation must not invoke Compose start");
    assert_eq!(prepared.phase, Phase::Queued);
    assert_eq!(object[0]["State"]["Status"], "created");
    assert_eq!(prepared.started_ms, 0, "the attempt clock is not running");
    assert_eq!(runner.placement_deadline("prepared").unwrap(), None);
    assert_eq!(prepared, recovered);
    assert_eq!(replay.unwrap(), recovered);
    assert!(legacy.is_err(), "legacy start cannot launch a preparation");
    assert_eq!(cancelled.outcome, Some(Outcome::Cancelled));
    assert!(cancelled.cleaned);
    assert!(Runner::placement_cancelled_before_launch(&cancelled));
    assert!(runner
        .launch_placement("prepared", runner.instance(), u64::MAX)
        .unwrap_err()
        .to_string()
        .contains("not prepared"));
    assert!(runner.resources("prepared").unwrap().is_empty());

    let abandoned_request = || RunRequest {
        id: "abandoned",
        ..request()
    };
    assert!(runner.prepare_placement(abandoned_request(), 1).is_err());
    assert!(runner.resources("abandoned").unwrap().is_empty());
    let mut abandoned = runner
        .prepare_placement(abandoned_request(), u64::MAX)
        .unwrap();
    abandoned.placement_prepare_until_ms = Some(1);
    runner.save(&abandoned).unwrap();
    let expired = runner.poll("abandoned").unwrap();
    assert!(expired.cleaned);
    assert_eq!(expired.started_ms, 0);
    assert!(runner.resources("abandoned").unwrap().is_empty());
    assert!(runner.discard_unlaunched_placement("abandoned").unwrap());
    let discarded_request = RunRequest {
        id: "discarded",
        ..request()
    };
    runner
        .prepare_placement(discarded_request, u64::MAX)
        .unwrap();
    assert!(runner.discard_unlaunched_placement("discarded").unwrap());
    assert!(runner.resources("discarded").unwrap().is_empty());
    let until = crate::runner::now() + 60_000;
    assert!(runner
        .launch_placement("discarded", runner.instance(), until)
        .unwrap_err()
        .to_string()
        .contains("not prepared"));

    let expired_request = RunRequest {
        id: "stale",
        ..request()
    };
    let mut stale = runner.prepare_placement(expired_request, u64::MAX).unwrap();
    stale.placement_prepare_until_ms = Some(1);
    runner.save(&stale).unwrap();
    let rejected = runner
        .launch_placement("stale", runner.instance(), until)
        .unwrap();
    assert!(rejected.cleaned);
    assert_eq!(rejected.started_ms, 0);

    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let ready = expiry.join("settlement-ready");
    std::fs::write(
        &ready,
        fake.docker(&["info", "--format", "{{.DockerRootDir}}"])
            .text()
            .trim(),
    )
    .unwrap();
    let ready = std::fs::OpenOptions::new().write(true).open(ready).unwrap();
    ready.try_lock().unwrap();
    let failed_request = RunRequest {
        id: "failed",
        ..request()
    };
    runner.prepare_placement(failed_request, until).unwrap();
    let [id]: [String; 1] = runner.resources("failed").unwrap().try_into().unwrap();
    assert_eq!(fake.docker(&["container", "rm", "--force", &id]).code, 0);
    let failed = runner
        .launch_placement("failed", runner.instance(), until)
        .unwrap();
    assert!(failed.cleaned);
    assert!(
        matches!(failed.outcome, Some(Outcome::Error(message)) if message.contains("compose start failed"))
    );
}

#[test]
fn placement_prepare_interrupted_create_is_cleaned_without_replay() {
    use crate::{model::PlacementPreparation, Outcome, RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let attempts = root.join("attempts");
    let runner = Runner::new(attempts.clone(), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = || RunRequest {
        id: "interrupted",
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    // Simulate losing the client reply on the create call, then reopen the runner from
    // the durable in-flight snapshot.
    fake.on_call(move |_engine, op| {
        if op.starts_with("compose ") && op.ends_with(" create --no-build --pull never job") {
            return Some(Err(std::io::Error::other("lost create reply")));
        }
        None
    });
    let lost_reply = runner.prepare_placement(request(), u64::MAX).unwrap();
    fake.clear_hook();
    let mut interrupted = lost_reply.clone();
    interrupted.phase = crate::Phase::Queued;
    interrupted.outcome = None;
    interrupted.ended_ms = None;
    interrupted.placement_preparation = Some(PlacementPreparation::Preparing);
    interrupted.prepared_create_settled = false;
    runner.save(&interrupted).unwrap();
    let runner = Runner::open(attempts, Default::default()).unwrap();
    let attempt = runner.attempt("interrupted").unwrap();
    assert_eq!(
        attempt.placement_preparation,
        Some(PlacementPreparation::Preparing)
    );
    assert!(!attempt.prepared_create_settled);
    assert!(!lost_reply.cleaned);
    let ended = runner.prepare_placement(request(), u64::MAX).unwrap();
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build --pull never job")));
    assert_eq!(
        ended.outcome,
        Some(Outcome::Error("placement preparation interrupted".into()))
    );
    runner
        .compose(
            &attempt,
            &["create", "--no-build", "--pull", "never", "job"],
        )
        .unwrap();
    let same_boot = runner.prepare_placement(request(), u64::MAX).unwrap();
    let live = runner.resources("interrupted").unwrap();
    let mut previous_boot = runner.attempt("interrupted").unwrap();
    previous_boot.boot_id = "previous-boot".into();
    runner.save(&previous_boot).unwrap();
    let reconciled = runner.prepare_placement(request(), u64::MAX);
    let remaining = runner.resources("interrupted").unwrap();
    // Clean up explicitly on the broken implementation as well, so it fails on the proof.
    for container in &remaining {
        assert_eq!(
            fake.docker(&["container", "rm", "--force", container]).code,
            0
        );
    }
    assert!(
        !ended.cleaned,
        "absence on the same boot is not cleanup proof"
    );
    assert!(!same_boot.cleaned);
    assert_eq!(live.len(), 1);
    let reconciled = reconciled.unwrap();
    assert!(reconciled.cleaned);
    assert!(reconciled.prepared_create_settled);
    assert!(remaining.is_empty());
}

#[test]
fn placement_prepare_refuses_legacy_attempts_grants_and_foreign_tools_probes() {
    use crate::{RunRequest, Runner};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::new(root.join("attempts"), Default::default()).unwrap();
    std::fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let request = |id| RunRequest {
        id,
        tree: &root,
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    };
    runner.start(request("legacy")).unwrap();
    let refusal = runner.prepare_placement(request("legacy"), u64::MAX);
    let containers = runner.resources("legacy").unwrap();
    let disposable = runner.discard_unlaunched_placement("legacy");
    let remaining = runner.resources("legacy").unwrap();
    let phase = runner.attempt("legacy").unwrap().phase;
    runner.cancel("legacy").unwrap();
    assert!(
        disposable.unwrap(),
        "legacy attempts need no preparation cleanup"
    );
    assert_eq!(phase, crate::Phase::Running);
    assert_eq!(
        remaining, containers,
        "discard must leave legacy containers alone"
    );

    std::fs::create_dir_all(runner.directory("corrupt-legacy")).unwrap();
    let _ = crate::SqliteAttemptDb::open(&root.join("attempts")).unwrap();
    let conn = rusqlite::Connection::open(root.join("attempts/attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('corrupt-legacy', 'Running', 0, 0, 0, 1, 'not JSON')",
        [],
    )
    .unwrap();
    let error = runner
        .discard_unlaunched_placement("corrupt-legacy")
        .unwrap_err();
    assert!(matches!(error, crate::Error::Json(_)), "{error}");
    assert!(refusal
        .unwrap_err()
        .to_string()
        .contains("was not made by placement preparation"));

    let foreign = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n").unwrap();
    assert!(runner
        .prepare_placement(
            RunRequest {
                job: foreign.job("probe").unwrap(),
                ..request("foreign")
            },
            u64::MAX
        )
        .unwrap_err()
        .to_string()
        .contains("foreign-tools probe"));

    let expiry = root.join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let grant = serde_json::json!({
        "host": runner.config().host,
        "instance": runner.instance(),
        "deadline_ms": crate::runner::now() + 60_000,
    });
    std::fs::write(expiry.join("granted.json"), grant.to_string()).unwrap();
    let calls = fake.calls();
    assert!(runner
        .prepare_placement(request("granted"), u64::MAX)
        .unwrap_err()
        .to_string()
        .contains("after installing a placement grant"));
    assert_eq!(fake.calls(), calls);
}

#[test]
fn placement_lease_delayed_create_cannot_start_after_stop_proof() {
    placement_launch_race(false, "placement lease expired");
}

#[test]
fn placement_lease_delayed_start_cannot_recreate_after_stop_proof() {
    placement_launch_race(true, "docker compose start failed");
}

fn placement_launch_race(during_start: bool, expected_error: &str) {
    use crate::{runner::now, RunRequest, Runner};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner = Runner::new(root.join("attempts"), Default::default()).unwrap();
    let expiry = root.join("placement-expiry");
    fs::create_dir(&expiry).unwrap();
    let lease = expiry.join("leased.json");
    let engine = fake.docker(&["info", "--format", "{{.DockerRootDir}}"]);
    assert_eq!(engine.code, 0);
    let ready_path = expiry.join("settlement-ready");
    fs::write(&ready_path, engine.text().trim()).unwrap();
    let ready = fs::OpenOptions::new()
        .write(true)
        .open(&ready_path)
        .unwrap();
    ready.try_lock().unwrap();
    let mut record = serde_json::json!({"host": runner.config().host, "instance": runner.instance(), "deadline_ms": now() + 30_000, "engine": engine.text().trim()});
    fs::write(&lease, record.to_string()).unwrap();
    record["deadline_ms"] = 1.into();
    record["sealed"] = true.into();
    record["verified_ms"] = 2.into();
    let proof = root.join("stop-proof");
    fs::write(&proof, record.to_string()).unwrap();
    let start_error = root.join("start-error");
    let action = if during_start { " start " } else { " create " };
    let proof_hook = proof.clone();
    let lease_hook = lease.clone();
    let start_error_hook = start_error.clone();
    fake.on_call(move |engine, op| {
        if op.starts_with("compose ") && op.contains(action) {
            if during_start {
                let _ = engine.docker(&["container", "rm", "--force", "wrq-leased-job-1"]);
            }
            let _ = fs::rename(&proof_hook, &lease_hook);
            let _ = fs::write(
                &start_error_hook,
                "service \"job\" has no container to start",
            );
        }
        None
    });
    fs::write(
        root.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "leased",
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
    if attempt.outcome.is_none() {
        runner.cancel("leased").unwrap();
    }
    assert!(
        !proof.exists(),
        "Compose {action} did not reach the simulated expiry"
    );
    assert!(
        matches!(attempt.outcome, Some(crate::Outcome::Error(ref error)) if error.contains(expected_error)),
        "{attempt:?}"
    );
    if during_start {
        let failure = fs::read_to_string(start_error).unwrap();
        assert!(failure.contains("has no container to start"), "{failure}");
    }
}

#[test]
fn a_failed_start_releases_what_it_prepared() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: example.invalid/missing:latest\n    volumes: [target:/target]\nvolumes:\n  target: {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "failed",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert!(matches!(attempt.outcome, Some(crate::Outcome::Error(_))));
    assert!(!attempt.scratch_dir.unwrap().exists());
}

#[test]
fn scratch_does_not_redirect_persistent_or_external_volumes() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    fake.docker(&["volume", "create", "external"]);
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/target, kept:/kept, external:/external]\nvolumes:\n  target: {}\n  kept: {}\n  external: {external: true, name: external}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\nvolumes=['kept']\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "mixed",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let path = attempt.scratch_dir.as_ref().unwrap();
    assert!(path.join("target").is_dir());
    assert!(!path.join("kept").exists());
    assert!(!path.join("external").exists());
    runner.cancel("mixed").unwrap();
    fake.docker(&["volume", "rm", "wrq-vol-test-kept", "external"]);
}

#[test]
fn a_finished_job_removes_its_disposable_volume_directory() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: ['true']\n    volumes: [target:/work/target]\nvolumes:\n  target: {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "finished",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let path = attempt.scratch_dir.unwrap();
    assert!(path.is_dir());
    let main = runner.resources("finished").unwrap().remove(0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    let ended = runner.poll("finished").unwrap();
    assert_eq!(ended.phase, crate::Phase::Ended);
    assert!(!path.exists());
    runner.maintain().unwrap();
    assert!(!path.exists());
}

#[test]
fn invalid_scratch_volume_names_are_refused_without_escaping_the_attempt() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    volumes: ['../escape:/work']\nvolumes:\n  '../escape': {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch.clone()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let result = runner.start(RunRequest {
        id: "unsafe",
        tree: dir.path(),
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    });
    assert!(result.is_err() || result.unwrap().outcome.is_some());
    assert!(!scratch.join(runner.instance()).join("escape").exists());
}

#[test]
fn no_scratch_config_or_job_opt_out_keeps_the_default_volume() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/work/target]\nvolumes:\n  target: {}\n").unwrap();
    for (id, setting, root) in [
        ("default", "", None),
        ("opt-out", "scratch=false\n", Some(scratch.clone())),
    ] {
        let file = wrq_core::JobFile::parse(&format!("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n{setting}")).unwrap();
        let runner = Runner::new(
            dir.path().join(format!("attempts-{id}")),
            RunnerConfig {
                scratch_dir: root,
                ..RunnerConfig::default()
            },
        )
        .unwrap();
        let attempt = runner
            .start(RunRequest {
                id,
                tree: dir.path(),
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        assert_eq!(attempt.scratch_dir, None);
        let doc = std::fs::read_to_string(runner.directory(id).join("override.yml")).unwrap();
        assert!(!doc.contains("driver_opts"));
        runner.cancel(id).unwrap();
    }
}

#[test]
fn a_new_attempt_records_its_main_container_id_and_name() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "identity",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let containers = runner.inspect("identity").unwrap();
    let main = containers
        .iter()
        .find(|c| c.config.labels.get("com.docker.compose.service") == Some(&attempt.service))
        .unwrap();
    assert_eq!(attempt.main_container_id.as_deref(), Some(main.id.as_str()));
    assert_eq!(
        attempt.main_container_name.as_deref(),
        Some(main.name.as_str())
    );
    let restored = runner.attempt("identity").unwrap();
    assert_eq!(restored.main_container_id, attempt.main_container_id);
    assert_eq!(restored.main_container_name, attempt.main_container_name);
    runner.cancel("identity").unwrap();
}

#[test]
fn a_tests_pool_attempt_keeps_container_identities_and_attribution_across_restart() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [db, cache]\n  db:\n    image: alpine:3.20\n    command: [sleep, '600']\n  cache:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "identities",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: Some(&wrq_core::TestsShare {
                ids: vec![0, 1],
                cpus: 1,
                lent: false,
            }),
        })
        .unwrap();
    let containers = runner.inspect("identities").unwrap();
    let identities = attempt.container_identities.as_ref().unwrap();
    assert_eq!(identities.len(), 3);
    for container in containers {
        assert!(identities
            .iter()
            .any(|identity| identity.id == container.id && identity.name == container.name));
    }
    drop(runner);
    let runner = Runner::open(root, RunnerConfig::default()).unwrap();
    assert_eq!(
        runner.attempt("identities").unwrap().container_identities,
        attempt.container_identities
    );
    let main = attempt.main_container_id.as_deref().unwrap();
    fake.set_memory_use(main, 12345);
    assert_eq!(
        runner.poll("identities").unwrap().phase,
        crate::Phase::Running
    );
    runner.sample_stats();
    runner.cancel("identities").unwrap();
    assert!(runner
        .take_samples("identities")
        .iter()
        .any(|sample| { sample.container_id == main && sample.pool.as_deref() == Some("tests") }));
}

#[test]
fn fake_cgroup_writes_follow_ticks_and_settle() {
    use crate::{
        stats::{Cgroups, Sampled},
        RunRequest, Runner, RunnerConfig,
    };
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [db]\n  db:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("cgroups");
    let open_runner = || {
        let mut runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
        runner.sampled = Sampled::new(Box::new(Cgroups::new(root.clone())));
        runner
    };
    let runner = open_runner();
    runner
        .start(RunRequest {
            id: "write",
            tree: &tree,
            job: file.job("ci").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(runner.poll("write").unwrap().usage.written_bytes, None);
    let mut expected = serde_json::Map::new();
    let mut io_files = std::collections::BTreeMap::new();
    let containers = crate::docker::running_jobs(runner.instance()).unwrap();
    assert_eq!(containers.len(), 2);
    for (service, bytes) in [("job", 100 << 20), ("db", 7 << 20)] {
        let container = containers
            .iter()
            .find(|c| c.service.as_deref() == Some(service))
            .unwrap();
        let crate::docker::Seen::Present(inspected) = crate::docker::inspect_one(&container.id)
        else {
            panic!("missing container for {service}");
        };
        expected.insert(
            inspected.name.trim_start_matches('/').into(),
            serde_json::json!(bytes),
        );
        let group = root.join("docker").join(&container.id);
        fs::create_dir_all(&group).unwrap();
        fs::write(group.join("memory.current"), "0").unwrap();
        if service == "db" {
            fs::write(group.join("memory.stat"), "anon 0\nfile 0\nactive_file 0\n").unwrap();
        }
        fs::write(group.join("cpu.stat"), "usage_usec 0\n").unwrap();
        let io = group.join("io.stat");
        fs::write(&io, format!("8:0 wbytes={bytes}\n")).unwrap();
        io_files.insert(
            service,
            (io, inspected.name.trim_start_matches('/').to_owned()),
        );
    }
    let mut expected = serde_json::Value::Object(expected);
    runner.sample_stats();
    let running = runner.poll("write").unwrap();
    assert_eq!(running.usage.written_bytes, Some(107 << 20));
    assert_eq!(
        serde_json::to_value(&running.usage).unwrap()["container_written_bytes"],
        expected
    );
    // Reopen the runner after the sidecar's cgroup disappears. Only the main container
    // answers the new sampler; the sidecar's measurement must come from disk.
    drop(runner);
    fs::remove_dir_all(io_files["db"].0.parent().unwrap()).unwrap();
    let runner = open_runner();
    let (main_io, main_name) = &io_files["job"];
    fs::write(main_io, "8:0 wbytes=104857600\n8:1 wbytes=1048576\n").unwrap();
    runner.sample_stats();
    expected[main_name] = serde_json::json!(101 << 20);
    let resumed = runner.poll("write").unwrap();
    assert_eq!(resumed.usage.written_bytes, Some(101 << 20));
    assert_eq!(
        serde_json::to_value(resumed.usage).unwrap()["container_written_bytes"],
        expected
    );
    // A replacement with the same name is a different container, not a counter reset.
    let db = containers
        .iter()
        .find(|c| c.service.as_deref() == Some("db"))
        .unwrap();
    fake.docker(&["rm", "--force", &db.id]);
    runner.compose(&running, &["create", "db"]).unwrap();
    runner.compose(&running, &["start", "db"]).unwrap();
    let replacement = crate::docker::running_jobs(runner.instance())
        .unwrap()
        .into_iter()
        .find(|c| c.name == io_files["db"].1)
        .unwrap();
    assert_ne!(replacement.id, db.id);
    let group = root.join("docker").join(replacement.id);
    fs::create_dir_all(&group).unwrap();
    fs::write(group.join("memory.current"), "0").unwrap();
    fs::write(group.join("io.stat"), "8:0 wbytes=3145728\n").unwrap();
    runner.sample_stats();
    expected[&io_files["db"].1] = serde_json::json!(10 << 20);
    let running_replacement = runner.poll("write").unwrap();
    assert_eq!(running_replacement.usage.written_bytes, Some(104 << 20));
    assert_eq!(
        serde_json::to_value(running_replacement.usage).unwrap()["container_written_bytes"],
        expected
    );
    fs::write(main_io, "8:0 wbytes=104857600\n8:1 wbytes=2097152\n").unwrap();
    runner.sample_stats();
    expected[main_name] = serde_json::json!(102 << 20);
    assert_eq!(
        runner.cancel("write").unwrap().written_bytes,
        Some(105 << 20)
    );
    let ended = runner.attempt("write").unwrap();
    assert_eq!(
        serde_json::to_value(ended.usage).unwrap()["container_written_bytes"],
        expected
    );
    let memory = serde_json::to_value(&running.usage.containers).unwrap();
    assert_eq!(memory["db"]["container_name"], io_files["db"].1);
}

#[test]
fn attempt_end_records_docker_exit_without_inventing_a_signal() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 137']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let started = runner
        .start(RunRequest {
            id: "exit-137",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    fake.docker(&["wait", started.main_container_id.as_deref().unwrap()]);
    let attempt = runner.poll("exit-137").unwrap();
    let end = attempt.end.as_ref().unwrap();
    assert_eq!(end.exit_code, Some(137));
    assert_eq!(end.signal, crate::Signal::Unknown);
    assert!(!end.oom_killed);
    let restored = runner.attempt("exit-137").unwrap();
    assert_eq!(restored.end, attempt.end);
}

#[test]
fn attempt_end_after_oom_cancel_and_runner_restart() {
    use crate::{EndReason, RunRequest, Runner, RunnerConfig, Signal};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    for id in ["oom", "cancel", "restart"] {
        runner
            .start(RunRequest {
                id,
                tree: dir.path(),
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
    }
    let container = runner.inspect("oom").unwrap().remove(0);
    fake.kill_for_memory(&container.id);
    let end = runner.poll("oom").unwrap().end.unwrap();
    assert!(end.oom_killed);
    assert_eq!(end.signal, Signal::Named("SIGKILL".into()));
    let mut frozen = runner.set_frozen("cancel", true).unwrap();
    let since = crate::runner::now() - 400_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 30_000;
    runner.save(&frozen).unwrap();
    let restored = runner.set_frozen("cancel", true).unwrap();
    assert_eq!(restored.overload_freeze.since_ms, Some(since));
    assert_eq!(runner.poll("cancel").unwrap().phase, crate::Phase::Running);
    let cancelled = runner.cancel("cancel").unwrap();
    assert!(cancelled.overload_freeze.since_ms.is_none());
    assert!(cancelled.overload_freeze.total_ms >= 400_000);
    assert_eq!(cancelled.sent_stop_signal.as_deref(), Some("SIGTERM"));
    let end = cancelled.end.unwrap();
    assert_eq!(end.reason, EndReason::Cancelled);
    assert_eq!(end.signal, Signal::Unknown);
    runner.note_runner_stop("restart").unwrap();
    drop(runner);
    let runner = Runner::new(root, RunnerConfig::default()).unwrap();
    let end = runner.cancel("restart").unwrap().end.unwrap();
    assert_eq!(end.reason, EndReason::Cancelled);
}

#[test]
fn container_timeout_resumes_after_unfreeze() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner =
        crate::Runner::new(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let id = "unfreeze";
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut frozen = runner.set_frozen(id, true).unwrap();
    assert!(frozen.overload_freeze.since_ms.is_some());
    let since = crate::runner::now() - 400_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 30_000;
    runner.save(&frozen).unwrap();
    let thawed = runner.set_frozen(id, false).unwrap();
    assert!(!thawed.frozen);
    assert!(thawed.overload_freeze.since_ms.is_none());
    assert!(thawed.overload_freeze.total_ms >= 400_000);
    let repeated = runner.set_frozen(id, false).unwrap();
    assert_eq!(repeated.overload_freeze, thawed.overload_freeze);
    let mut running = runner.poll(id).unwrap();
    assert_eq!(running.phase, crate::Phase::Running);
    running.started_ms -= 280_000;
    runner.save(&running).unwrap();
    assert_eq!(
        runner.poll(id).unwrap().outcome,
        Some(crate::Outcome::Timeout)
    );
}

#[test]
fn overload_freeze_recovers_pause() {
    check_freeze_recovery(true);
}

#[test]
fn overload_freeze_recovers_unpause() {
    check_freeze_recovery(false);
}

fn check_freeze_recovery(frozen: bool) {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let job = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let open = || crate::Runner::new(root.clone(), crate::RunnerConfig::default()).unwrap();
    let id = "recover-freeze";
    let runner = open();
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: job.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut ids = runner.inspect(id).unwrap();
    assert_eq!(ids.len(), 2);
    ids.sort_by_key(|c| c.config.labels["com.docker.compose.service"] == "job");
    let verb = if frozen { "pause" } else { "unpause" };
    let status = if frozen { "paused" } else { "running" };
    let mut runner = runner;
    for applied in 0..=ids.len() {
        let mut attempt = runner.set_frozen(id, !frozen).unwrap();
        let recovery_start = crate::runner::now();
        let at = if !frozen && applied == 1 {
            attempt.started_ms = recovery_start - 430_000;
            attempt.overload_freeze.since_ms = Some(recovery_start - 400_000);
            recovery_start - 390_000
        } else {
            recovery_start - 20
        };
        let mut state = serde_json::to_value(attempt).unwrap();
        state["freeze_intent"] = serde_json::json!({"frozen": frozen, "at_ms": at});
        let updated: crate::Attempt = serde_json::from_value(state).unwrap();
        runner.save(&updated).unwrap();
        for container in &ids[..applied] {
            fake.docker(&[verb, &container.id]);
        }
        drop(runner);
        runner = open();
        let polled = runner.poll(id).unwrap();
        assert_eq!(polled.phase, crate::Phase::Running);
        let clock = polled.overload_freeze;
        assert_eq!(runner.attempt(id).unwrap().frozen, frozen);
        assert!(runner
            .inspect(id)
            .unwrap()
            .iter()
            .all(|c| c.state.status == status));
        if applied != 0 || frozen {
            let recorded = if frozen {
                clock.since_ms
            } else {
                clock.last_unfreeze_ms
            };
            assert!(recorded.is_some());
            if applied == ids.len() {
                assert_eq!(recorded, Some(at));
            } else {
                assert!(recorded.unwrap() >= recovery_start);
            }
        }
        drop(runner);
        runner = open();
        assert_eq!(runner.poll(id).unwrap().overload_freeze, clock);
    }
    let mut attempt = runner.set_frozen(id, false).unwrap();
    let clock = attempt.overload_freeze.clone();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    runner.save(&attempt).unwrap();
    let manual = runner.set_frozen(id, true).unwrap();
    assert!(manual.frozen);
    assert_eq!(manual.overload_freeze, clock);
    assert!(!runner.set_frozen(id, false).unwrap().frozen);
    attempt.expectation = None;
    runner.save(&attempt).unwrap();
    let ended = runner.cancel(id).unwrap();
    assert_eq!(runner.set_frozen(id, true).unwrap(), ended);
}

#[test]
fn overload_freeze_recovers_unpause_after_main_exit() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'until test -f /release; do sleep 0.1; done; exit 0']\n").unwrap();
    let job = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let open = || crate::Runner::new(root.clone(), crate::RunnerConfig::default()).unwrap();
    let id = "exited-after-unpause";
    let runner = open();
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: job.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut attempt = runner.set_frozen(id, true).unwrap();
    let now = crate::runner::now();
    attempt.started_ms = now - 450_000;
    attempt.overload_freeze.since_ms = Some(now - 420_000);
    attempt.freeze_intent = Some(crate::model::FreezeIntent {
        frozen: false,
        at_ms: now - 400_000,
    });
    runner.save(&attempt).unwrap();
    let main = attempt.main_container_id.as_deref().unwrap();
    assert_eq!(fake.docker(&["unpause", main]).code, 0);
    assert_eq!(fake.docker(&["exec", main, "touch", "/release"]).code, 0);
    assert_eq!(fake.docker(&["wait", main]).stdout, b"0\n");
    drop(runner);
    let result = open().poll(id).unwrap();
    assert_eq!(result.outcome, Some(crate::Outcome::Timeout));
    assert_eq!(result.overload_freeze.total_ms, 20_000);
}

#[test]
fn phase_marks_follow_a_fake_container_lifecycle() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let _fake = crate::MockEngine::install();
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n    command: [sh, -c, 'mkdir -p /job/state; echo probe']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\noutputs=['state']\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    runner.set_exit_wake(wake);
    crate::runner::take_phase_marks();
    runner
        .start(RunRequest {
            id: "phase-test",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    let container = runner.inspect("phase-test").unwrap().remove(0);
    assert_eq!(
        runner.exit_notes().peek(&container.id).unwrap().code,
        Some(0)
    );
    let mut all = crate::runner::take_phase_marks();
    runner
        .start(RunRequest {
            id: "other",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    crate::runner::take_phase_marks();
    let round = runner.round();
    assert!(!runner
        .inspect_in("phase-test", &round, true)
        .unwrap()
        .is_empty());
    let first = crate::runner::take_phase_events();
    assert!(first.iter().all(|(id, _, _)| id == "phase-test"));
    assert!(first.iter().any(|(_, name, _)| *name == "round_list_begin"));
    assert!(!runner.inspect_in("other", &round, true).unwrap().is_empty());
    let second = crate::runner::take_phase_events();
    assert!(second.iter().all(|(id, _, _)| id == "other"));
    assert_eq!(
        second.iter().map(|(_, name, _)| *name).collect::<Vec<_>>(),
        ["round_wait_begin", "round_wait_end"]
    );
    assert!(runner
        .inspect_in("missing", &round, true)
        .unwrap()
        .is_empty());
    let fallback = crate::runner::take_phase_events();
    assert!(fallback.iter().all(|(id, _, _)| id == "missing"));
    assert_eq!(
        fallback
            .iter()
            .map(|(_, name, _)| *name)
            .collect::<Vec<_>>(),
        [
            "round_wait_begin",
            "round_wait_end",
            "fallback_inspect_begin",
            "fallback_inspect_end"
        ]
    );
    let ended = runner.poll("phase-test").unwrap().end.unwrap();
    assert_eq!(ended.exit_code, Some(0));
    assert_eq!(ended.signal, crate::Signal::None);
    all.extend(crate::runner::take_phase_marks());
    runner.poll("other").unwrap();
    let timestamp = |name| all.iter().find(|(n, _)| *n == name).unwrap().1;
    assert!(timestamp("container_start_begin") <= timestamp("process_started"));
    assert!(timestamp("process_started") <= timestamp("process_exited"));
    assert!(timestamp("process_exited") <= timestamp("exit_seen"));
    let marks: Vec<_> = all
        .into_iter()
        .filter(|(name, _)| !name.starts_with("process_"))
        .collect();
    let names: Vec<_> = marks.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "runner_start",
            "compose_prepare_begin",
            "project_claim_begin",
            "project_claim_end",
            "override_write_begin",
            "override_write_end",
            "compose_prepare_end",
            "resolved_config_begin",
            "resolved_config_end",
            "create_volumes_begin",
            "create_volumes_end",
            "compose_create_begin",
            "compose_client_spawn_begin",
            "compose_client_spawn_end",
            "compose_client_wait_end",
            "compose_create_end",
            "create_inspect_begin",
            "create_inspect_end",
            "container_start_begin",
            "container_start_end",
            "poll_begin",
            "exit_seen",
            "log_capture_begin",
            "log_capture_end",
            "outputs_copy_begin",
            "state_copy_begin",
            "state_copy_end",
            "outputs_copy_end",
            "ended_recorded",
            "teardown_begin",
            "teardown_end",
            "poll_end"
        ]
    );
    assert!(marks.windows(2).all(|pair| pair[0].1 <= pair[1].1));
}

#[test]
fn cancel_racing_a_noted_exit_is_cancelled() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    runner.set_exit_wake(wake);
    runner
        .start(RunRequest {
            id: "cancel-race",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert_eq!(
        runner.cancel("cancel-race").unwrap().outcome,
        Some(Outcome::Cancelled)
    );
}

#[test]
fn detailed_poll_marks_are_limited_to_young_attempts() {
    assert!(crate::runner::detailed_poll_enabled(1_000, 1_000));
    assert!(crate::runner::detailed_poll_enabled(1_000, 30_999));
    assert!(!crate::runner::detailed_poll_enabled(1_000, 31_000));
    crate::runner::take_phase_events();
    crate::runner::detailed_mark("old", "poll_begin", false);
    assert!(crate::runner::take_phase_events().is_empty());
}

#[path = "runner_e2e_tests.rs"]
mod e2e;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one CI lifecycle scenario checks usage, logs and cancellation"
)]
fn docker_ci_usage_counts_host_labelled_workflow_and_service_only() {
    use crate::{
        stats::{Reading, Sampled, Sampler},
        Outcome, Phase, RunRequest, Runner, RunnerConfig,
    };
    use std::{fmt::Write as _, fs, path::Path};
    use wrq_core::JobFile;
    struct Fixed;
    impl Sampler for Fixed {
        fn read(&self, ids: &[String], _: &mut crate::stats::Tree) -> Vec<(String, Reading)> {
            ids.iter()
                .map(|id| {
                    (
                        id.clone(),
                        Reading {
                            written: Some([("8:0".to_owned(), 7)].into()),
                            cpu_millis: 100,
                            cpu_sampled_at_ms: Some(crate::runner::now()),
                            cpu_usage_usec: None,
                            cpu_throttled_usec: None,
                            cpu_pressure_usec: None,
                            memory_peak: None,
                            memory: 1024,
                            quota_memory: None,
                            clean_file: None,
                            split: Some(crate::ContainerMemory {
                                anon_mib: 1,
                                file_mib: 2,
                                active_file_mib: 1,
                                current_mib: 4,
                                container_name: None,
                            }),
                        },
                    )
                })
                .collect()
        }
    }
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let mut runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "test-host".into(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner.sampled = Sampled::new(Box::new(Fixed));
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-test",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    runner
        .start(RunRequest {
            id: "plain",
            tree: &tree,
            job: file.job("ci").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.sample_stats();
    assert_eq!(runner.sampled.written_total("plain"), Some(7));
    let plain = runner.poll("plain").unwrap();
    assert_eq!(
        serde_json::to_value(&plain.usage).unwrap()["written_bytes"],
        7
    );
    assert_eq!(
        serde_json::to_value(&plain.usage).unwrap()["container_count"],
        1
    );
    let ended = runner.cancel("plain").unwrap();
    assert_eq!(ended.written_bytes, Some(7));
    assert_eq!(serde_json::to_value(&ended).unwrap()["written_bytes"], 7);
    assert_eq!(runner.attempt("plain").unwrap().written_bytes, Some(7));
    assert_eq!(runner.sampled.written_total("plain"), None);
    let workflow = tree.join("workflow.yml");
    let mut services = String::from("services:\n");
    for (name, host) in [("workflow", true), ("service", true), ("old", false)] {
        write!(services, "  {name}:\n    image: alpine:3.20\n    command: [sh, -c, 'echo {name}-log; sleep 600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: ci-test\n      wrq.runner: '{}'\n", runner.instance()).unwrap();
        if host {
            services.push_str("      wrq.host: test-host\n");
        }
    }
    fs::write(&workflow, services).unwrap();
    let path = workflow.to_str().unwrap();
    for verb in ["create", "start"] {
        let result = fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-123_JOB-ci",
            "--file",
            path,
            verb,
            "workflow",
            "service",
            "old",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    runner.sample_stats();
    assert_eq!(runner.sampled.written_total("ci-test"), Some(28));
    let attempt = runner.poll("ci-test").unwrap();
    assert_eq!(
        (attempt.usage.cpu_millis, attempt.usage.peak_cpu_millis),
        (300, 300)
    );
    assert_eq!(
        (attempt.usage.memory, attempt.usage.peak_memory),
        (3072, 3072)
    );
    assert_eq!(
        serde_json::to_value(&attempt.usage).unwrap()["container_count"],
        3
    );
    assert_eq!(attempt.usage.containers.len(), 3);
    assert!(attempt
        .usage
        .containers
        .values()
        .all(|memory| memory.current_mib == 4));
    assert!(attempt
        .usage
        .containers
        .keys()
        .any(|name| name.contains("workflow")));
    // Sampling still includes the task containers, but log capture does not.
    assert!(attempt.log.is_empty(), "{:?}", attempt.log);
    let owned = runner.resources("ci-test").unwrap();
    assert_eq!(owned.len(), 3);
    let attempt = runner.cancel("ci-test").unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert_eq!(attempt.outcome, Some(Outcome::Cancelled));
    assert!(attempt.cleaned);
    assert_eq!(runner.sampled.written_total("ci-test"), None);
    let names = fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"]);
    assert!(names.text().is_empty(), "{}", names.text());
    let calls = fake.calls();
    assert!(
        owned.iter().all(|id| {
            calls.iter().any(|call| {
                call.starts_with("stop -t ") && call.split_whitespace().any(|word| word == id)
            })
        }),
        "{calls:?}"
    );
    assert_eq!(
        fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-123_JOB-ci",
            "--file",
            path,
            "down",
            "--volumes"
        ])
        .code,
        0
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn docker_ci_orphan_without_created_label_is_swept_only_after_grace_and_for_its_runner() {
    use crate::{docker::Local, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let mut runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "sweep-host".into(),
            orphan_grace: Duration::from_secs(3600),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    fs::write(
        dir.path().join("attempts/live-attempts.json"),
        "[\"ci-active\"]",
    )
    .unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    for (name, job, owner, host) in [
        (
            "FORGEJO-ACTIONS-TASK-1_JOB-ci",
            "ci-gone",
            instance.as_str(),
            "sweep-host",
        ),
        ("active", "ci-active", instance.as_str(), "sweep-host"),
        ("other-runner", "ci-gone", "wrq.runner=other", "sweep-host"),
        ("other-host", "ci-gone", instance.as_str(), "elsewhere"),
    ] {
        let result = fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=ci-task",
            "--label",
            &format!("wrq.job={job}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            owner,
            "alpine:3.20",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    assert_eq!(
        fake.docker(&["create", "--name", "unlabelled", "alpine:3.20"])
            .code,
        0
    );
    runner.sweep_with(&Local, &[]).unwrap();
    assert!(fake
        .docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
        .text()
        .contains("FORGEJO-ACTIONS-TASK-1_JOB-ci"));
    runner.config.orphan_grace = Duration::ZERO;
    runner.sweep_with(&Local, &[]).unwrap();
    let names = fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"]);
    let text = names.text();
    let mut names: Vec<_> = text.lines().collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["active", "other-host", "other-runner", "unlabelled"]
    );
    assert_eq!(
        fake.docker(&[
            "rm",
            "--force",
            "active",
            "other-host",
            "other-runner",
            "unlabelled"
        ])
        .code,
        0
    );
}

#[test]
fn docker_ci_service_oom_ends_and_cleans_the_job() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "ci-oom-host".into(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-oom",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let workflow = tree.join("workflow.yml");
    fs::write(&workflow, format!("services:\n  database:\n    image: alpine:3.20\n    command: [sleep, '600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: ci-oom\n      wrq.host: ci-oom-host\n      wrq.runner: '{}'\n", runner.instance())).unwrap();
    let path = workflow.to_str().unwrap();
    for verb in ["create", "start"] {
        let result = fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-99_JOB-ci",
            "--file",
            path,
            verb,
            "database",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    fake.kill_for_memory("FORGEJO-ACTIONS-TASK-99_JOB-ci-database-1");
    let attempt = runner.poll("ci-oom").unwrap();
    assert_eq!(attempt.outcome, Some(Outcome::Oom));
    assert!(attempt.cleaned);
    assert_eq!(
        fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
            .text(),
        ""
    );
    assert_eq!(
        fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-99_JOB-ci",
            "--file",
            path,
            "down",
            "--volumes"
        ])
        .code,
        0
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn killed_log_reader_preserves_container_exit() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 0']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "signal-reader",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("signal-reader").unwrap();
    fake.docker(&["wait", &ids[0]]);
    fake.on_call(|_engine, op| {
        if op.starts_with("logs ") {
            return Some(Err(std::io::Error::other("signal: 9")));
        }
        None
    });
    let ended = runner.poll("signal-reader").unwrap();
    fake.clear_hook();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert!(ended
        .diagnostics
        .iter()
        .any(|note| note.starts_with("log capture failed: ") && note.contains("signal: 9")));
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fake one-job scenario covers the HTTP and exit combinations"
)]
fn docker_forgejo_http_log_failures_do_not_decide_the_exit() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "log-http-test".into(),
            stop_grace: Duration::from_secs(1),
            log_retry_interval: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    for (id, status, failures, code) in [
        ("pass-404", 404, 99, 0),
        ("pass-500", 500, 99, 0),
        ("fail-404", 404, 99, 7),
        ("fail-500", 500, 99, 7),
        ("transient", 500, 1, 0),
    ] {
        fs::write(tree.join("compose.yml"), format!("services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo task-finished; echo error-stream >&2; exit {code}']\n")).unwrap();
        runner
            .start_forgejo_with_files(
                RunRequest {
                    id,
                    tree: &tree,
                    job: file.job("ci").unwrap(),
                    cpu_ids: &[0],
                    args: &[],
                    project: "test",
                    worktree: "/test",
                    owner: None,
                    tests_pool: None,
                },
                &[(input.clone(), "/input".into())],
            )
            .unwrap();
        let ids = runner.resources(id).unwrap();
        assert_eq!(ids.len(), 1);
        fake.docker(&["wait", &ids[0]]);
        fake.fail_logs(&ids[0], status, failures, 1);
        let ended = runner.poll(id).unwrap();
        assert_eq!(
            ended.outcome,
            Some(if code == 0 {
                Outcome::Passed
            } else {
                Outcome::Failed(code)
            }),
            "{id}"
        );
        assert!(runner
            .logs(id)
            .unwrap()
            .iter()
            .any(|line| line.text == "error-stream"));
        if failures == 1 {
            assert!(ended.diagnostics.is_empty(), "{:?}", ended.diagnostics);
            assert!(runner
                .logs(id)
                .unwrap()
                .iter()
                .any(|line| line.text == "task-finished"));
        } else {
            assert!(
                ended
                    .diagnostics
                    .iter()
                    .any(|note| note.contains(&status.to_string())),
                "{:?}",
                ended.diagnostics
            );
        }
    }
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '300']\n",
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "still-running",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input.clone(), "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("still-running").unwrap();
    fake.fail_logs(&ids[0], 500, 99, 1);
    let running = runner.poll("still-running").unwrap();
    assert_eq!(running.phase, crate::Phase::Running);
    assert_eq!(running.outcome, None);
    assert_eq!(
        runner.cancel("still-running").unwrap().outcome,
        Some(Outcome::Cancelled)
    );
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "vanished",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("vanished").unwrap();
    let round = runner.round();
    assert!(round
        .containers_of("vanished", false)
        .iter()
        .any(|c| c.state.running && c.id == ids[0]));
    assert_eq!(fake.docker(&["rm", "--force", &ids[0]]).code, 0);
    runner.poll_in("vanished", &round).unwrap();
    let ended = runner.poll("vanished").unwrap();
    assert_eq!(
        ended.diagnostics,
        [format!(
            "log capture failed: container {} was removed before its log was read (HTTP 404)",
            ids[0]
        )]
    );
    assert!(
        matches!(ended.outcome, Some(Outcome::Error(ref reason)) if reason.contains("host restart")),
        "{:?}",
        ended.outcome
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn docker_forgejo_task_removed_after_round_inspect_leaves_one_job_log_intact() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo started; until test -f /release; do sleep 0.1; done; echo finished']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "ci-log-race".into(),
            log_retry_interval: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-log-race",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let main = runner.resources("ci-log-race").unwrap().remove(0);
    let reply = fake.docker(&[
        "create",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=ci-task",
        "--label",
        "wrq.job=ci-log-race",
        "--label",
        "wrq.host=ci-log-race",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "alpine:3.20",
        "true",
    ]);
    assert_eq!(reply.code, 0);
    let created = reply.text();
    let task = created.trim();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if let Ok((_, bytes)) = crate::ContainerEngine::container_logs(
            &*fake,
            &main,
            "stdout",
            None,
            std::time::Duration::from_secs(1),
        ) {
            if bytes.windows(7).any(|w| w == b"started") {
                break;
            }
        }
        crate::clock::sleep_blocking(std::time::Duration::from_millis(10));
    }
    let round = runner.round();
    assert!(round
        .containers_of("ci-log-race", false)
        .iter()
        .any(|c| c.id == task));
    // The one-job owns this task container and can remove it before the poll drains logs.
    assert_eq!(fake.docker(&["rm", task]).code, 0);
    let observed = runner.poll_in("ci-log-race", &round).unwrap();
    assert!(!observed.seen.contains_key(task));
    assert!(observed
        .log
        .iter()
        .any(|line| line.service == "job" && line.text == "started"));
    assert_eq!(fake.docker(&["exec", &main, "touch", "/release"]).code, 0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    let ended = runner.poll("ci-log-race").unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert!(ended.cleaned);
    let output = runner.logs("ci-log-race").unwrap();
    assert_eq!(
        output
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["started", "finished"]
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    assert!(ended.diagnostics.is_empty(), "{:?}", ended.diagnostics);
}

#[test]
fn docker_forgejo_log_fault_stops_a_running_one_job_before_cleanup() {
    use crate::{Outcome, Phase, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-fault-{}", std::process::id()),
            stop_grace: Duration::from_secs(1),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "fault",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    assert!(crate::docker::inspect(&runner.resources("fault").unwrap())
        .unwrap()
        .iter()
        .any(|container| container.state.running));
    runner
        .end(&mut attempt, Outcome::Error("log fault".into()))
        .unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert_eq!(runner.resources("fault").unwrap(), Vec::<String>::new());
    assert!(attempt.cleaned);
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

/// The end of a Forgejo one-job removes the task containers it can attribute to the job (its wrq
/// labels, or a task's name on the job's network), keeps other containers and reports retained
/// volume mounts once (the fake's form of the e2e kill test).
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario sets up every kind of task resource"
)]
fn docker_forgejo_cleanup_removes_only_attributable_task_containers_and_keeps_volumes() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-cleanup-{}", std::process::id()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "kill",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let claim = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "failed-claim",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let main = runner.inspect(&claim.id).unwrap().pop().unwrap();
    fake.kill_for_memory(&main.id);
    assert_eq!(
        runner.set_frozen(&claim.id, true).unwrap().phase,
        crate::Phase::Ended
    );
    let network = format!("{}-default", attempt.project_name);
    let task = |job: &str| {
        format!(
            "--label wrq.managed=true --label wrq.component=ci-task --label wrq.job={job} --label wrq.runner={} --label wrq.source.project=sergey/ruex --label wrq.source.commit=3a4b5c6d --label wrq.source.run=2739 --label wrq.name=gate",
            runner.instance()
        )
    };
    let create = |line: &str| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let made = fake.docker(&[&["create"][..], &words].concat());
        assert_eq!(made.code, 0, "{line}: {}", made.stderr);
    };
    let networks = fake
        .docker(&["network", "ls", "--format", "{{.Name}}"])
        .text();
    assert!(networks.lines().any(|name| name == network), "{networks}");
    let info = fake.docker(&["volume", "inspect", "wrq-tools"]);
    assert_eq!(info.code, 0, "{}", info.stderr);
    assert!(info.text().contains("wrq.persistent"));
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-1_job {} --network {network} -v wrq-tools:/opt/wrq/tools -v pair:/a -v pair-env:/b alpine:3.20",
        task("kill")
    ));
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-2_job {} -v shared:/a -v shared-env:/b -v alone:/c alpine:3.20",
        task("kill")
    ));
    create("--name outside -v shared:/x alpine:3.20");
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-3_step --network {network} alpine:3.20"
    ));
    create("--name FORGEJO-ACTIONS-TASK-4_elsewhere alpine:3.20");
    assert!(
        !runner.set_frozen("kill", true).unwrap().frozen,
        "one-job alone cannot confirm a task pause"
    );
    let task_file = tree.join("task.yml");
    fs::write(&task_file, format!("services:\n  task:\n    container_name: load-freeze-task\n    image: alpine:3.20\n    command: [sleep, '600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: kill\n      wrq.host: {}\n      wrq.runner: {}\n", attempt.host, runner.instance())).unwrap();
    let compose = [
        "compose",
        "--project-name",
        "load-freeze",
        "--file",
        task_file.to_str().unwrap(),
    ];
    for verb in ["create", "start"] {
        let reply = fake.docker(&[compose.as_slice(), &[verb, "task"]].concat());
        assert_eq!(reply.code, 0, "{}", reply.stderr);
    }
    let main = runner
        .inspect("kill")
        .unwrap()
        .into_iter()
        .find(|c| crate::lifecycle::is_main(&attempt, c))
        .unwrap();
    let task_id = fake
        .docker(&[
            "ps",
            "--all",
            "--filter",
            "label=wrq.component=ci-task",
            "--filter",
            &format!("label=wrq.host={}", attempt.host),
            "--quiet",
            "--no-trunc",
        ])
        .text();
    let status = |id| {
        let observation = fake.docker(&["inspect", id]);
        assert_eq!(observation.code, 0, "{id}: {}", observation.stderr);
        serde_json::from_str::<serde_json::Value>(&observation.text()).unwrap()[0]["State"]
            ["Status"]
            .clone()
    };
    std::env::set_var("FAKE_DOCKER_FAIL_PAUSE", task_id.trim());
    let refused = runner.set_frozen("kill", true);
    let observed = runner.poll("kill");
    std::env::remove_var("FAKE_DOCKER_FAIL_PAUSE");
    refused.unwrap_err();
    assert!(!observed.unwrap().frozen);
    assert!(runner.attempt("kill").unwrap().freeze_intent.is_some());
    let restarted = Runner::open(dir.path().join("attempts"), runner.config.clone()).unwrap();
    let tracked = ["kill".to_owned()].into();
    restarted
        .maintain_recovering(
            &tracked,
            &tracked,
            std::num::NonZeroUsize::MIN,
            || {},
            |_| {},
        )
        .unwrap();
    assert!(restarted.attempt("kill").unwrap().freeze_intent.is_none());
    assert_eq!(
        status(task_id.trim()),
        "running",
        "startup must not replay the withdrawn pause"
    );
    assert!(!runner.poll("kill").unwrap().frozen);
    assert_eq!(status(task_id.trim()), "running");
    let mut frozen = runner.set_frozen("kill", true).unwrap();
    assert_eq!(status(task_id.trim()), "paused");
    assert_eq!(status(&main.id), "running", "one-job keeps reporting");
    let since = frozen.overload_freeze.since_ms.unwrap() - 310_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 5_000;
    runner.save(&frozen).unwrap();
    assert_eq!(
        runner.poll("kill").unwrap().phase,
        crate::Phase::Running,
        "frozen time does not count against wrq's timeout"
    );
    create(&format!(
        "--name late-task {} --label wrq.host={} alpine:3.20",
        task("kill"),
        attempt.host
    ));
    fake.join_network("late-task", &network, &[]);
    let late = fake.docker(&["inspect", "late-task"]);
    let late: serde_json::Value = serde_json::from_slice(&late.stdout).unwrap();
    std::env::set_var("FAKE_DOCKER_FAIL_PAUSE", late[0]["Id"].as_str().unwrap());
    let thawed = runner.set_frozen("kill", false);
    std::env::remove_var("FAKE_DOCKER_FAIL_PAUSE");
    attempt = thawed.unwrap();
    assert_eq!(status("late-task"), "running");
    assert_eq!(status(task_id.trim()), "running");
    assert!(attempt.overload_freeze.since_ms.is_none());
    assert_eq!(
        fake.docker(&[compose.as_slice(), &["down"]].concat()).code,
        0
    );
    create(&format!(
        "--name another-job {} alpine:3.20",
        task("another")
    ));
    runner
        .end(&mut attempt, Outcome::Error("killed".into()))
        .unwrap();
    assert!(attempt.cleaned);
    let names = fake
        .docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
        .text();
    let mut kept: Vec<&str> = names.lines().collect();
    kept.sort_unstable();
    assert_eq!(
        kept,
        ["FORGEJO-ACTIONS-TASK-4_elsewhere", "another-job", "outside"]
    );
    let volumes = fake.docker(&["volume", "ls", "--quiet"]).text();
    let mut volumes: Vec<&str> = volumes.lines().collect();
    volumes.sort_unstable();
    let retained_names = ["alone", "pair", "pair-env", "shared", "shared-env"];
    assert_eq!(volumes, [&retained_names[..], &["wrq-tools"]].concat());
    let report: Vec<_> = attempt
        .log
        .iter()
        .filter(|line| line.text.contains("task may remain claimed"))
        .map(|line| line.text.clone())
        .collect();
    assert_eq!(report.len(), 1, "{report:?}");
    assert!(!report[0].contains("wrq-tools"), "{:?}", report);
    let (removed, retained) = report[0].split_once("retained volumes").unwrap();
    assert!(removed.contains("removed volumes: none"), "{removed}");
    for name in retained_names {
        assert!(
            retained.contains(&format!("volume {name} created 20")),
            "{retained}"
        );
        assert!(retained.contains("mounted by FORGEJO-ACTIONS-TASK-2_job"));
    }
    runner
        .end(&mut attempt, Outcome::Error("again".into()))
        .unwrap();
    for args in [
        &[
            "rm",
            "--force",
            "outside",
            "FORGEJO-ACTIONS-TASK-4_elsewhere",
            "another-job",
        ][..],
        &[
            "volume",
            "rm",
            "alone",
            "pair",
            "pair-env",
            "shared",
            "shared-env",
            "wrq-tools",
        ],
    ] {
        assert_eq!(fake.docker(args).code, 0, "{args:?}");
    }
}

#[test]
fn forgejo_recovery_tolerates_a_task_removed_after_listing_but_not_an_inspect_refusal() {
    forgejo_recovery_with_vanished_task("");
}

#[test]
fn forgejo_recovery_tolerates_podmans_missing_task_response() {
    forgejo_recovery_with_vanished_task(
        "no container with name or ID \"{id}\" found: no such container",
    );
}

#[test]
fn forgejo_recovery_tolerates_podman_state_refresh_after_task_removal() {
    for message in [
        "no container with ID {id} found in database: no such container",
        "container {id} does not exist in database: no such container",
    ] {
        forgejo_recovery_with_vanished_task(message);
    }
}

fn forgejo_recovery_with_vanished_task(podman: &str) {
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner =
        crate::Runner::open(root.join("attempts"), crate::RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.forgejo_cleanup = Some(crate::model::CiTaskCleanup::default());
    attempt.outcome = Some(crate::Outcome::Passed);
    fs::create_dir(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    let task = fake.docker(&[
        "create",
        "--name",
        "FORGEJO-ACTIONS-TASK-2_step",
        "alpine:3.20",
    ]);
    assert_eq!(task.code, 0);
    let id = task.text().trim().to_owned();
    let allow_remove = root.join("allow-remove");
    let podman = podman.replace("{id}", &id);
    // Reproduce another attempt's teardown between the engine-wide name listing and this
    // attempt's inspect. Return the captured listing, even though the container is now gone.
    let allow_remove_hook = allow_remove.clone();
    let id_hook = id.clone();
    let podman_hook = podman.to_owned();
    fake.on_call(move |engine, op| {
        if op == format!("inspect {id_hook}") {
            if !allow_remove_hook.exists() {
                return Some(Err(std::io::Error::other("permission denied")));
            }
            let _ = engine.docker(&["container", "rm", "--force", &id_hook]);
            if !podman_hook.is_empty() {
                return Some(Err(std::io::Error::other(format!(
                    "Error response from daemon: {podman_hook}"
                ))));
            }
        }
        None
    });
    let error = runner.cleanup_ci_tasks(&mut attempt).unwrap_err();
    assert!(error.to_string().contains("permission denied"), "{error}");
    assert!(!attempt.forgejo_cleanup.as_ref().unwrap().prepared);
    fs::write(allow_remove, "").unwrap();
    runner.cleanup_ci_tasks(&mut attempt).unwrap();
    fake.clear_hook();
    assert!(attempt.forgejo_cleanup.unwrap().prepared);
    assert_ne!(fake.docker(&["container", "inspect", &id]).code, 0);
}

#[test]
fn docker_compose_config_includes_a_profiled_started_service_and_its_volumes() {
    use crate::{retention_tests::attempt, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::Compose;
    let _docker = crate::MockEngine::install();

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("docker.compose")).unwrap();
    let tree = fs::canonicalize(tree).unwrap();
    fs::write(
        tree.join("docker.compose/profile.yml"),
        "services:\n  job:\n    image: alpine\n    profiles: [manual]\n    volumes: [cache:/cache]\nvolumes:\n  cache:\n    name: cache-volume\n",
    )
    .unwrap();
    let runner = Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(dir.path(), "0123456789abcdef", 512),
        root: dir.path().join("attempts"),
        config: RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    fs::create_dir_all(runner.directory("j")).unwrap();
    fs::write(runner.directory("j").join("override.yml"), "services: {}\n").unwrap();
    let mut attempt = attempt();
    attempt.tree = tree;
    attempt.compose = "docker.compose/profile.yml".into();
    attempt.service = "job".into();
    let compose = Compose::load(&attempt.tree, &attempt.compose, &|path| {
        fs::read_to_string(path)
    })
    .unwrap();
    let started = compose.started_by(&attempt.service).unwrap();
    let config = runner.resolved_config(&attempt, &started).unwrap();
    assert_eq!(
        config.volumes["cache"].name.as_deref(),
        Some("cache-volume")
    );
}

#[test]
fn old_attempts_without_environment_still_load() {
    let mut saved = serde_json::to_value(crate::retention_tests::attempt()).unwrap();
    saved.as_object_mut().unwrap().remove("env");
    let attempt: crate::Attempt = serde_json::from_value(saved).unwrap();
    assert!(attempt.env.values().is_empty());
}

#[test]
fn saved_environment_cannot_redirect_compose_after_restart() {
    let runner = crate::Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(std::path::Path::new("unused"), "0123456789abcdef", 512),
        root: "unused".into(),
        config: crate::RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    for name in [
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "HOME",
        "PATH",
    ] {
        let mut value = serde_json::to_value(crate::retention_tests::attempt()).unwrap();
        value["env"] = serde_json::json!({name: "private-control-value"});
        let saved: crate::Attempt = serde_json::from_value(value).unwrap();
        // version needs no daemon; a recovered unsafe value must be refused before any command.
        let error = runner.compose(&saved, &["version"]).unwrap_err();
        assert!(matches!(error, crate::Error::Invalid(_)), "{error}");
        assert!(error.to_string().contains(name), "{error}");
        assert!(
            !error.to_string().contains("private-control-value"),
            "{error}"
        );
    }
}

#[test]
fn boot_identity_is_nonempty_and_stable() {
    let first = boot_id().unwrap();
    assert_ne!(first, "");
    assert_eq!(boot_id().unwrap(), first);
    #[cfg(target_os = "linux")]
    assert_eq!(
        first,
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
    );
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(first, String::from_utf8_lossy(&output.stdout).trim());
    }
}

#[test]
fn macos_boot_identity_rejects_failed_and_empty_observations() {
    use crate::runner::macos_boot_id;
    for (text, status) in [("boot", "1"), ("", "0"), (" \n\t", "0")] {
        macos_boot_id(&mut sysctl(text, text, status)).unwrap_err();
    }
}

#[test]
fn macos_boot_identity_survives_clock_corrections_and_changes_on_reboot() {
    use crate::runner::macos_boot_id;
    let session = "586F4A04-E676-439C-BE18-717627D47AC5";
    let saved = macos_boot_id(&mut sysctl(session, "{ sec = 1000, usec = 0 }", "0")).unwrap();
    // XNU adjusts kern.boottime backwards/forwards with the calendar clock in one boot.
    for corrected in ["{ sec = 900, usec = 0 }", "{ sec = 1100, usec = 0 }"] {
        let current = macos_boot_id(&mut sysctl(session, corrected, "0")).unwrap();
        assert_eq!(
            saved, current,
            "a clock correction must not report a reboot"
        );
    }
    assert_eq!(saved, session);
    let rebooted = macos_boot_id(&mut sysctl(
        "E90032B4-6D92-49D6-83CE-B90B612EE428",
        "{ sec = 1000, usec = 0 }",
        "0",
    ))
    .unwrap();
    assert_ne!(
        saved, rebooted,
        "a new boot session must still report a reboot"
    );
}

fn sysctl(session: &str, boot_time: &str, status: &str) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    // Model the two kernel observations without changing the host clock or process-wide PATH.
    command
        .args([
            "-c",
            r#"
test "$1" = -n || exit 2
case "$2" in
    kern.boottime) printf '%s\n' "$WRQ_TEST_BOOT_TIME" ;;
    kern.bootsessionuuid) printf '%s\n' "$WRQ_TEST_BOOT_ID" ;;
    *) exit 2;;
esac
exit "$WRQ_TEST_STATUS"
"#,
            "sysctl",
        ])
        .env("WRQ_TEST_BOOT_ID", session)
        .env("WRQ_TEST_BOOT_TIME", boot_time)
        .env("WRQ_TEST_STATUS", status);
    command
}

#[test]
fn tools_volume_survives_a_container_job() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: [sleep, '300']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\ntools=true\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut plain = file.job("j").unwrap().clone();
    plain.tools = false;
    runner
        .start(RunRequest {
            id: "plain",
            tree: &tree,
            job: &plain,
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("plain").unwrap();
    assert!(!fake
        .docker(&["volume", "ls", "--quiet"])
        .text()
        .lines()
        .any(|name| name == "wrq-tools"));
    runner
        .start(RunRequest {
            id: "j",
            tree: &tree,
            job: file.job("j").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("j").unwrap();
    runner.maintain().unwrap();
    let info = fake.docker(&["volume", "inspect", "wrq-tools"]);
    assert_eq!(info.code, 0);
    assert!(info.text().contains("wrq.persistent"));
    let before = info.text();
    runner
        .start(RunRequest {
            id: "again",
            tree: &tree,
            job: file.job("j").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("again").unwrap();
    assert_eq!(
        fake.docker(&["volume", "inspect", "wrq-tools"]).text(),
        before
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn tools_override_passes_fake_compose_config_after_stamp() {
    use std::path::Path;
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let base = "services:\n  job:\n    image: alpine\n";
    let path = dir.path().join("compose.yml");
    let override_path = dir.path().join("override.yml");
    std::fs::write(&path, base).unwrap();
    let compose = Compose::load(dir.path(), Path::new("compose.yml"), &|_| {
        Ok(base.to_owned())
    })
    .unwrap();
    let jobs = JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\ntools=true\n").unwrap();
    let doc = compose_override(&OverrideRequest {
        job: jobs.job("j").unwrap(),
        compose: &compose,
        job_id: "j",
        project_name: "wrq-j",
        host: "h",
        cpu_ids: &[0],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let mut value: serde_norway::Value = serde_norway::from_str(&doc.to_yaml().unwrap()).unwrap();
    crate::runner::stamp(&mut value, 1, "wrq-j", "instance", &[]);
    assert_eq!(value["volumes"]["wrq-tools"]["name"], "wrq-tools");
    assert!(value["volumes"]["wrq-tools"].get("labels").is_none());
    std::fs::write(&override_path, serde_norway::to_string(&value).unwrap()).unwrap();
    let reply = fake.docker(&[
        "compose",
        "--project-name",
        "p",
        "--file",
        path.to_str().unwrap(),
        "--file",
        override_path.to_str().unwrap(),
        "config",
        "--format",
        "json",
    ]);
    assert_eq!(reply.code, 0, "{}", reply.stderr);
}

#[test]
fn the_runner_override_labels_job_resources_with_the_scheme() {
    use crate::runner::stamp;
    use std::path::Path;
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

    let text = "services:\n  job:\n    build: .\n    volumes: ['scratch:/scratch', '/anon']\nvolumes:\n  scratch: {}\n";
    let compose = Compose::load(Path::new("/tree"), Path::new("c.yml"), &|_| {
        Ok(text.to_owned())
    })
    .unwrap();
    let file = JobFile::parse("[jobs.j]\nkind='container'\ncompose='c.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\n").unwrap();
    let doc = compose_override(&OverrideRequest {
        job: file.job("j").unwrap(),
        compose: &compose,
        job_id: "j1",
        project_name: "wrq-j1",
        host: "h",
        cpu_ids: &[0],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let mut yaml: serde_norway::Value = serde_norway::from_str(&doc.to_yaml().unwrap()).unwrap();
    stamp(
        &mut yaml,
        1234,
        "wrq-x-j1",
        "0123456789abcdef",
        &[
            ("wrq.kind", "quint"),
            ("wrq.name", "j"),
            ("wrq.source", "ruex"),
        ],
    );
    let doc = serde_json::to_value(yaml).unwrap();
    let scheme = serde_json::json!({
        "wrq.managed": "true", "wrq.component": "job", "wrq.created": "1234",
        "wrq.job": "j1", "wrq.host": "h", "wrq.runner": "0123456789abcdef"
    });
    // A container says what it is; the networks and volumes carry only the job's id.
    assert_eq!(
        doc["services"]["job"]["labels"],
        serde_json::json!({
            "wrq.managed": "true", "wrq.component": "job", "wrq.created": "1234",
            "wrq.job": "j1", "wrq.host": "h", "wrq.runner": "0123456789abcdef",
            "wrq.kind": "quint", "wrq.name": "j", "wrq.source": "ruex"
        })
    );
    for labels in [
        &doc["networks"]["default"]["labels"],
        &doc["volumes"]["scratch"]["labels"],
        &doc["volumes"]["wrq-anon-job-0"]["labels"],
    ] {
        assert_eq!(labels, &scheme);
    }
    let image = &doc["services"]["job"]["build"]["labels"];
    for (key, value) in [
        ("wrq.managed", "true"),
        ("wrq.component", "job"),
        ("wrq.created", "1234"),
        ("wrq.image.job", "j1"),
        ("wrq.image.host", "h"),
        ("wrq.image.runner", "0123456789abcdef"),
    ] {
        assert_eq!(image[key], value, "{key}");
    }
}

#[test]
fn persistent_volume_name_sanitizes_and_falls_back() {
    assert_eq!(
        crate::runner::persistent_volume_name("wrq", "pnpm-store"),
        "wrq-vol-wrq-pnpm-store"
    );
    assert_eq!(
        crate::runner::persistent_volume_name("Sergey/Ruex", "Cache_1"),
        "wrq-vol-sergey-ruex-cache_1"
    );
    assert_eq!(
        crate::runner::persistent_volume_name("///", "pnpm-store"),
        "wrq-vol-default-pnpm-store"
    );
}

#[test]
fn outputs_replaces_existing_root_and_reports_unreaped_and_other_errors() {
    use crate::{docker::Container, RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse(
        "[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n",
    )
    .unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "outputs-edge",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    attempt.outputs = vec!["state".into()];
    attempt.expectation = None;
    let main_id = attempt.main_container_id.clone().unwrap();
    let mut main: Container = crate::docker::inspect(&[main_id]).unwrap().pop().unwrap();
    main.config.working_dir = "/job".into();

    // Pre-create outputs root so root.exists branch removes it.
    let root = dir.path().join("attempts/outputs-edge/outputs");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("stale"), "old").unwrap();

    // Unreaped timeout on state copy retains partial state message.
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                crate::bounded::Unreaped,
            )));
        }
        None
    });
    let err = runner.outputs(&attempt, &main).unwrap_err();
    assert!(
        err.to_string().contains("partial state retained"),
        "unexpected error: {err}"
    );

    // Non-timeout/size error propagates via Err(error) => return Err(error.into).
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::other("copy boom")));
        }
        None
    });
    let err = runner.outputs(&attempt, &main).unwrap_err();
    fake.clear_hook();
    assert!(err.to_string().contains("copy boom"), "{err}");
}

#[test]
fn cleanup_recordless_tears_down_owned_and_job_made_but_keeps_persistent_and_foreign() {
    use crate::{Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let inst = runner.instance();
    let host = &runner.config().host;
    let id = "lost-record-job";

    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "lost-main",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "network",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "lost-net",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "lost-vol",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "--label",
            "wrq.persistent=true",
            "lost-persist-vol",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "lost-child",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.ci.run={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "foreign-job",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            "wrq.job=other-job",
            "alpine:3.20",
        ])
        .code,
        0
    );

    assert_eq!(runner.resources(id).unwrap().len(), 1);
    assert!(runner.cleanup_recordless(id).unwrap());
    assert!(runner.resources(id).unwrap().is_empty());
    assert_ne!(fake.docker(&["inspect", "lost-main"]).code, 0);
    assert_ne!(fake.docker(&["network", "inspect", "lost-net"]).code, 0);
    assert_ne!(fake.docker(&["volume", "inspect", "lost-vol"]).code, 0);
    assert_ne!(fake.docker(&["inspect", "lost-child"]).code, 0);
    // Persistent volume and foreign job container must survive.
    assert_eq!(
        fake.docker(&["volume", "inspect", "lost-persist-vol"]).code,
        0
    );
    assert_eq!(fake.docker(&["inspect", "foreign-job"]).code, 0);

    // Deferred owned volume removal returns Ok(false) so caller retries instead of releasing.
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "busy-owned-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume busy-owned-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove busy-owned-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    assert!(!runner.cleanup_recordless(id).unwrap());
    fake.clear_hook();
    assert!(runner.cleanup_recordless(id).unwrap());

    // Deferred job-made volume removal also returns Ok(false) until retry succeeds.
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.ci.run={id}"),
            "busy-child-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume busy-child-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove busy-child-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    assert!(!runner.cleanup_recordless(id).unwrap());
    fake.clear_hook();
    assert!(runner.cleanup_recordless(id).unwrap());
}
