// r[verify ci.poll-withdrawal]
#[test]
fn poller_discards_failed_and_stale_polls() {
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let token = token_file(dir.path());
    let registration = dir.path().join("registration");
    std::fs::write(&registration, "registration").unwrap();
    let mut config = host(&fake.url, &token, "/cfg");
    config.forgejo_mut("forgejo").unwrap().registration_file =
        registration.to_string_lossy().into_owned();
    let mut coordinator = open(dir.path(), config);
    coordinator
        .place_ci_jobs(&waiting(&["old"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let now = FORGET_AFTER_MS + 10;
    let mut poller = CiPoller::default();
    *fake.fail.lock().unwrap() = Some(500);
    poll_at(&mut poller, &mut coordinator, now);
    wait_for_poll(&poller);
    poll_at(&mut poller, &mut coordinator, now);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);

    *fake.fail.lock().unwrap() = None;
    poll_at(&mut poller, &mut coordinator, now + 1000);
    wait_for_poll(&poller);
    std::fs::write(&token, "changed").unwrap();
    poll_at(&mut poller, &mut coordinator, now + 1000);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    assert_eq!(coordinator.state.ci_handles["old"].last_seen_ms, 1);
    poller.finish();
}

#[test]
fn rotated_registration_cannot_withdraw_a_job_from_a_completed_listing() {
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let registration = dir.path().join("registration");
    std::fs::write(&registration, "before").unwrap();
    let mut config = host(&fake.url, &token_file(dir.path()), "/cfg");
    config.forgejo_mut("forgejo").unwrap().registration_file =
        registration.to_string_lossy().into_owned();
    let mut coordinator = open(dir.path(), config);
    coordinator
        .place_ci_jobs(&waiting(&["old"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let mut poller = CiPoller::default();
    poll_at(&mut poller, &mut coordinator, 10);
    wait_for_poll(&poller);
    std::fs::write(&registration, "after").unwrap();
    poll_at(&mut poller, &mut coordinator, 10);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Queued
    );
    poll_at(&mut poller, &mut coordinator, 1010);
    wait_for_poll(&poller);
    poll_at(&mut poller, &mut coordinator, 1010);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("old")].phase,
        Phase::Ended
    );
    poller.finish();
}

#[test]
fn token_change_during_poll_is_incomplete() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let token = token_file(dir.path());
    let config = host(
        &format!("http://{}", listener.local_addr().unwrap()),
        &token,
        "/cfg",
    );
    let (received_tx, received_rx) = std::sync::mpsc::channel();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0; 4096];
        assert!(stream.read(&mut buffer).unwrap() > 0);
        received_tx.send(()).unwrap();
        reply_rx.recv().unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]")
            .unwrap();
    });
    let poll = std::thread::spawn(move || poll_all(config.only_forgejo().unwrap()));
    received_rx.recv().unwrap();
    std::fs::write(&token, "changed").unwrap();
    reply_tx.send(()).unwrap();
    assert!(poll.join().unwrap().is_err());
    server.join().unwrap();
}

// r[verify ci.poll-withdrawal]
#[test]
fn missing_waiting_handle_cancels_only_queued_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&["gone", "kept", "running"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    coordinator
        .place_ci_jobs(&poll(), 0, FORGET_AFTER_MS)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("running"))
        .unwrap()
        .phase = Phase::Running;
    *fake.handles.lock().unwrap() = vec!["kept".into()];
    coordinator
        .place_ci_jobs(&poll(), 1, FORGET_AFTER_MS)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("gone")].phase,
        Phase::Ended
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("kept")].phase,
        Phase::Queued
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("running")].phase,
        Phase::Running
    );
    assert!(!coordinator
        .state
        .ledger
        .waiting_ids()
        .contains(&JobId::new(ci_job_id("gone"))));
}

// r[verify ci.poll-requeue]
#[test]
fn stale_omission_can_requeue_after_restart_but_manual_cancel_cannot() {
    let dir = root();
    let fake = FakeForgejo::start(&["expired"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    let mut coordinator = open(dir.path(), config.clone());
    coordinator.place_ci_jobs(&poll(), 1, 1000).unwrap();
    *fake.handles.lock().unwrap() = ["kept", "omitted", "expired", "manual"]
        .map(str::to_owned)
        .to_vec();
    coordinator.place_ci_jobs(&poll(), 2, 1000).unwrap();
    let manual = ci_job_id("manual");
    coordinator.cancel(&manual, 2).unwrap();
    *fake.handles.lock().unwrap() = vec!["kept".into(), "omitted".into()];
    coordinator.place_ci_jobs(&poll(), 1000, 1000).unwrap();
    *fake.handles.lock().unwrap() = vec!["kept".into(), "manual".into()];
    coordinator.place_ci_jobs(&poll(), 1002, 1000).unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("omitted")].phase,
        Phase::Ended
    );
    assert!(!coordinator.state.ci_handles.contains_key("expired"));
    drop(coordinator);
    let mut coordinator = open(dir.path(), config.clone());
    *fake.handles.lock().unwrap() = ["kept", "omitted", "expired", "manual"]
        .map(str::to_owned)
        .to_vec();
    for now in 1003..1005 {
        coordinator.place_ci_jobs(&poll(), now, 1000).unwrap();
    }
    let queued = coordinator.state.ledger.waiting_ids();
    assert_eq!(queued.len(), 3);
    for handle in ["kept", "omitted", "expired"] {
        let id = ci_job_id(handle);
        assert!(queued.contains(&JobId::new(&id)));
        assert_eq!(coordinator.state.jobs[&id].phase, Phase::Queued);
        assert!(coordinator.state.jobs[&id].outcome.is_none());
    }
    assert_eq!(coordinator.state.jobs[&manual].phase, Phase::Ended);
}

// r[verify ci.poll-requeue]
#[test]
fn stale_omission_requeues_after_ended_job_retention_with_handle_still_recorded() {
    let dir = root();
    let fake = FakeForgejo::start(&["omitted", "manual"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let poll = || poll_all(config.only_forgejo().unwrap()).unwrap().0;
    let mut coordinator = open(dir.path(), config.clone());
    coordinator.place_ci_jobs(&poll(), 1, 1000).unwrap();
    coordinator.cancel(&ci_job_id("manual"), 2).unwrap();
    fake.handles.lock().unwrap().clear();
    coordinator.place_ci_jobs(&poll(), 3, 1000).unwrap();
    assert_eq!(coordinator.state.forget_ended_beyond(0, None), 2);
    assert_eq!(coordinator.state.ci_handles.len(), 2);
    assert_eq!(coordinator.state.jobs.len(), 0);
    coordinator
        .store
        .save_as(&coordinator.state, "retention_test")
        .unwrap();
    drop(coordinator);

    let mut coordinator = open(dir.path(), config.clone());
    *fake.handles.lock().unwrap() = ["omitted", "manual"].map(str::to_owned).to_vec();
    coordinator.place_ci_jobs(&poll(), 4, 1000).unwrap();
    assert_eq!(
        coordinator.state.ledger.waiting_ids(),
        [JobId::new(ci_job_id("omitted"))]
    );
    assert_eq!(coordinator.state.jobs.len(), 1);
}

#[test]
fn an_expired_manually_cancelled_handle_is_not_run_again() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 0, 1000)
        .unwrap();
    coordinator.cancel(&ci_job_id("h-1"), 1).unwrap();
    coordinator.place_ci_jobs(&[], 999, 1000).unwrap();
    assert!(coordinator.state.ci_handles.contains_key("h-1"));
    coordinator.place_ci_jobs(&[], 1000, 1000).unwrap();
    assert!(coordinator.state.ci_handles.is_empty());
    // Seen again, the handle is recorded again; its job id exists, so nothing is queued twice.
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h-1"]), 1001, 1000)
        .unwrap()
        .is_none());
    assert_eq!(coordinator.state.ci_handles["h-1"].last_seen_ms, 1001);
    assert_eq!(coordinator.state.jobs.len(), 1);
    assert!(coordinator.state.ledger.waiting_ids().is_empty());
}

#[test]
fn a_handle_that_cannot_be_queued_is_reported_and_does_not_hold_up_the_others() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let problem = coordinator
        .place_ci_jobs(&waiting(&["-bad", "good", "a b"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(problem.to_string().contains("opaque token"), "{problem}");
    assert!(coordinator.state.ci_handles.contains_key("good"));
    assert_eq!(coordinator.state.ci_handles.len(), 1);
    assert!(!coordinator.state.jobs.contains_key(&ci_job_id("-bad")));

    // A host that can never fit the default profile refuses the job and records nothing.
    let mut text = HOST.replace("[0,1,2,3]", "[0,1]");
    text.push_str(
        "[forges.forgejo]\nkind = 'forgejo'\napi_url = \"u\"\nrepositories = [\"owner/repo\"]\ntoken_file = \"/t\"\n",
    );
    let other = root();
    let mut tight = open(other.path(), HostConfig::parse(&text).unwrap());
    let problem = tight
        .place_ci_jobs(&waiting(&["big"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .unwrap();
    assert!(
        problem.to_string().contains("more than the host can give"),
        "{problem}"
    );
    assert!(tight.state.ci_handles.is_empty() && tight.state.jobs.is_empty());
}

#[test]
fn pool_forgejo_named_registration_poll_needs_only_the_token() {
    let dir = root();
    let fake = FakeForgejo::start(&["waiting"]);
    let mut config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let forge = config.forgejo_mut("forgejo").unwrap();
    forge.registration_file = dir.path().join("absent").display().to_string();
    forge.registration_secret = Some("ci-card".into());
    let (jobs, complete) = poll_all(forge).unwrap();
    assert!(complete);
    assert_eq!(jobs[0].1.handle, "waiting");
}

#[test]
fn without_a_forgejo_table_a_poll_places_nothing() {
    let dir = root();
    let mut coordinator = open(dir.path(), HostConfig::parse(HOST).unwrap());
    assert!(coordinator
        .place_ci_jobs(&waiting(&["h"]), 0, FORGET_AFTER_MS)
        .unwrap()
        .is_none());
    assert!(coordinator.state.jobs.is_empty() && coordinator.state.ci_handles.is_empty());
    let mut poller = CiPoller::default();
    poll_at(&mut poller, &mut coordinator, 0);
    poller.finish();
}
