//! A stop marks running jobs and saves the ledger within its budget, and a killed service leaves
//! state that the next start opens, and the jobs that were queued run in order once the running
//! ones are settled after a host restart. None of these needs Docker.
use crate::{drain::Calls, Manager, SqliteStore, Store};
use anyhow::Result;
use std::{cell::RefCell, fs, time::Duration};
use wrq_runner::{Attempt, Outcome, Phase};

/// A coordinator whose `job-1` is running, saved.
fn running(root: &std::path::Path) -> Manager<SqliteStore> {
    let mut coordinator = crate::fixtures::basic(root).unwrap();
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    coordinator.store.save(&coordinator.state).unwrap();
    coordinator
}

fn ended(id: &str) -> Attempt {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.cleaned = true;
    attempt
}

fn settle(coordinator: &mut Manager<SqliteStore>, id: &str, result: Result<Attempt>) -> Result<()> {
    coordinator.observed(id, result, false)
}

#[test]
fn unchanged_drain_does_not_save() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    coordinator.store.line(None);
    crate::drain::drain(
        &mut coordinator,
        Calls::new(),
        Duration::ZERO,
        |_| Ok(()),
        settle,
    )
    .unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

#[test]
fn drain_saves_pending_observations() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.usage.peak_memory = 123;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    coordinator.store.line(None);
    crate::drain::drain(
        &mut coordinator,
        Calls::new(),
        Duration::ZERO,
        |_| Ok(()),
        settle,
    )
    .unwrap();
    assert!(coordinator.store.line(None).contains("by=drain:1"));
    let saved = SqliteStore::open(&root.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(
        saved.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .usage
            .peak_memory,
        123
    );
}

#[test]
fn idle_brake_time_is_saved_on_clean_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\nhold_pressure_pct=90\nresume_pressure_pct=75\n").unwrap();
    let open = || {
        Manager::open(
            SqliteStore::open(&path).unwrap(),
            root.path().into(),
            config.clone(),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let loads = || [(0, [95.0, 45.0])].into();
    crate::service::observe_cpu_loads(&mut coordinator, loads(), 1000);
    crate::service::observe_cpu_loads(&mut coordinator, loads(), 2000);
    assert_eq!(coordinator.state.ledger.brake_totals(), (1000, 0));
    assert!(!coordinator.urgent_unsaved);
    assert!(SqliteStore::open(&path).unwrap().load().unwrap().is_none());
    crate::drain::drain(
        &mut coordinator,
        Calls::new(),
        Duration::ZERO,
        |_| Ok(()),
        settle,
    )
    .unwrap();
    drop(coordinator);
    let mut reopened = open();
    assert_eq!(reopened.state.ledger.brake_totals(), (1000, 0));
    crate::service::observe_cpu_loads(&mut reopened, loads(), 5000);
    crate::service::observe_cpu_loads(&mut reopened, loads(), 6000);
    assert_eq!(reopened.state.ledger.brake_totals(), (2000, 0));
}

#[test]
fn sigterm_marks_running_jobs_interrupted_and_exits_zero() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    let second = crate::fixtures::container_submission("job-2").unwrap();
    crate::fixtures::submit(&mut coordinator, second, 2000).unwrap();
    let marked = RefCell::new(Vec::new());
    // `drain` returning `Ok` is what lets `serve` return, so that the command exits 0.
    crate::drain::drain(
        &mut coordinator,
        Calls::new(),
        Duration::from_secs(10),
        |attempt| {
            marked.borrow_mut().push(attempt.to_owned());
            Ok(())
        },
        settle,
    )
    .unwrap();
    // Only the running job is marked; the queued one stays queued, and the jobs stay as they are.
    assert_eq!(
        marked.take(),
        [coordinator.state.jobs["job-1"].attempt_id()]
    );
    let reopened = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        coordinator.state.ledger.config().clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(reopened.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(reopened.state.jobs["job-2"].phase, Phase::Queued);
}

#[test]
fn a_mark_that_fails_does_not_stop_the_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    crate::drain::drain(
        &mut coordinator,
        Calls::new(),
        Duration::from_secs(1),
        |_| anyhow::bail!("no attempt state"),
        settle,
    )
    .unwrap();
}

#[test]
fn an_in_flight_call_is_settled_not_marked_and_one_past_the_budget_is_left_alone() {
    let mark = |attempt: &str| -> Result<()> { panic!("{attempt} was marked") };
    // A call that finishes inside the budget is settled with its own result.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    let mut calls = Calls::new();
    calls.insert(
        "job-1".into(),
        std::thread::spawn(|| {
            let mut attempt = ended("job-1");
            attempt.outcome = Some(Outcome::Passed);
            Ok(attempt)
        }),
    );
    crate::drain::drain(
        &mut coordinator,
        calls,
        Duration::from_secs(10),
        mark,
        settle,
    )
    .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
    // One still running at the end of the budget is neither settled nor marked on top, and the
    // drain does not wait for it.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    let mut calls = Calls::new();
    let (release, blocked) = std::sync::mpsc::channel();
    calls.insert(
        "job-1".into(),
        std::thread::spawn(move || {
            blocked.recv().unwrap();
            Ok(ended("job-1"))
        }),
    );
    let (done, completed) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::drain::drain(
            &mut coordinator,
            calls,
            Duration::from_millis(100),
            mark,
            settle,
        )
        .unwrap();
        done.send(coordinator.state.jobs["job-1"].phase).unwrap();
    });
    let result = completed.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    thread.join().unwrap();
    assert_eq!(result.unwrap(), Phase::Running);
}

#[test]
fn a_stale_lock_and_socket_do_not_block_the_next_start() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (lock, listener, path) = crate::service::claim(root.path()).unwrap();
    // A second service is still refused while the first is alive.
    crate::service::claim(root.path()).unwrap_err();
    // A killed service leaves its lock file and socket file behind; the kernel frees the lock.
    drop((lock, listener));
    assert!(path.exists());
    assert!(root.path().join("coordinator.lock").exists());
    let (_lock, _listener, again) = crate::service::claim(root.path()).unwrap();
    assert_eq!(again, path);
}

#[test]
fn the_ledger_opens_cleanly_after_a_kill() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = running(root.path());
    // The files of a process killed with its connection open: the database and its write-ahead
    // log, copied while the first connection is still open and without its shared-memory index.
    let killed = tempfile::tempdir_in("../../tmp").unwrap();
    for name in ["state.sqlite", "state.sqlite-wal"] {
        let from = root.path().join(name);
        if from.exists() {
            fs::copy(from, killed.path().join(name)).unwrap();
        }
    }
    let reopened = Manager::open(
        SqliteStore::open(&killed.path().join("state.sqlite")).unwrap(),
        killed.path().into(),
        coordinator.state.ledger.config().clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(reopened.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(reopened.state.ledger.running().len(), 1);
}

/// Two jobs ran (all the host's CPUs) and two wait; the host restarted, so the service opens the
/// saved ledger and settles the running ones as `interrupted by a host restart`.
// r[verify jobs.reboot-queue]
// r[verify jobs.interrupted-container]
#[test]
fn queued_jobs_still_run_in_order_after_a_host_restart() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = running(root.path());
    for (n, at) in [(2, 2000), (3, 3000), (4, 4000)] {
        let submission = crate::fixtures::container_submission(&format!("job-{n}")).unwrap();
        crate::fixtures::submit(&mut coordinator, submission, at).unwrap();
        for admission in coordinator.state.ledger.admit_all() {
            let job = coordinator.state.jobs.get_mut(&admission.id.to_string());
            job.unwrap().phase = Phase::Running;
        }
    }
    coordinator.store.save(&coordinator.state).unwrap();
    let mut reopened = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        coordinator.state.ledger.config().clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(reopened.state.ledger.running().len(), 2);
    assert_eq!(
        reopened.state.ledger.admit_all().len(),
        0,
        "no CPU is free yet"
    );
    let mut order = Vec::new();
    for lost in ["job-1", "job-2"] {
        let mut attempt = ended(lost);
        attempt.outcome = Some(Outcome::Error(wrq_runner::HOST_RESTART.into()));
        settle(&mut reopened, lost, Ok(attempt)).unwrap();
        assert_eq!(reopened.state.jobs[lost].phase, Phase::Ended);
        let admitted = reopened.state.ledger.admit_all();
        assert_eq!(admitted.len(), 1, "a freed slot admits one queued job");
        order.push(admitted[0].id.to_string());
    }
    assert_eq!(order, ["job-3", "job-4"]);
}
