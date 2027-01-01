#[test]
fn runner_live_attempts_include_only_active_jobs_on_the_host() {
    use std::collections::BTreeSet;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let template = coordinator.state.jobs["job-1"].clone();
    coordinator.state.jobs.clear();
    for (id, phase, host) in [
        ("running", wrq_runner::Phase::Running, "0"),
        ("stopping", wrq_runner::Phase::Stopping, "0"),
        ("queued", wrq_runner::Phase::Queued, "0"),
        ("paused", wrq_runner::Phase::Paused, "0"),
        ("ended", wrq_runner::Phase::Ended, "0"),
        ("other", wrq_runner::Phase::Running, "1"),
    ] {
        let mut job = template.clone();
        job.id = id.into();
        job.host = Some(host.into());
        job.phase = phase;
        coordinator.state.jobs.insert(id.into(), job);
    }
    coordinator
        .state
        .jobs
        .get_mut("running")
        .unwrap()
        .attempt_number = 2;
    assert_eq!(
        crate::pool_service::runner_live_attempts(&coordinator, "0"),
        BTreeSet::from(["running-2".into(), "stopping".into()])
    );
    assert_eq!(
        crate::pool_service::runner_live_attempts(&coordinator, "1"),
        BTreeSet::from(["other".into()])
    );
}

#[test]
fn pool_cache_expiration_is_repeatable_and_preserves_logs_if_publication_fails() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut attempt = ended_attempt();
    attempt.started_ms = 1_234;
    attempt.ended_ms = Some(2_345);
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    let attempts = root.path().join("attempts");
    let expired = attempts.join("expired.sqlite");
    std::fs::create_dir_all(&expired).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap_err();
    assert!(
        wrq_runner::attempt_version_readonly(&attempts, "job-1").is_some(),
        "failed expiration must preserve the previous log snapshot"
    );
    std::fs::remove_dir(&expired).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap();
    crate::pool_service::cache(root.path(), &attempt, true).unwrap();
    assert!(wrq_runner::attempt_version_readonly(&attempts, "job-1").is_none());
    let runner = wrq_runner::Runner::open(attempts, wrq_runner::RunnerConfig::default()).unwrap();
    let saved = runner.recover_attempt("job-1").unwrap();
    assert_eq!((saved.started_ms, saved.ended_ms), (1_234, Some(2_345)));
    assert_eq!(saved.outcome, Some(wrq_runner::Outcome::Passed));
}

// r[verify storage.retention-refresh]
#[test]
fn pool_retention_refresh_cannot_undo_paused_job_cancellation_after_restart() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap();
    let mut coordinator = crate::Manager::open_pool(
        store,
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Paused;
    job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: job.attempt_id(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coordinator.store.save(&coordinator.state).unwrap();

    let checkpoint = coordinator.state.jobs[&id].checkpoint.clone();
    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some(id.clone());
    coordinator.handle(&cancel, 10).unwrap();
    coordinator.state.jobs.remove(&id).unwrap();
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    attempt.checkpoint = checkpoint;
    crate::pool_service::observe_retention(
        &mut coordinator,
        &id,
        Ok(crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            expired: true,
            ..Default::default()
        }),
    );
    assert!(wrq_runner::expired::contains(&root.path().join("attempts"), &id).unwrap());
    drop(coordinator);

    let reopened = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    assert_eq!(reopened.state.jobs[&id].phase, wrq_runner::Phase::Ended);
    assert_eq!(
        reopened.state.jobs[&id].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert!(reopened.state.jobs[&id].checkpoint.is_none());
}

struct HistoryPeer(tempfile::TempDir, wrq_runner::Runner);

impl crate::runner_transport::RunnerClient for HistoryPeer {
    fn call(
        &self,
        request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        if request.verb == "runner-info" {
            return Ok(crate::runner_transport::RunnerReply::default());
        }
        let reply = crate::runner_service_tests::placement_wire_call(
            self.0.path(),
            &self.1,
            &request.verb,
            serde_json::to_value(request)?,
        );
        anyhow::ensure!(reply["error"].is_null(), "{reply}");
        Ok(serde_json::from_value(reply)?)
    }
}

impl HistoryPeer {
    fn new() -> std::sync::Arc<Self> {
        let remote = tempfile::tempdir_in("../../tmp").unwrap();
        let attempts = remote.path().join("attempts");
        let runner = wrq_runner::Runner::open(
            attempts.clone(),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                ..Default::default()
            },
        )
        .unwrap();
        wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
        std::sync::Arc::new(Self(remote, runner))
    }

    fn cycle(
        self: &std::sync::Arc<Self>,
        coordinator: &mut crate::Manager<crate::SqliteStore>,
    ) -> bool {
        use crate::{
            pool_service::{refresh, settle_task, Tasks},
            runner_transport::{RunnerClient, Runners},
        };
        let remote: std::sync::Arc<dyn RunnerClient> = self.clone();
        let remotes = Runners::from([("0".into(), remote)]);
        let mut tasks = Tasks::new();
        refresh(coordinator, &remotes, &mut tasks).unwrap();
        let recovered = tasks.contains_key("~job-1");
        for (key, task) in tasks {
            let reply = task.join().unwrap().unwrap();
            if !key.starts_with('@') {
                settle_task(coordinator, &key, Ok(reply), 1).unwrap();
            }
        }
        recovered
    }
}

fn cached_history(
    root: &std::path::Path,
    attempt: &wrq_runner::Attempt,
) -> crate::Manager<crate::SqliteStore> {
    use crate::Store as _;
    let mut coordinator = crate::fixtures::basic(root).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = attempt.phase;
    job.attempt = Some(attempt.into());
    coordinator.store.save(&coordinator.state).unwrap();
    crate::pool_service::cache(root, attempt, false).unwrap();
    coordinator
}

// r[verify storage.retention-refresh]
#[test]
fn idle_retention_retries_late_local_history_and_changed_runner_versions() {
    use crate::{pool_service::settle_task, runner_transport::RunnerReply};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let peer = HistoryPeer::new();
    let mut attempt = ended_attempt();
    attempt.cleaned = true;
    peer.1.save_attempt(&attempt).unwrap();
    let mut coordinator = cached_history(root.path(), &attempt);
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    wrq_runner::delete_attempt_from_db(&root.path().join("attempts"), "job-1").unwrap();
    assert!(!peer.cycle(&mut coordinator));
    assert!(!peer.cycle(&mut coordinator));
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    assert!(
        peer.cycle(&mut coordinator),
        "late local snapshot was missed"
    );
    assert!(!peer.cycle(&mut coordinator));
    assert!(!peer.cycle(&mut coordinator));

    let changed = RunnerReply {
        coverage: coordinator.coverage.get("0").cloned(),
        changed_attempts: vec!["job-1".into()],
        ..Default::default()
    };
    settle_task(&mut coordinator, "$0", Ok(changed), 2).unwrap();
    assert!(
        peer.cycle(&mut coordinator),
        "stale version suppressed recovery"
    );
}

#[test]
fn idle_retention_protects_changes_during_delivery_and_prunes_late_versions() {
    use crate::{
        pool_service::{refresh, Tasks},
        runner_transport::{AttemptVersion, Runners},
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = cached_history(root.path(), &ended_attempt());
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    coordinator
        .model_runners
        .insert("0".into(), (Some("runner".into()), true));
    coordinator.coverage.insert(
        "0".into(),
        wrq_runner::Coverage {
            instance: "runner".into(),
            number: 7,
        },
    );
    let version = AttemptVersion {
        instance: "runner".into(),
        stamp: None,
    };
    coordinator
        .cached_attempts
        .entry("0".into())
        .or_default()
        .insert("job-1".into(), version.clone());
    let remotes = Runners::from([("0".into(), HistoryPeer::new() as _)]);
    let mut tasks = Tasks::new();
    let finish = |tasks: &mut Tasks| {
        for task in std::mem::take(tasks).into_values() {
            task.join().unwrap().unwrap();
        }
    };
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(tasks.contains_key("$0"));
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Paused;
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: job.attempt_id(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    finish(&mut tasks);
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(
        tasks.contains_key("$0"),
        "old in-flight request covered a new checkpoint"
    );
    let snapshot = &coordinator.last_retention["0"].1;
    assert!(snapshot.checkpoint_refs.contains("job-1"));
    assert!(!snapshot.retired_attempts.contains("job-1"));
    finish(&mut tasks);
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("$0"));
    finish(&mut tasks);

    // A reply arriving after eviction must not put an obsolete attempt back on the wire.
    coordinator
        .cached_attempts
        .get_mut("0")
        .unwrap()
        .insert("evicted".into(), version);
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!coordinator.cached_attempts["0"].contains_key("evicted"));
    assert!(!tasks.contains_key("$0"));
    finish(&mut tasks);
}

// r[verify storage.retention-refresh]
#[test]
fn unchanged_completed_history_skips_recovery_until_the_runner_snapshot_changes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let peer = HistoryPeer::new();
    let mut attempt = ended_attempt();
    attempt.cleaned = true;
    let mut coordinator = cached_history(root.path(), &attempt);
    peer.1.save_attempt(&attempt).unwrap();
    let mut cycle = || peer.cycle(&mut coordinator);
    assert!(cycle());
    assert!(!cycle(), "unchanged history fetched twice");
    let attempts = root.path().join("attempts");
    let before = wrq_runner::attempt_version_readonly(&attempts, "job-1");
    assert!(!cycle());
    assert_eq!(
        wrq_runner::attempt_version_readonly(&attempts, "job-1"),
        before
    );

    let remote_attempts = peer.0.path().join("attempts");
    attempt.diagnostics.push("final diagnostic".into());
    peer.1.save_attempt(&attempt).unwrap();
    assert!(!cycle());
    assert!(cycle(), "changed runner record was not recovered");
    let saved = wrq_runner::read_attempt_readonly(&attempts, "job-1")
        .unwrap()
        .unwrap();
    assert_eq!(saved.diagnostics, attempt.diagnostics);
    assert!(!cycle());

    // A crash can leave the row behind after the expiration marker was published.
    wrq_runner::expired::save(&remote_attempts, &attempt).unwrap();
    assert!(!cycle());
    assert!(cycle());
    assert!(wrq_runner::expired::contains(&attempts, "job-1").unwrap());
    assert!(wrq_runner::attempt_version_readonly(&attempts, "job-1").is_none());
    assert!(!cycle());
}

// r[verify storage.retention-refresh]
#[test]
fn missing_history_keeps_cached_logs_and_detects_a_return_with_the_same_stamp() {
    use wrq_runner::AttemptStore as _;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let peer = HistoryPeer::new();
    let attempts = root.path().join("attempts");
    let remote = peer.0.path().join("attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&remote).unwrap();
    let snapshot = |text: &str| {
        let mut value = serde_json::to_value(ended_attempt()).unwrap();
        value["cleaned"] = true.into();
        value["log"] = serde_json::json!([{
            "sequence": 1, "newline": true, "timestamp": "1970-01-01T00:00:01.000Z",
            "stream": "Stdout", "service": "job", "text": text
        }]);
        serde_json::from_value(value).unwrap()
    };
    let mut coordinator = cached_history(root.path(), &snapshot("cached output"));
    let mut cycle = || peer.cycle(&mut coordinator);
    let local = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let saved = || local.load_attempt_with_logs("job-1").unwrap().unwrap();
    assert!(cycle(), "cold cache needs one lookup");
    assert!(!cycle());
    assert_eq!(saved().log_lines()[0].text, "cached output");

    db.save_attempt_with_logs(&snapshot("first return"), 123)
        .unwrap();
    assert!(!cycle(), "presence is checked in the retain batch");
    assert!(cycle());
    assert_eq!(saved().log_lines()[0].text, "first return");
    let stamp = wrq_runner::attempt_version_readonly(&remote, "job-1").unwrap();
    wrq_runner::delete_attempt_from_db(&remote, "job-1").unwrap();
    assert!(!cycle());
    assert!(cycle(), "loss of a warm row invalidates its old version");
    assert!(!cycle());
    assert!(!cycle());
    assert_eq!(saved().log_lines()[0].text, "first return");
    assert!(!wrq_runner::expired::contains(&attempts, "job-1").unwrap());

    db.save_attempt_with_logs(&snapshot("restored output"), 123)
        .unwrap();
    assert_eq!(
        wrq_runner::attempt_version_readonly(&remote, "job-1"),
        Some(stamp)
    );
    assert!(!cycle());
    assert!(cycle());
    assert_eq!(saved().log_lines()[0].text, "restored output");
    assert!(!cycle());
}

// r[verify storage.retention-refresh]
#[test]
fn missing_paused_history_rechecks_a_replacement_runner_and_published_expiry() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut attempt = ended_attempt();
    attempt.phase = wrq_runner::Phase::Paused;
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    attempt.cleaned = true;
    let mut coordinator = cached_history(root.path(), &attempt);
    let first = HistoryPeer::new();
    assert!(first.cycle(&mut coordinator));
    assert!(!first.cycle(&mut coordinator));
    let replacement = HistoryPeer::new();
    assert!(!replacement.cycle(&mut coordinator));
    assert!(replacement.cycle(&mut coordinator));
    assert!(!replacement.cycle(&mut coordinator));
    wrq_runner::expired::save(&replacement.0.path().join("attempts"), &attempt).unwrap();
    assert!(!replacement.cycle(&mut coordinator));
    assert!(replacement.cycle(&mut coordinator));
    let attempts = root.path().join("attempts");
    assert!(wrq_runner::expired::contains(&attempts, "job-1").unwrap());
    assert!(wrq_runner::attempt_version_readonly(&attempts, "job-1").is_none());
    assert_eq!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Paused
    );
    assert!(!replacement.cycle(&mut coordinator));
}

// r[verify storage.retention-refresh]
#[test]
fn missing_settled_history_needs_no_proof_from_the_old_placement_owner() {
    use crate::Store as _;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let peer = HistoryPeer::new();
    let mut attempt = ended_attempt();
    attempt.cleaned = true;
    let mut coordinator = cached_history(root.path(), &attempt);
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.placement_lease = Some(crate::pool_placement_lease::Issued::new(
        "old".into(),
        wrq_core::PlacementLeasePolicy::default(),
        0,
    ));
    coordinator.store.save(&coordinator.state).unwrap();
    assert!(peer.cycle(&mut coordinator));
    assert!(!peer.cycle(&mut coordinator));
    assert!(coordinator.state.jobs["job-1"].placement_lease.is_some());

    // An absence hint from the replacement does not authorize its snapshots.
    attempt.diagnostics.push("wrong owner".into());
    peer.1.save_attempt(&attempt).unwrap();
    assert!(!peer.cycle(&mut coordinator));
    assert!(peer.cycle(&mut coordinator));
    wrq_runner::expired::save(&peer.0.path().join("attempts"), &attempt).unwrap();
    assert!(peer.cycle(&mut coordinator));
    let attempts = root.path().join("attempts");
    let local = wrq_runner::read_attempt_readonly(&attempts, "job-1")
        .unwrap()
        .unwrap();
    assert_eq!(local.diagnostics, Vec::<String>::new());
    assert!(!wrq_runner::expired::contains(&attempts, "job-1").unwrap());
}

// r[verify storage.retention-refresh]
#[test]
fn history_retries_unreadable_storage_and_refreshes_unclean_snapshots() {
    use crate::{
        pool_service::{observe_retention, retention_targets},
        runner_transport::{RunnerClient as _, RunnerRequest},
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let peer = HistoryPeer::new();
    let mut attempt = ended_attempt();
    let mut coordinator = cached_history(root.path(), &attempt);
    attempt.diagnostics.push("cleanup pending".into());
    peer.1.save_attempt(&attempt).unwrap();
    let db = rusqlite::Connection::open(peer.0.path().join("attempts/attempts.sqlite")).unwrap();
    db.execute("UPDATE attempts SET updated_ms = 'bad stamp'", [])
        .unwrap();
    let mut request = RunnerRequest::new("runner-recover", "job-1");
    request.retention_refresh = true;
    let result = peer.call(&request);
    assert!(result.is_err());
    observe_retention(&mut coordinator, "job-1", result);
    assert_eq!(retention_targets(&coordinator), ["job-1"]);
    db.execute("UPDATE attempts SET updated_ms = 42", [])
        .unwrap();
    assert!(peer.cycle(&mut coordinator));
    let local = wrq_runner::read_attempt_readonly(&root.path().join("attempts"), "job-1")
        .unwrap()
        .unwrap();
    assert_eq!(local.diagnostics, attempt.diagnostics);
    assert!(peer.cycle(&mut coordinator), "cleanup is still pending");
    attempt.cleaned = true;
    peer.1.save_attempt(&attempt).unwrap();
    assert!(peer.cycle(&mut coordinator));
    assert!(!peer.cycle(&mut coordinator));
}

// r[verify storage.retention-refresh]
#[test]
fn stale_missing_history_replies_do_not_hide_the_current_attempt() {
    use crate::{
        pool_service::{observe_retention, retention_targets},
        runner_transport::RunnerReply,
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = cached_history(root.path(), &ended_attempt());
    let missing = |id: &str, host: &str| {
        Ok(RunnerReply {
            host: Some(host.into()),
            instance: Some("runner".into()),
            missing_attempt: Some(id.into()),
            ..Default::default()
        })
    };
    observe_retention(&mut coordinator, "job-1", missing("other", "0"));
    observe_retention(&mut coordinator, "job-1", missing("job-1", "other"));
    assert_eq!(retention_targets(&coordinator), ["job-1"]);
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host_lost_cpu_hold = true;
    observe_retention(&mut coordinator, "job-1", missing("job-1", "0"));
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .host_lost_cpu_hold = false;
    assert_eq!(retention_targets(&coordinator), ["job-1"]);
    coordinator.state.jobs.remove("job-1").unwrap();
    observe_retention(&mut coordinator, "job-1", missing("job-1", "0"));
    assert!(coordinator.cached_attempts.is_empty());
}

#[test]
fn pool_retention_refresh_bounds_keyed_reads_and_skips_a_corrupt_row() {
    use crate::{
        pool_service::{observe_retention, refresh, Tasks},
        runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
        Store as _,
    };
    use std::sync::Arc;

    struct Expiring;
    impl RunnerClient for Expiring {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            let mut reply = RunnerReply::default();
            if request.verb == "runner-recover" {
                let mut attempt = crate::pool_service_tests::ended_attempt();
                attempt.id.clone_from(&request.id);
                reply.attempt = Some(attempt);
                reply.expired = true;
            }
            Ok(reply)
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut template = coordinator.state.jobs.remove("job-1").unwrap();
    template.host = Some("0".into());
    template.phase = wrq_runner::Phase::Ended;
    let mut attempt = ended_attempt();
    template.attempt = Some((&attempt).into());
    for n in 0..34 {
        let id = format!("retained-{n:02}");
        let mut job = template.clone();
        job.id.clone_from(&id);
        attempt.id.clone_from(&id);
        crate::pool_service::cache(root.path(), &attempt, false).unwrap();
        coordinator.state.jobs.insert(id, job);
    }
    coordinator.store.save(&coordinator.state).unwrap();
    let db = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    db.execute(
        "UPDATE ledger_job SET value__phase='invalid' WHERE record_id='retained-00'",
        [],
    )
    .unwrap();

    let remotes = Runners::from([("0".into(), Arc::new(Expiring) as Arc<dyn RunnerClient>)]);
    let mut tasks = Tasks::new();
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("~retained-00"));
    assert!(tasks.contains_key("~retained-01"));
    assert!(!tasks.contains_key("~retained-33"));
    assert_eq!(tasks.keys().filter(|id| id.starts_with('~')).count(), 31);
    // While the first batch is outstanding, only its one free slot can be used.
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(tasks.contains_key("~retained-32"));
    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(!tasks.contains_key("~retained-33"));
    for (id, task) in std::mem::take(&mut tasks) {
        let reply = task.join().unwrap();
        if let Some(id) = id.strip_prefix('~') {
            observe_retention(&mut coordinator, id, reply);
        }
    }
    assert!(wrq_runner::expired::contains(&root.path().join("attempts"), "retained-01").unwrap());

    refresh(&mut coordinator, &remotes, &mut tasks).unwrap();
    assert!(tasks.contains_key("~retained-33"));
    for task in tasks.into_values() {
        task.join().unwrap().unwrap();
    }
}

// r[verify storage.retention-refresh]
#[test]
fn pool_retention_refresh_schedules_paused_log_snapshots() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    let checkpoint = wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    };
    attempt.checkpoint = Some(checkpoint.clone());
    crate::pool_service::cache(root.path(), &attempt, false).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Paused;
    job.outcome = attempt.outcome.clone();
    job.checkpoint = Some(checkpoint.clone());
    job.attempt = Some((&attempt).into());

    assert_eq!(
        crate::pool_service::retention_targets(&coordinator),
        ["job-1"]
    );
    crate::pool_service::observe_retention(
        &mut coordinator,
        "job-1",
        Err(anyhow::anyhow!("runner unavailable")),
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    assert_eq!(
        crate::pool_service::retention_targets(&coordinator),
        Vec::<String>::new()
    );
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Paused;
    crate::pool_service::observe_retention(
        &mut coordinator,
        "job-1",
        Ok(crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            expired: true,
            ..Default::default()
        }),
    );
    assert_eq!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Paused
    );
    assert_eq!(coordinator.state.jobs["job-1"].checkpoint, Some(checkpoint));
}

// r[verify storage.checkpoint-references]
#[test]
fn pool_checkpoint_references_retire_after_resume_success_and_cancel() {
    for cancel in [false, true] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap();
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::manager_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.host = Some("0".into());
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: job.attempt_id(),
            recovery: wrq_runner::Recovery {
                cpus: 1,
                fingerprint: None,
            },
        });
        assert_eq!(
            crate::pool_service::runner_checkpoint_refs(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone()])
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::new()
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "other"),
            std::collections::BTreeSet::new()
        );
        {
            let job = coordinator.state.jobs.get_mut(&id).unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.checkpoint = None;
        }
        assert_eq!(
            crate::pool_service::runner_checkpoint_refs(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone()]),
            "unobserved running attempts remain protected"
        );
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::new()
        );
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: id.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 1,
                fingerprint: None,
            },
        });

        if cancel {
            coordinator.cancel(&id, 1).unwrap();
        } else {
            let mut attempt = crate::pool_service_tests::ended_attempt();
            attempt.id.clone_from(&id);
            attempt.host = "0".into();
            attempt.outcome = Some(wrq_runner::Outcome::Passed);
            attempt.cleaned = true;
            coordinator.observed(&id, Ok(attempt), false).unwrap();
        }
        assert!(crate::pool_service::runner_checkpoint_refs(&coordinator, "0").is_empty());
        coordinator.state.jobs.get_mut(&id).unwrap().attempt_number = 1;
        assert_eq!(
            crate::pool_service::retired_attempts(&coordinator, "0"),
            std::collections::BTreeSet::from([id.clone(), format!("{id}-1")])
        );
    }
}
