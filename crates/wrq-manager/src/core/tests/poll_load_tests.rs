//! What the runner costs while it polls: the state is saved when something that matters
//! changed and not once per poll, `ls` and `status` leave it alone, page reads share one copy of
//! it, and a running job is polled about once a second.
use crate::{level_facts_tests::attempt_after, Manager, Request, SqliteStore, Store};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use wrq_runner::Phase;

/// The attempt of `job-1` as a poll reports it, using `cpu_millis` of CPU so far.
fn polled(phase: Phase, cpu_millis: u64) -> wrq_runner::Attempt {
    let mut attempt = attempt_after("job-1", 0, &[]);
    attempt.phase = phase;
    attempt.usage.cpu_millis = cpu_millis;
    attempt.cleaned = phase == Phase::Ended;
    attempt
}

/// The CPU time of `job-1` in the state the store holds, read by a connection of its own.
fn saved_cpu(root: &std::path::Path) -> Option<u64> {
    let saved = SqliteStore::open(&root.join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()?;
    Some(saved.jobs["job-1"].attempt.as_ref()?.usage.cpu_millis)
}

#[test]
fn sixty_seconds_of_running_polls_save_only_on_the_timer() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let tla = crate::manager_tests::tla_submission();
    let id = tla.id.clone();
    request.submission = Some(tla);
    coordinator.handle(&request, 0).unwrap();
    let facts = [crate::level_facts_tests::record("level", 1)];
    let model = attempt_after(&id, 0, &facts);
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 0)), false)
        .unwrap();
    coordinator.observed(&id, Ok(model.clone()), false).unwrap();
    let start = coordinator.saved_ms.as_millis();
    coordinator.store.line(None);
    let mut saves = 0;
    for second in 1..=60 {
        let mut container = polled(Phase::Running, 0);
        container.usage.peak_memory = 100;
        coordinator.observed("job-1", Ok(container), false).unwrap();
        coordinator.observed(&id, Ok(model.clone()), false).unwrap();
        assert!(
            coordinator.store.line(None).starts_with("saves=0 "),
            "observation saved immediately"
        );
        coordinator
            .save_when_due(false, start + second * 1000)
            .unwrap();
        let line = coordinator.store.line(None);
        let count: u32 = line
            .split_whitespace()
            .next()
            .unwrap()
            .strip_prefix("saves=")
            .unwrap()
            .parse()
            .unwrap();
        if count > 0 {
            assert_eq!(second, 60);
            assert!(coordinator.store.last_save_bytes() < 1_000_000);
        }
        saves += count;
    }
    assert!(saves <= 1);
    assert_eq!(coordinator.store.levels(&id).unwrap().len(), 1);
}

#[test]
fn a_progress_only_change_is_saved_at_most_once_a_minute() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    let saved = coordinator.saved_ms.as_millis();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 700)), false)
        .unwrap();
    coordinator.save_when_due(false, saved + 59_999).unwrap();
    assert_eq!(saved_cpu(root.path()), Some(100));
    coordinator.save_when_due(false, saved + 60_000).unwrap();
    assert_eq!(saved_cpu(root.path()), Some(700));
}

#[test]
fn a_state_transition_is_saved_immediately() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 700)), false)
        .unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Ended, 1200)), false)
        .unwrap();
    assert_eq!(saved_cpu(root.path()), Some(1200));
}

#[test]
fn a_crash_after_progress_only_changes_recovers_the_last_saved_state() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    let saved = coordinator.saved_ms.as_millis();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 700)), false)
        .unwrap();
    coordinator.save_when_due(false, saved + 30_000).unwrap();
    drop(coordinator);
    let recovered = SqliteStore::open(&root.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(recovered.jobs["job-1"].phase, Phase::Running);
    assert_eq!(
        recovered.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .usage
            .cpu_millis,
        100
    );
}

#[test]
fn twenty_progress_changes_write_at_most_five_saves() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    // The initial phase transition uses wall time; all subsequent saves use this clock.
    coordinator.saved_ms = wrq_core::UnixMillis::default();
    let before = coordinator.store.total_saves();
    for n in 1..=20 {
        coordinator
            .observed("job-1", Ok(polled(Phase::Running, 100 + n)), false)
            .unwrap();
        coordinator.save_when_due(false, n * 15_000).unwrap();
    }
    assert_eq!(coordinator.store.total_saves() - before, 5);
    assert_eq!(saved_cpu(root.path()), Some(120));
}

#[test]
fn repeated_ended_observations_do_not_save_immediately() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let ended = polled(Phase::Ended, 100);
    coordinator
        .observed("job-1", Ok(ended.clone()), false)
        .unwrap();
    coordinator.store.line(None);
    coordinator.observed("job-1", Ok(ended), false).unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

#[test]
fn a_poll_that_moves_only_usage_waits_for_the_next_save_and_a_phase_change_does_not() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    // The first poll moves the job from queued to running: saved at once.
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    assert_eq!(saved_cpu(root.path()), Some(100));
    // More usage alone is kept in memory …
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 700)), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .usage
            .cpu_millis,
        700
    );
    assert_eq!(saved_cpu(root.path()), Some(100));
    // … until the pause has passed, when the loop saves it, and not before.
    let (saved, pause) = (
        coordinator.saved_ms.as_millis(),
        u64::try_from(crate::manager::SAVE_POLLS_EVERY.as_millis()).unwrap(),
    );
    coordinator.save_when_due(false, saved + pause - 1).unwrap();
    assert_eq!(saved_cpu(root.path()), Some(100));
    coordinator.save_when_due(false, saved + pause).unwrap();
    assert_eq!(saved_cpu(root.path()), Some(700));
    // Nothing waits now, so a later pass writes nothing: the file keeps this figure although the
    // memory moved without a flag.
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .usage
        .cpu_millis = 900;
    coordinator
        .save_when_due(false, saved + 10 * pause)
        .unwrap();
    assert_eq!(saved_cpu(root.path()), Some(700));
    // The end of a job is saved at once, with the usage it ended with.
    coordinator
        .observed("job-1", Ok(polled(Phase::Ended, 1200)), false)
        .unwrap();
    assert_eq!(saved_cpu(root.path()), Some(1200));
}

#[test]
fn ls_and_status_do_not_save_the_state_and_other_requests_do() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(polled(Phase::Running, 100)), false)
        .unwrap();
    let mark = |coordinator: &mut Manager<SqliteStore>| {
        coordinator.state.jobs.get_mut("job-1").unwrap().fault = Some("marked".into());
    };
    let marked = || {
        SqliteStore::open(&root.path().join("state.sqlite"))
            .unwrap()
            .load()
            .unwrap()
            .unwrap()
            .jobs["job-1"]
            .fault
            .is_some()
    };
    coordinator.store.line(None);
    for verb in ["ls", "status", "wait", "version", "capabilities"] {
        mark(&mut coordinator);
        let mut request = Request::new(verb);
        request.id = Some("job-1".into());
        coordinator.handle(&request, 5).unwrap();
        assert!(!marked(), "{verb} saved the state");
        assert_eq!(
            coordinator.store.line(None),
            "saves=0 bytes=na state_row_bytes=0 by=none"
        );
    }
    crate::manager::TEST_CLONES.set(0);
    coordinator
        .handle(&Request::new("queue-release"), 5)
        .unwrap();
    assert_eq!(crate::manager::TEST_CLONES.get(), 0);
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
    mark(&mut coordinator);
    let revision = coordinator.revision;
    coordinator.handle(&Request::new("queue-hold"), 6).unwrap();
    assert!(marked(), "a request that changes the queue saves it");
    assert!(coordinator
        .store
        .line(None)
        .starts_with("saves=1 bytes=na state_row_bytes="));
    assert!(coordinator.revision > revision);
}

#[test]
fn page_reads_share_one_copy_of_the_state_for_a_second_until_the_revision_moves() {
    let mut snapshot = crate::http::Snapshot::default();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut clones = 0;
    let mut read = |snapshot: &mut crate::http::Snapshot, now, revision| {
        snapshot
            .get(now, revision, || {
                clones += 1;
                Ok(coordinator.state.clone())
            })
            .unwrap()
    };
    let now = wrq_runner::clock::std_instant();
    let first = read(&mut snapshot, now, 1);
    let again = read(&mut snapshot, now + Duration::from_millis(999), 1);
    assert!(Arc::ptr_eq(&first, &again));
    let later = read(&mut snapshot, now + Duration::from_secs(1), 1);
    assert!(
        !Arc::ptr_eq(&first, &later),
        "a copy older than a second is replaced"
    );
    let after_change = read(&mut snapshot, now + Duration::from_millis(1001), 2);
    assert!(
        !Arc::ptr_eq(&later, &after_change),
        "a moved revision gets a new copy at once"
    );
    assert_eq!(clones, 3);
}

/// Each shared poll round lists once and inspects each of the two containers once.
#[test]
fn running_jobs_are_polled_together_about_once_a_second() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config.clone(),
        120_000,
    )
    .unwrap();
    for id in ["job-1", "job-2"] {
        let mut request = Request::new("submit");
        let mut submission = crate::manager_tests::submission();
        submission.id = id.into();
        submission.lease = None;
        submission.job_file = submission
            .job_file
            .replace("timeout='5s'", "timeout='300s'");
        submission
            .job_file
            .push_str("\ncommand=['sh','-c','echo started; sleep 300']\n");
        request.submission = Some(submission);
        coordinator.handle(&request, 0).unwrap();
        std::fs::write(
            coordinator.state.jobs[id].tree.join("compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n",
        )
        .unwrap();
    }
    let jobs: Vec<_> = coordinator.state.jobs.values().cloned().collect();
    drop(coordinator);
    let runner_config = wrq_runner::RunnerConfig {
        host: format!("poll-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let inspections = |docker: &wrq_runner::MockEngine| {
        docker
            .calls()
            .iter()
            .filter(|call| call.starts_with("inspect"))
            .count()
    };
    let counted = std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                runner_config.clone(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
            )
        });
        crate::service_tests::wait_recovered(&root);
        let started = Instant::now();
        // Running can be visible before the startup inspections finish. Log
        // capture follows the shared inspection, so wait for both containers.
        while !job_runs(&root) || !both_logs_read(&docker) {
            if started.elapsed() >= Duration::from_secs(5) {
                stop.store(true, Ordering::Relaxed);
                panic!("both jobs did not reach log capture");
            }
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        let before = inspections(&docker);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2500));
        let counted = inspections(&docker) - before;
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        counted
    });
    // One to three shared rounds, each inspecting two containers.
    assert!((2..=6).contains(&counted), "{counted} inspections in 2.5 s");
    let runner = wrq_runner::Runner::new(root.join("attempts"), runner_config).unwrap();
    for job in jobs {
        runner.cancel(&job.attempt_id()).unwrap();
    }
}

fn both_logs_read(docker: &wrq_runner::MockEngine) -> bool {
    let calls = docker.calls();
    let mut ids = calls
        .iter()
        .filter_map(|call| call.strip_prefix("logs ")?.split_whitespace().next());
    ids.next().is_some_and(|first| ids.any(|id| id != first))
}

fn job_runs(root: &std::path::Path) -> bool {
    let input = format!("{}\n", serde_json::to_string(&Request::new("ls")).unwrap());
    let mut output = Vec::new();
    crate::proxy(root, "ls", std::io::Cursor::new(input), &mut output).unwrap();
    let jobs = serde_json::from_slice::<crate::Response>(&output)
        .unwrap()
        .jobs;
    jobs.len() == 2 && jobs.iter().all(|job| job.phase == Phase::Running)
}
