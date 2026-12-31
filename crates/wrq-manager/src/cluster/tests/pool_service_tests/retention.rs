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
    let expired = attempts.join("expired/job-1");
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
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(expired).unwrap()).unwrap();
    assert_eq!(json["started_ms"], 1_234);
    assert_eq!(json["ended_ms"], 2_345);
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
        &coordinator,
        &id,
        Ok(crate::runner_transport::RunnerReply {
            attempt: Some(attempt),
            expired: true,
            ..Default::default()
        }),
    );
    assert!(root.path().join("attempts/expired").join(&id).is_file());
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
            observe_retention(&coordinator, id, reply);
        }
    }
    assert!(root.path().join("attempts/expired/retained-01").is_file());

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
        &coordinator,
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
        &coordinator,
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
