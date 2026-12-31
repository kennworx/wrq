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
        crate::Manager::open_pool(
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

// r[verify jobs.queue-hold]
#[test]
fn a_held_pool_queue_starts_nothing_until_released() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let open_pool = || {
        crate::Manager::open_pool(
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
    assert_eq!(status.queue_hold.map(|hold| hold.since.as_millis()), Some(10));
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
