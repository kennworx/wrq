//! Queued, held and running jobs pin their input beyond the archive retention window.
use crate::{http_tests::Fixture, Manager, Request, SqliteStore};
use std::path::PathBuf;
use wrq_runner::Phase;

fn open(root: &std::path::Path) -> Manager<SqliteStore> {
    Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap()
}

/// Submit `id` with the shared test input; every id gets the same tree.
fn submit(coordinator: &mut Manager<SqliteStore>, id: &str) -> PathBuf {
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.id = id.into();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.jobs[id].tree.clone()
}

pub(crate) fn age_archive(tree: &std::path::Path) {
    for path in [tree.to_path_buf(), tree.with_extension("tar.gz")] {
        if path.exists() {
            std::fs::File::open(path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
                .unwrap();
        }
    }
}

fn present(tree: &std::path::Path) -> bool {
    tree.is_dir() && tree.with_extension("tar.gz").is_file()
}

fn control(coordinator: &mut Manager<SqliteStore>, verb: &str, id: &str) {
    let mut request = Request::new(verb);
    request.id = Some(id.into());
    coordinator.handle(&request, 5).unwrap();
}

/// A running job whose attempt directory (its record and log) exists.
fn run(coordinator: &mut Manager<SqliteStore>, root: &std::path::Path, id: &str) {
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Running;
    let mut active = crate::pool_service_tests::ended_attempt();
    active.id = id.into();
    active.phase = Phase::Running;
    std::fs::create_dir_all(root.join("attempts").join(id)).unwrap();
    wrq_runner::save_attempt_to_db(&root.join("attempts"), &active).unwrap();
}

fn cleaned_attempt(id: &str, outcome: wrq_runner::Outcome) -> wrq_runner::Attempt {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.outcome = Some(outcome);
    attempt.cleaned = true;
    attempt
}

// r[verify storage.archive-expiry]
#[test]
fn archive_sweep_uses_age_and_keeps_a_queued_jobs_old_input() {
    use crate::archive::{prune_archives, report_sweep, Removed};
    use std::time::{Duration, UNIX_EPOCH};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let queued = submit(&mut coordinator, "queued");
    age_archive(&queued);
    let old = root.path().join("archives/old.tar.gz");
    let recent = root.path().join("archives/recent.tar.gz");
    std::fs::write(&old, "discard").unwrap();
    std::fs::File::open(&old)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(UNIX_EPOCH))
        .unwrap();
    std::fs::write(&recent, "keep").unwrap();
    std::fs::File::open(&recent)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_hours(24)))
        .unwrap();
    let needed = [queued.clone(), queued.with_extension("tar.gz")].into();
    let age = Duration::from_hours(72);
    let early = prune_archives(
        root.path(),
        &needed,
        UNIX_EPOCH + age - Duration::from_secs(1),
        age,
    )
    .unwrap();
    assert_eq!(early.next_expiry, Some(UNIX_EPOCH + age));
    assert!(report_sweep(Some(Removed::default()), early.removed).is_none());
    let sweep = prune_archives(root.path(), &needed, UNIX_EPOCH + age, age).unwrap();
    assert_eq!(sweep.removed.entries, 1);
    assert!(report_sweep(Some(Removed::default()), sweep.removed)
        .unwrap()
        .contains("1 archive entries"));
    assert!(report_sweep(None, Removed::default()).is_none());
    assert!(report_sweep(
        None,
        Removed {
            entries: 1,
            bytes: 1
        }
    )
    .unwrap()
    .contains("skipped on split host"));
    assert!(present(&queued) && recent.is_file());
    assert!(!old.exists());
}

#[tokio::test(start_paused = true)]
async fn idle_pool_reconciles_external_archives_and_checkpoints_after_a_minute() {
    use crate::pool_service::{refresh, Tasks};
    use std::time::Duration;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open_pool(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let remotes = crate::runner_transport::Runners::new();
    let mut check = || refresh(&mut coordinator, &remotes, &mut Tasks::new()).unwrap();
    check();
    let stale = root.path().join("archives/stale");
    let checkpoint = root.path().join("attempts/checkpoints/stale");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::create_dir_all(&checkpoint).unwrap();
    age_archive(&stale);
    tokio::time::advance(Duration::from_secs(59)).await;
    check();
    assert!(stale.exists() && checkpoint.exists());
    tokio::time::advance(Duration::from_secs(1)).await;
    check();
    assert!(!stale.exists() && !checkpoint.exists());
}

#[test]
fn idle_retention_follows_paused_references_and_replaced_jobs_without_waiting() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    age_archive(&tree);
    let checkpoint = root.path().join("attempts/checkpoints/job-1");
    std::fs::create_dir_all(&checkpoint).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Paused;
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "job-1".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    let at = Some(wrq_runner::clock::std_instant());
    let now = std::time::SystemTime::now();
    coordinator.retain_archives_at(at, now).unwrap();
    assert!(present(&tree) && checkpoint.exists());
    coordinator.state.jobs.get_mut("job-1").unwrap().checkpoint = None;
    let _published = coordinator.state.jobs.take_dirty();
    coordinator.retain_archives_at(at, now).unwrap();
    assert!(present(&tree) && !checkpoint.exists());

    let paused = coordinator.state.jobs.clone();
    let job = coordinator.state.jobs.remove("job-1").unwrap();
    coordinator.retain_archives_at(at, now).unwrap();
    assert!(!tree.exists());
    std::fs::create_dir_all(&checkpoint).unwrap();
    coordinator.state.jobs.insert("job-1".into(), job);
    coordinator.retain_archives_at(at, now).unwrap();
    assert!(!checkpoint.exists());
    std::fs::create_dir_all(&checkpoint).unwrap();
    coordinator.state.jobs = paused;
    coordinator.retain_archives_at(at, now).unwrap();
    assert!(!checkpoint.exists());
}

#[test]
fn idle_retention_honors_archive_expiry_and_retries_failed_sweeps() {
    use std::time::{Duration, UNIX_EPOCH};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let stale = root.path().join("archives/stale");
    std::fs::create_dir_all(&stale).unwrap();
    age_archive(&stale);
    let at = Some(wrq_runner::clock::std_instant());
    let age = coordinator.state.ledger.config().retention.archives;
    let expiry = UNIX_EPOCH + age;
    let early = expiry - Duration::from_secs(1);
    coordinator.retain_archives_at(at, early).unwrap();
    assert!(stale.exists());
    coordinator.retain_archives_at(at, expiry).unwrap();
    assert!(!stale.exists());

    let checkpoint = root.path().join("attempts/checkpoints/broken");
    std::fs::create_dir_all(checkpoint.parent().unwrap()).unwrap();
    std::fs::write(&checkpoint, "not a directory").unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.retention.archives = Duration::ZERO;
    coordinator.state.ledger.reload(config.clone());
    coordinator.retain_archives_at(at, expiry).unwrap_err();
    std::fs::remove_file(&checkpoint).unwrap();
    std::fs::create_dir(&checkpoint).unwrap();
    config.retention.archives = age;
    coordinator.state.ledger.reload(config);
    coordinator.retain_archives_at(at, expiry).unwrap();
    assert!(
        !checkpoint.exists(),
        "a failure invalidates the last good sweep"
    );
}

// r[verify storage.log-expiry]
#[test]
fn attempt_sweep_requires_live_coordinator_confirmation_for_the_exact_attempt() {
    use std::{sync::Arc, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    submit(&mut coordinator, "job-1");
    let runner = Arc::new(
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                retention_age: Duration::from_secs(10),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    coordinator.local_runner = Some(Arc::clone(&runner));
    let old = cleaned_attempt("job-1", wrq_runner::Outcome::Passed);
    let latest = cleaned_attempt("job-1-1", wrq_runner::Outcome::Passed);
    for attempt in [&old, &latest] {
        let directory = runner.directory(&attempt.id);
        std::fs::create_dir(&directory).unwrap();
        wrq_runner::save_attempt_to_db(&root.path().join("attempts"), attempt).unwrap();
    }
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_number = 1;
    job.attempts.push(
        serde_json::from_value(serde_json::json!({
            "attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,
            "reason":"Exited","ran_s":1,"ended_at":wrq_core::UnixMillis::from_millis(2000).to_utc_text().unwrap()
        }))
        .unwrap(),
    );
    for phase in [Phase::Queued, Phase::Running, Phase::Paused] {
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = phase;
        assert_eq!(coordinator.retain_local_attempts(12_000).0.entries, 0);
        assert!(runner.directory(&old.id).is_dir() && runner.directory(&latest.id).is_dir());
    }
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Ended;
    job.ended_ms = latest.ended_ms;
    assert_eq!(
        coordinator.state.forget_ended_beyond(0, Some(root.path())),
        0
    );
    let config = root.path().join("host.toml");
    std::fs::write(&config, "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[retention]\nattempts='168h'\n").unwrap();
    coordinator.config_path = Some(config);
    let error = coordinator.reload_config().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("retention.attempts requires a runner restart"),
        "{error:#}"
    );
    assert!(runner.directory(&old.id).is_dir());
    assert_eq!(coordinator.retain_local_attempts(11_999).0.entries, 0);
    assert_eq!(coordinator.retain_local_attempts(12_000).0.entries, 1);
    assert!(!runner.directory(&old.id).exists());
    assert!(
        runner.directory(&latest.id).exists(),
        "runner status is not an observation"
    );
    assert!(!wrq_runner::log_retained(&root.path().join("attempts"), &old.id).unwrap());
    coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some((&latest).into());
    let attempts = root.path().join("attempts");
    let conn = rusqlite::Connection::open(attempts.join("attempts.sqlite")).unwrap();
    conn.execute(
        "UPDATE attempts SET phase = 'invalid' WHERE id = ?1",
        [&latest.id],
    )
    .unwrap();
    assert_eq!(coordinator.retain_local_attempts(12_000).0.entries, 0);
    assert!(wrq_runner::attempt_version_readonly(&attempts, &latest.id).is_some());
    wrq_runner::save_attempt_to_db(&attempts, &latest).unwrap();
    assert_eq!(coordinator.retain_local_attempts(12_000).0.entries, 1);
    assert_eq!(coordinator.retain_local_attempts(12_000).0.entries, 0);
    assert_eq!(
        coordinator.state.forget_ended_beyond(0, Some(root.path())),
        1
    );
}

#[test]
fn a_job_that_ends_keeps_recent_input_within_the_retention_window() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    run(&mut coordinator, root.path(), "job-1");
    assert!(present(&tree));
    let attempt = cleaned_attempt("job-1", wrq_runner::Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), true).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
    coordinator.retain_archives().unwrap();
    assert!(
        present(&tree),
        "recent input survives both settlement and the sweep"
    );
    assert!(wrq_runner::attempt_version_readonly(&root.path().join("attempts"), "job-1").is_some());
}

#[test]
fn a_job_that_fails_to_settle_drops_its_input_too() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    run(&mut coordinator, root.path(), "job-1");
    age_archive(&tree);
    coordinator
        .observed("job-1", Err(anyhow::anyhow!("attempt missing")), true)
        .unwrap();
    assert!(!tree.exists());
}

#[test]
fn the_pass_drops_the_input_of_an_ended_job_whose_attempt_directory_remains() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    run(&mut coordinator, root.path(), "job-1");
    age_archive(&tree);
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Ended;
    assert!(present(&tree));
    coordinator.retain_archives().unwrap();
    assert!(!tree.exists());
    assert!(!tree.with_extension("tar.gz").exists());
}

// r[verify storage.archive-sharing]
#[test]
fn a_paused_job_keeps_its_input_until_it_is_cancelled() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    run(&mut coordinator, root.path(), "job-1");
    age_archive(&tree);
    let attempt = cleaned_attempt("job-1", wrq_runner::Outcome::Paused("at cap".into()));
    coordinator.observed("job-1", Ok(attempt), true).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Paused);
    assert!(present(&tree), "a paused job resumes from its input");
    coordinator.retain_archives().unwrap();
    assert!(present(&tree));
    control(&mut coordinator, "cancel", "job-1");
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
    assert!(!tree.exists(), "cancelling a paused job ends it");
    assert!(!tree.with_extension("tar.gz").exists());
}

// r[verify storage.archive-sharing]
#[test]
fn jobs_sharing_one_tree_keep_it_until_the_last_has_ended() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    assert_eq!(submit(&mut coordinator, "job-2"), tree);
    age_archive(&tree);
    run(&mut coordinator, root.path(), "job-1");
    let attempt = cleaned_attempt("job-1", wrq_runner::Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), true).unwrap();
    assert!(present(&tree), "job-2 has not ended");
    control(&mut coordinator, "cancel", "job-2");
    assert!(!tree.exists());
    assert!(!tree.with_extension("tar.gz").exists());
}

#[test]
fn a_foreground_job_whose_lease_ran_out_drops_its_input() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let tree = submit(&mut coordinator, "job-1");
    age_archive(&tree);
    coordinator.cancel_expired(1).unwrap();
    assert!(present(&tree), "the lease has not run out");
    coordinator
        .cancel_expired(coordinator.state.jobs["job-1"].lease_until + 1)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
    assert!(!tree.exists());
}

// r[verify storage.input-independent-reads]
#[test]
fn an_ended_jobs_page_log_and_history_read_without_its_input() {
    let fixture = Fixture::with_state(|coordinator| {
        let tree = coordinator.state.jobs["job-1"].tree.clone();
        age_archive(&tree);
        coordinator.state.ledger.admit_all();
        let attempt = cleaned_attempt("job-1", wrq_runner::Outcome::Passed);
        coordinator.observed("job-1", Ok(attempt), true).unwrap();
        assert!(!tree.exists());
    });
    let mut kept = crate::pool_service_tests::ended_attempt();
    kept.id = "job-1".into();
    wrq_runner::save_attempt_with_logs_to_db(
        &fixture.root.path().join("attempts"),
        &kept,
        &[wrq_runner::LogLine {
            sequence: 1,
            stream: wrq_runner::Stream::Stdout,
            text: "kept".into(),
            newline: true,
            timestamp_ms: 1000,
            service: "job".into(),
        }],
    )
    .unwrap();
    let (status, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!((status, job["state"].as_str()), (200, Some("ended")));
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?from=0").0, 200);
    assert_eq!(fixture.get("/api/v1/history").0, 200);
    assert_eq!(fixture.get("/api/v1/history").1["total"], 1);
}

#[test]
fn a_removal_that_fails_is_left_to_the_next_pass() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let archives = root.path().join("archives");
    std::fs::write(&archives, "not a directory").unwrap();
    coordinator.drop_ended_inputs();
    assert!(archives.is_file(), "the failure is logged, nothing else");
    std::fs::remove_file(&archives).unwrap();
    std::fs::create_dir_all(archives.join("stale")).unwrap();
    age_archive(&archives.join("stale"));
    coordinator.retain_archives().unwrap();
    assert!(!archives.join("stale").exists());
}
