#[test]
fn scratch_directory_survives_observation_and_old_records_parse() {
    let mut attempt = ended_attempt();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.scratch_dir = Some("/srv/ci/scratch/instance/project/job".into());
    let status = crate::AttemptStatus::from(&attempt);
    let value = serde_json::to_value(&status).unwrap();
    assert_eq!(value["scratch_dir"], "/srv/ci/scratch/instance/project/job");
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    assert!(crate::AttemptStatus::from(&attempt).scratch_dir.is_none());
    attempt.phase = wrq_runner::Phase::Running;
    attempt.scratch_dir = None;
    assert!(crate::AttemptStatus::from(&attempt).scratch_dir.is_none());
    let mut old = value;
    old.as_object_mut().unwrap().remove("scratch_dir");
    assert!(serde_json::from_value::<crate::AttemptStatus>(old)
        .unwrap()
        .scratch_dir
        .is_none());
}

#[test]
fn unchanged_pool_reopen_does_not_save() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    drop(open());
    let mut coordinator = open();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

#[test]
fn pool_host_volume_changes_are_saved_on_next_tick() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    coordinator.store.line(None);
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes: ["data".into()].into_iter().collect(),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    coordinator.save_when_due(false, 2).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert!(saved.pool.unwrap().hosts["0"].volumes.contains("data"));
}

#[test]
fn empty_pool_wait_respects_deadlines_and_reverts_to_active_polls_for_work() {
    use crate::pool_service::pool_wait;
    use std::time::Duration;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let at = UnixMillis::from_millis;
    let wait = |manager: &crate::Manager<_>, busy, forge, inventory, load| {
        pool_wait(
            manager,
            busy,
            Duration::from_millis(forge),
            at(inventory),
            at(load),
            at(5000),
        )
    };
    assert_eq!(
        wait(&coordinator, false, 700, 5000, 6000),
        Duration::from_millis(700)
    );
    assert_eq!(
        wait(&coordinator, false, 3000, 5000, 6000),
        Duration::from_secs(1)
    );
    assert_eq!(
        wait(&coordinator, false, 180, 5000, 6000),
        Duration::from_millis(180)
    );
    assert_eq!(
        wait(&coordinator, false, 700, 40, 6000),
        Duration::from_millis(40)
    );
    assert_eq!(wait(&coordinator, false, 700, 5000, 5000), Duration::ZERO);
    assert_eq!(
        wait(&coordinator, false, 700, 5000, 5350),
        Duration::from_millis(350)
    );
    assert_eq!(
        wait(&coordinator, true, 700, 5000, 6000),
        Duration::from_millis(100)
    );

    let mut submit = crate::Request::new("submit");
    submit.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&submit, 1).unwrap();
    assert_eq!(
        wait(&coordinator, false, 700, 5000, 6000),
        Duration::from_millis(100)
    );
}

#[test]
fn empty_pool_tick_does_not_save() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    coordinator.store.line(None);
    crate::pool_service::tick(
        &mut coordinator,
        &crate::runner_transport::Runners::new(),
        &mut std::collections::BTreeMap::new(),
        1,
    )
    .unwrap();
    assert_eq!(
        coordinator.store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

#[test]
fn pool_socket_answers_a_queued_request() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    struct Logs;
    impl crate::runner_transport::RunnerClient for Logs {
        fn call(
            &self,
            _: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            Ok(crate::runner_transport::RunnerReply::default())
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let snapshots = crate::http::ListSnapshots::shared("0");
    let (client, socket) = UnixStream::pair().unwrap();
    let request = crate::Request::new("ls");
    crate::pool_service::respond_socket(
        &mut coordinator,
        &crate::runner_transport::Runners::new(),
        socket,
        &request,
        &snapshots,
    );
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none());

    let mut submit = crate::Request::new("submit");
    submit.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&submit, 1).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.attempt = Some((&ended_attempt()).into());
    let mut request = crate::Request::new("wait");
    request.id = Some("job-1".into());
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert("0".into(), std::sync::Arc::new(Logs));
    let (client, socket) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        line
    });
    crate::pool_service::respond_socket(&mut coordinator, &remotes, socket, &request, &snapshots);
    let line = reader.join().unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none(), "{line}");
}

// r[verify jobs.reboot-checkpoint]
#[test]
fn pool_observes_restart_outcome_with_waiting_and_paused_jobs() {
    use crate::Store;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            crate::pool_config_tests::pool(&["linux/amd64"]),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut request = crate::Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    request.submission = Some(submission.clone());
    coordinator.handle(&request, 0).unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let running = coordinator.state.jobs.get_mut("job-1").unwrap();
    running.host = Some("0".into());
    running.phase = wrq_runner::Phase::Running;
    submission.id = "waiting".into();
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let tla = crate::manager_tests::tla_submission();
    let paused_id = tla.id.clone();
    request.submission = Some(tla);
    coordinator.handle(&request, 0).unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .withdraw(&wrq_core::JobId::new(&paused_id));
    let paused = coordinator.state.jobs.get_mut(&paused_id).unwrap();
    paused.host = Some("0".into());
    paused.phase = wrq_runner::Phase::Paused;
    paused.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    paused.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: paused_id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let mut coordinator = open();
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Error(
        "interrupted by a host restart".into(),
    ));
    attempt.cleaned = true;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Error(
            "interrupted by a host restart".into()
        ))
    );
    assert_eq!(
        coordinator.state.jobs[&paused_id].phase,
        wrq_runner::Phase::Paused
    );
    assert!(coordinator.state.jobs[&paused_id].checkpoint.is_some());
    let next = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(next.admission.id, wrq_core::JobId::new("waiting"));
}
