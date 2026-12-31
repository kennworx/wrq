#[test]
fn the_instance_scope_polls_the_admin_route_once_and_takes_a_job_of_an_unlisted_repository() {
    let dir = root();
    let fake = FakeForgejo::start_at(INSTANCE_ROUTE, &["h-1"]);
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.scope = ForgejoScope::Instance;
    forgejo.repositories = vec![];
    // The fake answers the admin route only, and asserts that no other path is asked.
    let waiting = poll_all(forgejo).unwrap().0;
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        (waiting[0].0.as_str(), waiting[0].1.handle.as_str()),
        ("repo-42", "h-1")
    );
    // The job is queued as a CI job whose source is that repository.
    let mut coordinator = open(dir.path(), config);
    assert!(coordinator
        .place_ci_jobs(&waiting, 1, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    let job = &coordinator.state.jobs[&ci_job_id("h-1")];
    assert_eq!(job.source.project, "repo-42");
    assert_eq!(job.ci.as_ref().unwrap().repository, "repo-42");
}

// r[verify ci.routing-label]
#[test]
fn only_jobs_asking_for_the_job_label_are_taken_in_either_scope() {
    for (route, scope) in [
        (REPOSITORY_ROUTE, ForgejoScope::Repositories),
        (INSTANCE_ROUTE, ForgejoScope::Instance),
    ] {
        let dir = root();
        let fake = FakeForgejo::start_at(route, &["wrq-1", "daemon-1"]);
        let mut config = host(
            &fake.url,
            &token_file(dir.path()),
            &dir.path().join("cfg").to_string_lossy(),
        );
        let forgejo = config.forgejo_mut("forgejo").unwrap();
        if scope == ForgejoScope::Instance {
            forgejo.scope = scope;
            forgejo.repositories = vec![];
        }
        assert_eq!(poll_all(forgejo).unwrap().0.len(), 2, "no label: every job");
        forgejo.job_label = Some("wrq-ci".into());
        let taken = poll_all(forgejo).unwrap().0;
        assert_eq!(taken.len(), 2, "the poll keeps all labels for cancellation");
        let mut coordinator = open(dir.path(), config.clone());
        coordinator
            .place_ci_jobs(&taken, 1, FORGET_AFTER_MS)
            .unwrap();
        assert!(coordinator.state.jobs.contains_key(&ci_job_id("wrq-1")));
        assert!(!coordinator.state.jobs.contains_key(&ci_job_id("daemon-1")));
        let mut changed = taken.clone();
        changed[0].1.labels.clear();
        coordinator
            .place_ci_jobs(&changed, 2, FORGET_AFTER_MS)
            .unwrap();
        assert_eq!(
            coordinator.state.jobs[&ci_job_id("wrq-1")].phase,
            Phase::Queued
        );
    }
}

#[test]
fn the_repositories_scope_polls_each_listed_repository_as_before() {
    let dir = root();
    let fake = FakeForgejo::start(&["h-1"]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let waiting = poll_all(config.only_forgejo().unwrap()).unwrap().0;
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    assert_eq!(waiting[0].0, "owner/repo");
}

#[test]
fn the_poller_places_new_handles_at_its_interval_and_survives_an_api_error() {
    let dir = root();
    let fake = FakeForgejo::start(&["h-1", "h-2"]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut coordinator = open(dir.path(), config);
    let mut poller = CiPoller::default();
    // Within the interval of the first request no second one is made, however often it steps.
    let started = Instant::now();
    while coordinator.state.jobs.len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30));
        poll_at(&mut poller, &mut coordinator, 500);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    poll_at(&mut poller, &mut coordinator, 900);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    assert_eq!(fake.requests.load(Ordering::SeqCst), 1);
    let mut clock = 1500;
    let mut run_until = |coordinator: &mut Manager<SqliteStore>,
                         done: &dyn Fn(&Manager<SqliteStore>) -> bool| {
        let started = Instant::now();
        while !done(coordinator) {
            assert!(started.elapsed() < Duration::from_secs(30));
            clock += 1000;
            poll_at(&mut poller, coordinator, clock);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    };
    *fake.fail.lock().unwrap() = Some(500);
    let before = fake.requests.load(Ordering::SeqCst);
    run_until(&mut coordinator, &|_| {
        fake.requests.load(Ordering::SeqCst) >= before + 3
    });
    fake.handles.lock().unwrap().push("h-3".into());
    *fake.fail.lock().unwrap() = None;
    run_until(&mut coordinator, &|c| c.state.jobs.len() == 3);
    assert_eq!(coordinator.state.ledger.waiting_ids().len(), 3);
    poller.finish();
}

#[test]
fn named_pollers_retires_removed_forge_and_finishes() {
    use crate::forge_adapter::ForgePolling;
    use crate::forgejo_ci::NamedPollers;

    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut coordinator = open(dir.path(), config);
    let mut pollers = NamedPollers::default();
    pollers.step(&mut coordinator, 100);
    let path = dir.path().join("host.toml");
    coordinator.config_path = Some(path.clone());
    std::fs::write(&path, HOST).unwrap();
    coordinator.reload_config().unwrap();
    pollers.step(&mut coordinator, 200);
    assert!(coordinator.forgejo_status.is_none());
    Box::new(pollers).finish();
}
