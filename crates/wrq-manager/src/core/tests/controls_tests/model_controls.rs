// r[verify jobs.container-controls]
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

// r[verify jobs.model-hold]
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

// r[verify jobs.manual-freeze]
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
    crate::manager::TEST_CLONES.set(0);
    let reply = coordinator.handle(&control("unfreeze", &id), 2).unwrap();
    assert_eq!(crate::manager::TEST_CLONES.get(), 0);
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

// r[verify jobs.pause-request]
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

// r[verify jobs.manager-override]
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
        .contains(&format!("update the client to protocol {}", wrq_core::PROTOCOL_VERSION)));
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
    let mut coordinator = Manager::open_pool(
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
