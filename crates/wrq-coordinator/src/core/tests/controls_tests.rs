use crate::{
    coordinator_tests::{submission, tla_submission},
    Coordinator, Request, SqliteStore,
};
use wrq_core::{JobId, JobKind, JobRequest};
use wrq_runner::Phase;

fn open(dir: &std::path::Path) -> Coordinator<SqliteStore> {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    Coordinator::open(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        config,
        120_000,
    )
    .unwrap()
}

fn control(verb: &str, id: &str) -> Request {
    let mut request = Request::new(verb);
    request.id = Some(id.into());
    request
}

/// A queued model job, and its id.
fn queued(coordinator: &mut Coordinator<SqliteStore>) -> String {
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    id
}

/// What the service does at admission.
fn run(coordinator: &mut Coordinator<SqliteStore>, id: &str) {
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Running;
}

#[test]
fn unchanged_control_decisions_do_not_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    let check = |coordinator: &mut Coordinator<SqliteStore>, request: &Request, now| {
        coordinator.store.line(None);
        let reply = coordinator.handle(request, now);
        if request.verb == "resume" {
            assert!(reply.is_err());
        } else {
            reply.unwrap();
        }
        assert_eq!(
            coordinator.store.line(None),
            "saves=0 bytes=na state_json_bytes=0 by=none",
            "{}",
            request.verb
        );
    };
    let hold = control("hold", &id);
    coordinator.handle(&hold, 1).unwrap();
    check(&mut coordinator, &hold, 2);
    let release = control("release", &id);
    coordinator.handle(&release, 3).unwrap();
    check(&mut coordinator, &release, 4);
    let mut priority = control("priority", &id);
    priority.priority = Some(42);
    coordinator.handle(&priority, 5).unwrap();
    check(&mut coordinator, &priority, 6);
    let queue_hold = Request::new("queue-hold");
    coordinator.handle(&queue_hold, 7).unwrap();
    check(&mut coordinator, &queue_hold, 8);
    let queue_release = Request::new("queue-release");
    coordinator.handle(&queue_release, 9).unwrap();
    check(&mut coordinator, &queue_release, 10);
    run(&mut coordinator, &id);
    let pause = control("pause", &id);
    coordinator.handle(&pause, 11).unwrap();
    check(&mut coordinator, &pause, 12);
    check(&mut coordinator, &control("resume", &id), 13);
    let freeze = control("freeze", &id);
    coordinator.handle(&freeze, 14).unwrap();
    check(&mut coordinator, &freeze, 15);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    coordinator.state.jobs.get_mut(&id).unwrap().held = None;
    check(&mut coordinator, &control("cancel", &id), 16);
}

#[test]
fn client_cancel_and_priority_contract_matches_exec() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    coordinator.handle(&submit, 0).unwrap();

    let mut priority = control("priority", "job-1");
    priority.priority = Some(7);
    let cancel = control("cancel", "job-1");
    for request in [priority, cancel] {
        let json = serde_json::to_value(&request).unwrap();
        if request.verb == "priority" {
            serde_json::from_value::<wrq_api::types::ClientCancelRequest>(json.clone())
                .unwrap_err();
        } else {
            serde_json::from_value::<wrq_api::types::ClientPriorityRequest>(json.clone())
                .unwrap_err();
        }
        let http = if request.verb == "priority" {
            let generated: wrq_api::types::ClientPriorityRequest =
                serde_json::from_value(json.clone()).unwrap();
            wrq_api::client::wrq::client_priority::request(
                "http://localhost",
                &wrq_api::client::wrq::client_priority::Request { body: generated },
            )
            .unwrap()
        } else {
            let generated: wrq_api::types::ClientCancelRequest =
                serde_json::from_value(json.clone()).unwrap();
            wrq_api::client::wrq::client_cancel::request(
                "http://localhost",
                &wrq_api::client::wrq::client_cancel::Request { body: generated },
            )
            .unwrap()
        };
        assert_eq!(http.method().as_str(), "POST");
        assert_eq!(
            http.uri().path(),
            format!("/api/v1/client/{}", request.verb)
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(http.body()).unwrap(),
            json
        );
        let response = coordinator.handle(&request, 2).unwrap();
        let json = serde_json::to_value(response).unwrap();
        let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(generated).unwrap(), json);
    }
    let mut second = submission();
    second.id = "job-2".into();
    let mut submit = Request::new("submit");
    submit.submission = Some(second);
    coordinator.handle(&submit, 3).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.worktree = Some("/a".into());
    let json = serde_json::to_value(&cancel).unwrap();
    let generated: wrq_api::types::ClientCancelRequest =
        serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
    let response = coordinator.handle(&cancel, 4).unwrap();
    assert_eq!(response.jobs[0].id, "job-2");
    let json = serde_json::to_value(response).unwrap();
    let generated: wrq_api::types::ClientStatus = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

macro_rules! client_control_parity {
    ($test:ident, $verb:literal, $request_type:ty, $setup:expr) => {
        #[test]
        fn $test() {
            let dir = tempfile::tempdir_in("../../tmp").unwrap();
            let mut coordinator = open(dir.path());
            let id = queued(&mut coordinator);
            let mut request = control($verb, &id);
            ($setup)(&mut coordinator, &id, &dir, &mut request);
            let json = serde_json::to_value(&request).unwrap();
            let generated: $request_type = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
            let response = coordinator.handle(&request, 10).unwrap();
            let json = serde_json::to_value(response).unwrap();
            let generated: wrq_api::types::ClientStatus =
                serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
        }
    };
}

client_control_parity!(
    client_hold_parity,
    "hold",
    wrq_api::types::ClientHoldRequest,
    |_: &mut Coordinator<SqliteStore>, _: &str, _: &tempfile::TempDir, request: &mut Request| {
        request.reason = Some("maintenance".into());
    }
);
client_control_parity!(
    client_release_parity,
    "release",
    wrq_api::types::ClientReleaseRequest,
    |coordinator: &mut Coordinator<SqliteStore>,
     id: &str,
     _: &tempfile::TempDir,
     _: &mut Request| {
        coordinator.handle(&control("hold", id), 1).unwrap();
    }
);
client_control_parity!(
    client_pause_parity,
    "pause",
    wrq_api::types::ClientPauseRequest,
    |coordinator: &mut Coordinator<SqliteStore>,
     id: &str,
     _: &tempfile::TempDir,
     _: &mut Request| {
        run(coordinator, id);
    }
);
client_control_parity!(
    client_freeze_parity,
    "freeze",
    wrq_api::types::ClientFreezeRequest,
    |coordinator: &mut Coordinator<SqliteStore>,
     id: &str,
     _: &tempfile::TempDir,
     _: &mut Request| {
        run(coordinator, id);
    }
);
client_control_parity!(
    client_unfreeze_parity,
    "unfreeze",
    wrq_api::types::ClientUnfreezeRequest,
    |coordinator: &mut Coordinator<SqliteStore>,
     id: &str,
     _: &tempfile::TempDir,
     _: &mut Request| {
        run(coordinator, id);
        coordinator.handle(&control("freeze", id), 1).unwrap();
    }
);
client_control_parity!(
    client_resume_parity,
    "resume",
    wrq_api::types::ClientResumeRequest,
    |coordinator: &mut Coordinator<SqliteStore>,
     id: &str,
     dir: &tempfile::TempDir,
     request: &mut Request| {
        coordinator.state.ledger.withdraw(&JobId::new(id));
        std::fs::create_dir_all(dir.path().join("attempts/checkpoints").join(id)).unwrap();
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.phase = Phase::Paused;
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: id.into(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
        request.resume = Some(crate::Resume {
            size: Some(wrq_core::Size::Small),
            timeout_secs: Some(1800),
            memory_mib: Some(512),
        });
    }
);

#[test]
fn a_container_job_refuses_pause_freeze_and_hold() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    for verb in ["pause", "freeze", "unfreeze", "hold", "release"] {
        let error = coordinator.handle(&control(verb, "job-1"), 1).unwrap_err();
        assert!(error.is::<crate::controls::ControlRefused>(), "{verb}");
        assert_eq!(
            error.to_string(),
            format!("{verb} is refused: a container job accepts only cancel and priority")
        );
    }
    let job = &coordinator.state.jobs["job-1"];
    assert!(job.held.is_none() && !job.frozen && !job.pause_requested);
    // The two controls a container job keeps still work.
    let mut priority = control("priority", "job-1");
    priority.priority = Some(7);
    coordinator.handle(&priority, 2).unwrap();
    coordinator.handle(&control("cancel", "job-1"), 3).unwrap();
}

#[test]
fn a_held_model_job_stays_queued_and_status_says_why() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    let mut hold = control("hold", &id);
    hold.reason = Some("waiting for the nightly build".into());
    let reply = coordinator.handle(&hold, 1).unwrap();
    assert_eq!(
        reply.jobs[0].held.as_deref(),
        Some("waiting for the nightly build")
    );
    assert_eq!(coordinator.state.ledger.admit_all(), []);
    let status = coordinator.handle(&Request::new("status"), 2).unwrap();
    let progress = status.jobs[0].progress.as_ref().unwrap();
    assert_eq!(progress.position, Some(1));
    assert_eq!(
        progress.waiting_for.as_deref(),
        Some("release (held: waiting for the nightly build)")
    );
    // Holding again keeps the job held; release lets it start.
    coordinator.handle(&hold, 3).unwrap();
    let reply = coordinator.handle(&control("release", &id), 4).unwrap();
    assert_eq!(reply.jobs[0].held, None);
    run(&mut coordinator, &id);
    for verb in ["hold", "release"] {
        let error = coordinator.handle(&control(verb, &id), 5).unwrap_err();
        assert_eq!(error.to_string(), format!("only a queued job can {verb}"));
    }
}

#[test]
fn status_says_a_waiting_job_waits_for_the_queue_hold() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    queued(&mut coordinator);
    coordinator.handle(&Request::new("queue-hold"), 1).unwrap();
    let status = coordinator.handle(&Request::new("status"), 2).unwrap();
    let progress = status.jobs[0].progress.as_ref().unwrap();
    assert_eq!(progress.waiting_for.as_deref(), Some("queue held"));
    coordinator
        .handle(&Request::new("queue-release"), 3)
        .unwrap();
    let status = coordinator.handle(&Request::new("status"), 4).unwrap();
    assert_ne!(
        status.jobs[0]
            .progress
            .as_ref()
            .unwrap()
            .waiting_for
            .as_deref(),
        Some("queue held")
    );
}

#[test]
fn cancelling_a_held_job_releases_its_hold() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    coordinator.handle(&control("hold", &id), 1).unwrap();
    coordinator.handle(&control("cancel", &id), 2).unwrap();
    assert_eq!(coordinator.state.jobs[&id].held, None);
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
}

#[test]
fn freezing_a_model_job_frees_its_cpus_and_unfreezing_waits_for_them() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    assert_eq!(
        coordinator
            .handle(&control("freeze", &id), 1)
            .unwrap_err()
            .to_string(),
        "only a running job can freeze"
    );
    run(&mut coordinator, &id);
    // A retry of an unfreeze that already took effect changes nothing.
    crate::coordinator::TEST_CLONES.set(0);
    let reply = coordinator.handle(&control("unfreeze", &id), 2).unwrap();
    assert_eq!(crate::coordinator::TEST_CLONES.get(), 0);
    assert!(!reply.jobs[0].frozen);
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    let reply = coordinator.handle(&control("freeze", &id), 3).unwrap();
    assert!(reply.jobs[0].frozen);
    assert_eq!(coordinator.state.ledger.running(), []);
    // Another job takes the CPUs the frozen one left.
    let blocker = JobId::new("blocker");
    coordinator
        .state
        .ledger
        .submit(JobRequest {
            id: blocker.clone(),
            kind: JobKind::Tla,
            priority: None,
            cpus: Some(4),
            memory_mib: Some(1024),
            size: Some(wrq_core::Size::Small),
        })
        .unwrap();
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.handle(&control("unfreeze", &id), 4).unwrap();
    coordinator.thaw();
    assert!(coordinator.state.jobs[&id].frozen, "its CPUs are in use");
    coordinator.state.ledger.finish(&blocker);
    coordinator.thaw();
    assert!(!coordinator.state.jobs[&id].frozen);
    assert_eq!(coordinator.state.ledger.running().len(), 1);
}

#[test]
fn pause_marks_a_running_job_and_a_finished_attempt_clears_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    coordinator.handle(&control("pause", &id), 1).unwrap_err();
    run(&mut coordinator, &id);
    let reply = coordinator.handle(&control("pause", &id), 2).unwrap();
    assert!(reply.jobs[0].pause_requested);
    coordinator.handle(&control("freeze", &id), 3).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id.clone_from(&id);
    attempt.outcome = Some(wrq_runner::Outcome::Paused("paused on request".into()));
    attempt.cleaned = true;
    coordinator.observed(&id, Ok(attempt), false).unwrap();
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Paused);
    assert!(!job.pause_requested && !job.frozen);
    assert!(!coordinator.state.ledger.is_frozen(&JobId::new(&id)));
}

#[test]
fn manager_credential_can_pause_and_resume_a_foreign_model() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let file = dir.path().join("manager");
    std::fs::write(&file, uuid::Uuid::new_v4().simple().to_string()).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut coordinator = open(dir.path());
    let mut config = coordinator.state.ledger.config().clone();
    config.manager_credential_file = Some(file.clone());
    coordinator.state.ledger.reload(config);
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    for (verb, note) in [
        ("pause", "paused by the Manager"),
        ("resume", "resumed by the Manager"),
    ] {
        let mut request = control(verb, &id);
        request.worktree = Some("/another-worktree".into());
        coordinator.handle(&request, 2).unwrap_err();
        request.manager_credential = crate::ManagerCredential::read(&file);
        let reply = coordinator.handle(&request, 2).unwrap();
        assert_eq!(reply.jobs[0].manager_note.as_deref(), Some(note));
        if verb == "pause" {
            assert!(reply.jobs[0].pause_requested);
            let revision = coordinator.revision;
            let retry = coordinator.handle(&request, 3).unwrap();
            assert!(retry.jobs[0].pause_requested);
            assert_eq!(
                coordinator.revision, revision,
                "a repeat pause is not a new decision"
            );
            pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 0, 10);
        } else {
            assert_eq!(reply.jobs[0].phase, Phase::Queued);
        }
    }
    run(&mut coordinator, &id);
    let mut pause = control("pause", &id);
    pause.worktree = Some(coordinator.state.jobs[&id].source.worktree.clone());
    assert!(coordinator.handle(&pause, 11).unwrap().jobs[0].pause_requested);
    let revision = coordinator.revision;
    pause.worktree = Some("/another-worktree".into());
    pause.manager_credential = crate::ManagerCredential::read(&file);
    let reply = coordinator.handle(&pause, 12).unwrap();
    assert!(reply.jobs[0].pause_requested);
    assert_eq!(
        reply.jobs[0].manager_note.as_deref(),
        Some("resumed by the Manager")
    );
    assert_eq!(coordinator.revision, revision);
}

#[test]
fn every_control_carries_the_protocol_version() {
    for verb in ["pause", "freeze", "unfreeze", "hold", "release"] {
        assert_eq!(Request::new(verb).version, wrq_core::PROTOCOL_VERSION);
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    let mut old = control("hold", &id);
    old.version = wrq_core::PROTOCOL_VERSION - 1;
    assert!(coordinator
        .handle(&old, 1)
        .unwrap_err()
        .to_string()
        .contains("update the client to protocol 5"));
    old.version = wrq_core::PROTOCOL_VERSION + 1;
    assert!(coordinator
        .handle(&old, 1)
        .unwrap_err()
        .to_string()
        .contains("protocol mismatch"));
}

#[test]
fn the_next_runner_call_follows_what_is_wanted_against_what_the_runner_reported() {
    use crate::controls::Step;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    // Nothing reported yet: only observe.
    job.frozen = true;
    assert_eq!(job.next_step(), Step::Poll);
    job.attempt = Some((&crate::pool_service_tests::ended_attempt()).into());
    assert_eq!(job.next_step(), Step::Freeze(true));
    job.attempt.as_mut().unwrap().frozen = true;
    assert_eq!(job.next_step(), Step::Poll, "it is as wanted");
    job.frozen = false;
    assert_eq!(job.next_step(), Step::Freeze(false));
    job.attempt.as_mut().unwrap().frozen = false;
    job.pause_requested = true;
    assert_eq!(job.next_step(), Step::Pause);
    job.attempt.as_mut().unwrap().pause_requested = true;
    assert_eq!(job.next_step(), Step::Poll);
    // A cancel wins over every other control.
    job.frozen = true;
    job.phase = Phase::Stopping;
    assert_eq!(job.next_step(), Step::Cancel);
}

#[test]
fn the_controls_work_on_a_pool_as_on_a_single_host() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let host = wrq_core::PoolHost {
        name: "a".into(),
        context: "default".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla, JobKind::Quint],
        accept: None,
        ledger: wrq_core::Ledger::new(config),
        volumes: std::collections::BTreeSet::new(),
        available: true,
    };
    let mut coordinator = Coordinator::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        wrq_core::Pool::new(vec![host], 0).unwrap(),
        1000,
    )
    .unwrap();
    let id = queued(&mut coordinator);
    coordinator.handle(&control("hold", &id), 1).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    coordinator.handle(&control("release", &id), 2).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert!(pool.admit_next(|_| true).is_some());
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Running;
    coordinator.handle(&control("freeze", &id), 3).unwrap();
    let key = JobId::new(&id);
    assert!(coordinator.state.pool.as_ref().unwrap().is_frozen(&key));
    coordinator.handle(&control("unfreeze", &id), 4).unwrap();
    coordinator.thaw();
    assert!(!coordinator.state.pool.as_ref().unwrap().is_frozen(&key));
    assert!(!coordinator.state.jobs[&id].frozen);
}

#[test]
fn a_hold_without_a_reason_still_says_the_job_waits_for_its_release() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    coordinator.handle(&control("hold", &id), 1).unwrap();
    assert_eq!(coordinator.state.jobs[&id].held.as_deref(), Some(""));
    let status = coordinator.handle(&Request::new("status"), 2).unwrap();
    assert_eq!(
        status.jobs[0]
            .progress
            .as_ref()
            .unwrap()
            .waiting_for
            .as_deref(),
        Some("release (held)")
    );
}

/// A cleaned attempt of `id` that ended with `outcome` and a checkpoint of its own.
fn ended_with_checkpoint(id: &str, outcome: wrq_runner::Outcome) -> wrq_runner::Attempt {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.outcome = Some(outcome);
    attempt.cleaned = true;
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: id.into(),
        recovery: wrq_runner::Recovery {
            cpus: 4,
            fingerprint: None,
        },
    });
    attempt
}

#[test]
fn only_a_paused_job_keeps_its_checkpoint_every_other_ended_job_loses_it() {
    use wrq_runner::Outcome;
    for (outcome, kept) in [
        (Outcome::Failed(2), false),
        (Outcome::Error("engine fault".into()), false),
        (Outcome::Timeout, false),
        (Outcome::Cancelled, false),
        (Outcome::Passed, false),
        (Outcome::Paused("at its cap".into()), true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = open(dir.path());
        let id = queued(&mut coordinator);
        run(&mut coordinator, &id);
        let snapshot = dir.path().join("attempts/checkpoints").join(&id);
        std::fs::create_dir_all(&snapshot).unwrap();
        let attempt = ended_with_checkpoint(&id, outcome.clone());
        coordinator.observed(&id, Ok(attempt), false).unwrap();
        coordinator.retain_archives().unwrap();
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.checkpoint.is_some(), kept, "{outcome:?}");
        assert_eq!(snapshot.is_dir(), kept, "{outcome:?}");
        assert_eq!(job.phase == Phase::Paused, kept, "{outcome:?}");
    }
}

#[test]
fn a_checkpoint_an_older_state_left_on_an_ended_job_is_pruned() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    let snapshot = dir.path().join("attempts/checkpoints").join(&id);
    std::fs::create_dir_all(&snapshot).unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Ended;
    job.outcome = Some(wrq_runner::Outcome::Failed(1));
    job.checkpoint = ended_with_checkpoint(&id, wrq_runner::Outcome::Passed).checkpoint;
    coordinator.retain_archives().unwrap();
    assert!(!snapshot.exists());
}

/// Attempt `number` of `id` ends paused with a snapshot of `bytes` bytes of its own, as the
/// runner leaves it; the next maintenance pass follows.
fn pause_at_a_checkpoint(
    coordinator: &mut Coordinator<SqliteStore>,
    root: &std::path::Path,
    id: &str,
    number: u64,
    bytes: usize,
) {
    let name = coordinator.state.jobs[id].attempt_id_at(number);
    let snapshot = root.join("attempts/checkpoints").join(&name);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("data"), vec![0; bytes]).unwrap();
    let mut attempt =
        ended_with_checkpoint(&name, wrq_runner::Outcome::Paused("at its cap".into()));
    attempt.checkpoint_bytes = Some(bytes as u64);
    coordinator.observed(id, Ok(attempt), false).unwrap();
    coordinator.retain_archives().unwrap();
}

/// `wrq tla resume`, then the admission.
fn resume(coordinator: &mut Coordinator<SqliteStore>, id: &str) {
    coordinator.handle(&control("resume", id), 1).unwrap();
    assert_eq!(coordinator.state.jobs[id].queued_since(), 1);
    run(coordinator, id);
}

/// The attempts that still have a snapshot, sorted.
fn snapshots(root: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(root.join("attempts/checkpoints"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_job_resumed_twice_keeps_only_its_newest_checkpoint_and_says_its_size() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 0, 10);
    assert_eq!(snapshots(dir.path()), std::slice::from_ref(&id));
    resume(&mut coordinator, &id);
    assert_eq!(
        snapshots(dir.path()),
        std::slice::from_ref(&id),
        "the checkpoint it resumes from stays while the new attempt runs"
    );
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 1, 20);
    assert_eq!(snapshots(dir.path()), [format!("{id}-1")]);
    resume(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 2, 30);
    assert_eq!(snapshots(dir.path()), [format!("{id}-2")]);
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(job.checkpoint_bytes, Some(30));
    let status = serde_json::to_value(job).unwrap();
    assert_eq!(status["checkpoint_bytes"], 30, "wrq status --json");
    resume(&mut coordinator, &id);
    let mut passed = crate::pool_service_tests::ended_attempt();
    passed.id = format!("{id}-3");
    passed.cleaned = true;
    coordinator.observed(&id, Ok(passed), false).unwrap();
    coordinator.retain_archives().unwrap();
    assert_eq!(snapshots(dir.path()), Vec::<String>::new());
    assert_eq!(coordinator.state.jobs[&id].checkpoint_bytes, None);
}

#[test]
fn a_resumed_attempt_with_no_complete_checkpoint_keeps_the_last_complete_one() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    pause_at_a_checkpoint(&mut coordinator, dir.path(), &id, 0, 10);
    resume(&mut coordinator, &id);
    let mut failed = crate::pool_service_tests::ended_attempt();
    failed.id = format!("{id}-1");
    failed.cleaned = true;
    failed.outcome = Some(wrq_runner::Outcome::Error(
        "cap reached but no complete checkpoint was retained".into(),
    ));
    coordinator.observed(&id, Ok(failed), false).unwrap();
    coordinator.retain_archives().unwrap();
    let job = &coordinator.state.jobs[&id];
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(job.checkpoint.as_ref().unwrap().attempt, id);
    assert_eq!(job.checkpoint_bytes, Some(10));
    assert_eq!(snapshots(dir.path()), std::slice::from_ref(&id));
}

fn queue_hold(reason: Option<&str>) -> Request {
    let mut request = Request::new("queue-hold");
    request.reason = reason.map(str::to_owned);
    request
}

#[test]
fn a_held_queue_admits_nothing_accepts_jobs_and_survives_a_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let reply = coordinator
        .handle(&queue_hold(Some("deploying 3f2a9c1")), 1_000)
        .unwrap();
    let hold = wrq_core::QueueHold {
        since_ms: 1_000,
        reason: "deploying 3f2a9c1".into(),
    };
    assert_eq!(reply.queue_hold, Some(hold.clone()));
    // A job submitted during the hold is accepted and waits.
    let id = queued(&mut coordinator);
    assert!(coordinator.state.ledger.admit_all().is_empty());
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Queued);
    // Holding again changes nothing: the first hold's time and reason stay.
    let again = coordinator
        .handle(&queue_hold(Some("another")), 2_000)
        .unwrap();
    assert_eq!(again.queue_hold, Some(hold.clone()));

    drop(coordinator);
    let mut restarted = open(dir.path());
    let status = restarted.handle(&Request::new("status"), 3_000).unwrap();
    assert_eq!(status.queue_hold, Some(hold));
    assert!(restarted.state.ledger.admit_all().is_empty());

    let released = restarted
        .handle(&Request::new("queue-release"), 4_000)
        .unwrap();
    assert_eq!(released.queue_hold, None);
    assert_eq!(restarted.state.ledger.admit_all().len(), 1);
    let twice = restarted
        .handle(&Request::new("queue-release"), 5_000)
        .unwrap();
    assert_eq!(twice.queue_hold, None, "releasing a free queue is harmless");
}

#[test]
fn deploy_hold_expires_without_ending_a_running_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Running;
    let mut hold = Request::new("deploy-hold");
    assert!(coordinator.handle(&hold, 1_000).is_err());
    hold.hold_limit_minutes = Some(1);
    assert!(coordinator.handle(&hold, 1_000).is_err());
    hold.reason = Some("deploying test".into());
    coordinator.handle(&hold, 1_000).unwrap();
    assert!(coordinator.handle(&hold, 1_001).is_err());

    let mut reload = Request::new("deploy-reload");
    reload.reason.clone_from(&hold.reason);
    assert_eq!(
        coordinator.handle(&reload, 2_000).unwrap().progress,
        "waiting"
    );
    reload.id = Some("candidate".into());
    assert_eq!(
        coordinator.handle(&reload, 2_000).unwrap_err().to_string(),
        "deploy queue is not drained"
    );
    reload.id = None;
    let status = Request::new("queue-status");
    assert_eq!(
        coordinator.handle(&status, 2_000).unwrap().progress,
        "deploy hold limit: 1m; 59s left"
    );
    coordinator.expire_deploy_hold(60_999).unwrap();
    assert!(coordinator.state.queue_hold().is_some());
    assert!(coordinator
        .handle(&reload, 61_000)
        .unwrap_err()
        .to_string()
        .contains("expired"));
    coordinator.expire_deploy_hold(61_000).unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Running);
    assert!(coordinator
        .handle(&reload, 61_001)
        .unwrap_err()
        .to_string()
        .contains("expired"));
    drop(coordinator);

    let mut coordinator = open(dir.path());
    let reply = coordinator.handle(&status, 62_000).unwrap();
    assert!(reply.queue_hold.is_none());
    assert_eq!(
        reply.progress,
        "queue hold expired after 1m; queue released"
    );
}

#[test]
fn unlimited_deploy_hold_waits_until_its_owner_releases_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let mut hold = Request::new("deploy-hold");
    hold.hold_limit_minutes = Some(0);
    hold.reason = Some("deploying test".into());
    coordinator.handle(&hold, 1_000).unwrap();
    coordinator.expire_deploy_hold(1_000_000).unwrap();
    let status = Request::new("queue-status");
    assert_eq!(
        coordinator.handle(&status, 1_000_000).unwrap().progress,
        "deploy hold limit: unlimited"
    );
    let mut request = Request::new("deploy-reload");
    request.reason.clone_from(&hold.reason);
    assert!(coordinator
        .handle(&request, 1_000_000)
        .unwrap()
        .progress
        .is_empty());
    let mut release = Request::new("deploy-release");
    coordinator.handle(&release, 1_000_000).unwrap();
    assert!(coordinator.state.queue_hold().is_some());
    release.reason.clone_from(&hold.reason);
    coordinator.handle(&release, 1_000_001).unwrap();
    assert!(coordinator.state.queue_hold().is_none());
    coordinator.handle(&queue_hold(None), 1_000_002).unwrap();
    coordinator.handle(&release, 1_000_003).unwrap();
    assert!(
        coordinator.state.queue_hold().is_some(),
        "cleanup never releases a manual hold"
    );
}

#[test]
fn legacy_reader_never_inherits_the_deploy_hold() {
    use crate::Store;

    #[derive(serde::Deserialize)]
    struct LegacyLedger {
        queue_hold: Option<wrq_core::QueueHold>,
    }
    for pooled in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = open(dir.path());
        if pooled {
            coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        }
        let read = |coordinator: &crate::Coordinator<SqliteStore>| {
            let state = coordinator.store.load().unwrap().unwrap();
            let value = state
                .pool
                .as_ref()
                .map_or_else(|| serde_json::to_value(&state.ledger), serde_json::to_value);
            serde_json::from_value::<LegacyLedger>(value.unwrap())
                .unwrap()
                .queue_hold
        };
        coordinator.handle(&queue_hold(Some("manual")), 1).unwrap();
        assert_eq!(read(&coordinator).unwrap().reason, "manual");
        coordinator
            .handle(&Request::new("queue-release"), 2)
            .unwrap();
        let mut hold = Request::new("deploy-hold");
        hold.reason = Some("deploying test".into());
        hold.hold_limit_minutes = Some(1);
        coordinator.handle(&hold, 3).unwrap();
        assert!(
            read(&coordinator).is_none(),
            "an older reader must see an open queue"
        );
        assert!(coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .queue_hold()
            .is_some());
        coordinator
            .handle(&Request::new("queue-release"), 4)
            .unwrap();
        assert!(coordinator.state.queue_hold().is_none());
    }
}

#[test]
fn deploy_dispatch_refuses_unknown_verbs_and_release_during_image_cleanup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let error = coordinator
        .handle(&Request::new("deploy-unknown"), 1)
        .unwrap_err();
    assert_eq!(error.to_string(), "unknown vm verb deploy-unknown");
    let operation = std::sync::Arc::new(());
    coordinator.job_image_apply = std::sync::Arc::downgrade(&operation);
    let error = coordinator
        .handle(&Request::new("deploy-release"), 1)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot release the queue during job image cleanup"
    );
}

#[test]
fn prepared_readiness_is_reprobed_after_a_held_pool_cutover() {
    use crate::image_admission::{self, Check};
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners};
    use std::{
        collections::BTreeMap,
        sync::{mpsc, Arc},
        time::{Duration, Instant},
    };

    struct Probe(mpsc::Sender<(String, bool, bool)>);
    impl RunnerClient for Probe {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            self.0
                .send((
                    request.verb.clone(),
                    request.images.is_none(),
                    request.archive.is_some(),
                ))
                .unwrap();
            Ok(RunnerReply::default())
        }
    }

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        crate::Coordinator::open_pool(
            SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut request = Request::new("submit");
    let mut job = submission();
    job.archive =
        crate::archive_tests::archive_files(&[("compose.yml", "services: {job: {build: .}}")]);
    request.submission = Some(job);
    assert!(coordinator.handle(&request, 10).unwrap().error.is_none());
    coordinator.handle(&queue_hold(None), 11).unwrap();
    coordinator
        .image_checks
        .track(&coordinator.state.jobs["job-1"], || {
            std::thread::spawn(|| {
                let images = wrq_runner::PreparedImages {
                    keys: [("job".into(), "a".repeat(64))].into(),
                    ..Default::default()
                };
                Ok((Check::Ready(images), Vec::new(), None))
            })
        });
    let limit = Instant::now() + Duration::from_secs(2);
    while coordinator.image_checks.probing() {
        assert!(Instant::now() < limit);
        std::thread::yield_now();
    }
    image_admission::refresh(
        &mut coordinator,
        |_, _, _, _| panic!("unexpected retry"),
        12,
    )
    .unwrap();
    assert_eq!(
        coordinator
            .image_checks
            .admission(&coordinator.state.jobs["job-1"]),
        Some(true),
        "an old readiness reply is cached before the coordinator restarts"
    );

    let (send, receive) = mpsc::channel();
    let remotes: Runners = BTreeMap::from([("0".into(), Arc::new(Probe(send)) as _)]);
    let mut tasks = BTreeMap::new();
    drop(coordinator);
    let mut coordinator = open();
    assert_eq!(
        coordinator
            .image_checks
            .admission(&coordinator.state.jobs["job-1"]),
        None
    );
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 13).unwrap();
    assert!(tasks.is_empty());
    assert!(receive.try_recv().is_err());
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);

    coordinator
        .handle(&Request::new("queue-release"), 14)
        .unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 15).unwrap();
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(2)).unwrap(),
        ("runner-image-check".into(), true, true)
    );
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
}

#[test]
fn a_held_pool_queue_starts_nothing_until_released() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let open_pool = || {
        crate::Coordinator::open_pool(
            SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open_pool();
    coordinator.handle(&queue_hold(None), 10).unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 11).unwrap();
    let mut tasks = std::collections::BTreeMap::new();
    let remotes = std::collections::BTreeMap::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 12).unwrap();
    assert!(tasks.is_empty());
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);

    // A restart of the coordinator, which reads the pool config again, keeps the hold.
    drop(coordinator);
    let mut restarted = open_pool();
    crate::pool_service::tick(&mut restarted, &remotes, &mut tasks, 13).unwrap();
    assert_eq!(restarted.state.jobs["job-1"].phase, Phase::Queued);
    let status = restarted.handle(&Request::new("ls"), 14).unwrap();
    assert_eq!(status.queue_hold.map(|hold| hold.since_ms), Some(10));
    restarted
        .handle(&Request::new("queue-release"), 15)
        .unwrap();
    assert!(restarted
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .is_some());
}

#[test]
fn a_stop_the_runner_begins_counts_from_when_it_was_first_seen_and_resets_when_it_ends() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let id = queued(&mut coordinator);
    run(&mut coordinator, &id);
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id.clone_from(&id);
    attempt.phase = Phase::Stopping;
    attempt.outcome = None;
    attempt.ended_ms = None;
    coordinator
        .observed(&id, Ok(attempt.clone()), false)
        .unwrap();
    let first = coordinator.state.jobs[&id]
        .stopping_ms
        .expect("a time cap's stop is timed");
    coordinator.state.jobs.get_mut(&id).unwrap().stopping_ms = Some(first - 5);
    coordinator
        .observed(&id, Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs[&id].stopping_ms,
        Some(first - 5),
        "seen again, not restarted"
    );
    attempt.phase = Phase::Ended;
    attempt.outcome = Some(wrq_runner::Outcome::Timeout);
    attempt.ended_ms = Some(2000);
    attempt.cleaned = true;
    coordinator.observed(&id, Ok(attempt), true).unwrap();
    assert_eq!(
        coordinator.state.jobs[&id].stopping_ms, None,
        "a later stop starts afresh"
    );
}
