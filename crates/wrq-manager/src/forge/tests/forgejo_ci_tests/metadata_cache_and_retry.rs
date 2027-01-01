#[test]
fn poller_retries_and_reuses_resolved_metadata() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (status, body) in [
            ("404 Not Found", "{}"),
            ("200 OK", r#"{"id":42,"full_name":"team/demo"}"#),
            (
                "200 OK",
                r#"{"id":99,"repository":{"id":42},"trigger_user":{"id":3,"login":"pusher"},"event":"push","event_payload":"{\"ref\":\"refs/heads/main\"}","commit_sha":"3a4b5c6d01234567","index_in_repo":2739,"prettyref":"main","title":"change","html_url":"https://git.example.test/team/demo/actions/runs/2739"}"#,
            ),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let mut value = serde_json::to_value(pool).unwrap();
    value["hosts"]["0"]["accept"] = serde_json::json!({
        "repositories": ["team/demo"], "actors": ["pusher"], "branches": ["main"],
        "jobs": ["gate"], "events": ["push"]
    });
    let mut pool: wrq_core::Pool = serde_json::from_value(value).unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = open_pool(dir.path(), pool);
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let saved = serde_json::to_value(coordinator.state.pool.as_ref().unwrap()).unwrap();
    let queued_source = &saved["waiting"][0]["source"];
    assert_eq!(queued_source["project"], "owner/repo");
    assert_eq!(queued_source["forge"]["forge"], "forgejo");
    assert_eq!(queued_source["forge"]["repository"], "owner/repo");
    assert!(queued_source["forge"]["actor"].is_null());
    assert!(coordinator
        .state
        .pool
        .clone()
        .unwrap()
        .admit_next(|_| true)
        .is_none());
    let mut poller = CiPoller::default();
    let wait = |poller: &CiPoller| {
        let start = Instant::now();
        while !poller.resolution_finished() {
            assert!(start.elapsed() < Duration::from_secs(4));
            std::thread::yield_now();
        }
    };
    resolve_at(&mut poller, &mut coordinator, 1);
    wait(&poller);
    resolve_at(&mut poller, &mut coordinator, 1);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "repo-42"
    );
    resolve_at(&mut poller, &mut coordinator, 1001);
    wait(&poller);
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("h"))
        .unwrap()
        .fault = Some("pending".into());
    coordinator.unsaved = true;
    resolve_at(&mut poller, &mut coordinator, 1001);
    assert!(!coordinator.unsaved);
    assert_eq!(saved_fault(&coordinator).as_deref(), Some("pending"));
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .run,
        Some(2739)
    );
    let source = coordinator.state.jobs[&ci_job_id("h")]
        .forgejo
        .as_ref()
        .unwrap();
    assert_eq!(source.actor.as_deref(), Some("pusher"));
    assert_eq!(source.event.as_deref(), Some("push"));
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let pool = serde_json::to_value(saved.pool.unwrap()).unwrap();
    let forge = &pool["waiting"][0]["source"]["forge"];
    assert_eq!(forge["repository"], "team/demo");
    assert_eq!(forge["actor"], "pusher");
    assert_eq!(forge["event"], "push");
    assert_eq!(forge["ref"], "main");
    let mut eligible = coordinator.state.pool.clone().unwrap();
    assert_eq!(
        eligible.admit_next(|_| true).unwrap().admission.id,
        JobId::new(ci_job_id("h"))
    );
    server.join().unwrap();
    jobs[0].1.handle = "h2".into();
    coordinator
        .place_ci_jobs(&jobs, 2, FORGET_AFTER_MS)
        .unwrap();
    // This handle settles before its first metadata turn, after the run was cached.
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("h2"))
        .unwrap()
        .phase = Phase::Ended;
    resolve_at(&mut poller, &mut coordinator, 2001);
    wait(&poller);
    resolve_at(&mut poller, &mut coordinator, 2001);
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h2")]
            .forgejo
            .as_ref()
            .unwrap()
            .run,
        Some(2739)
    );
    let job = &coordinator.state.jobs[&ci_job_id("h2")];
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let source = saved.jobs[&job.id].forgejo.as_ref().unwrap();
    assert_eq!(source.actor.as_deref(), Some("pusher"));
    assert_eq!(source.event.as_deref(), Some("push"));
    let base = job
        .ci
        .as_ref()
        .unwrap()
        .config("0", "net", ("ci-j", "r1", "host"), None)
        .unwrap();
    let config = crate::forgejo_job::with_source_labels(
        &base,
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
    )
    .unwrap();
    assert!(config.contains("wrq.source.project=team/demo"));
    assert!(config.contains("wrq.source.commit=3a4b5c6d"));
    assert!(config.contains("wrq.source.run=2739"));
    assert!(config.contains("wrq.name=gate"));
    poller.finish();
}

fn saved_fault(coordinator: &Manager<SqliteStore>) -> Option<String> {
    crate::Store::load(&coordinator.store)
        .unwrap()
        .unwrap()
        .jobs[&ci_job_id("h")]
        .fault
        .clone()
}

#[test]
fn pending_lookup_does_not_delay_one_job_config() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0; 2048];
        assert!(stream.read(&mut bytes).unwrap() > 0);
        ready_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
    });
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let mut config = host(
        &url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    config.forgejo_mut("forgejo").unwrap().registration_file =
        registration.to_string_lossy().into_owned();
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["pending"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 1);
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("pending")];
    let request = job.ci.as_ref().unwrap();
    let registration = Registration::read(&request.registration_file).unwrap();
    crate::forgejo_ci::prepare_with_source(
        request,
        &registration,
        &[0],
        "net",
        ("ci-j", "r1", "host"),
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
        None,
    )
    .unwrap();
    let config = std::fs::read_to_string(&request.config_file).unwrap();
    assert!(config.contains("wrq.source.project=repo-42"));
    assert!(config.contains("wrq.source.repo_id=42"));
    assert!(config.contains("wrq.name=gate"));
    let mut known = request.clone();
    known.workflow_id = Some("checks.yml".into());
    crate::forgejo_ci::prepare_with_source(
        &known,
        &registration,
        &[0],
        "net",
        ("ci-j", "r1", "host"),
        job.forgejo
            .as_ref()
            .map(|source| (source, job.name.as_str())),
        None,
    )
    .unwrap();
    assert!(std::fs::read_to_string(&known.config_file)
        .unwrap()
        .contains("wrq.source.workflow=checks.yml"));
    release_tx.send(()).unwrap();
    server.join().unwrap();
    poller.finish();
}

#[test]
fn metadata_lookup_resumes_after_an_idle_scan_and_wraps_to_earlier_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    *fake.repository.lock().unwrap() = Some("owner/repo");
    let mut coordinator = open(dir.path(), host(&fake.url, &token_file(dir.path()), "/cfg"));
    let (wake, ready) = std::sync::mpsc::channel();
    coordinator.background_wake = Some(wake);
    let mut poller = CiPoller::default();
    let mut handles = ["first", "second"];
    handles.sort_by_key(|h| std::cmp::Reverse(ci_job_id(h)));
    for (time, handle) in [1, 3001].into_iter().zip(handles) {
        resolve_at(&mut poller, &mut coordinator, time);
        resolve_at(&mut poller, &mut coordinator, time + 1000);
        let mut jobs = waiting(&[handle]);
        jobs[0].1.repo_id = 42;
        coordinator
            .place_ci_jobs(&jobs, time + 1001, FORGET_AFTER_MS)
            .unwrap();
        resolve_at(&mut poller, &mut coordinator, time + 2000);
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        resolve_at(&mut poller, &mut coordinator, time + 2000);
        let source = coordinator.state.jobs[&ci_job_id(handle)]
            .forgejo
            .as_ref()
            .unwrap();
        assert!(source.resolved_repository);
        assert_eq!(source.project, "owner/repo");
    }
    poller.finish();
}

#[test]
fn resolver_skips_ended_jobs_with_missing_metadata() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config);
    let mut jobs = waiting(&["ended"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut(&ci_job_id("ended"))
        .unwrap()
        .phase = Phase::Ended;
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 1);
    poller.finish();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn an_uncached_ended_run_gets_one_final_metadata_attempt() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, status, body) in [
            (
                "/repositories/42",
                "200 OK",
                r#"{"id":42,"full_name":"owner/repo"}"#,
            ),
            ("/repos/owner/repo/actions/runs/99", "404 Not Found", "{}"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let count = stream.read(&mut request).unwrap();
            assert!(String::from_utf8_lossy(&request[..count]).starts_with(&format!("GET {path} ")));
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["short"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("short");
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    assert!(saved.jobs[&id].forgejo_trigger_pending);
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 1);
    let deadline = Instant::now() + Duration::from_secs(4);
    while !poller.resolution_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    resolve_at(&mut poller, &mut coordinator, 1);
    server.join().unwrap();
    let saved = crate::Store::load(&coordinator.store).unwrap().unwrap();
    let job = &saved.jobs[&id];
    assert_eq!(job.phase, Phase::Ended);
    assert!(!job.forgejo_trigger_pending);
    assert_eq!(job.forgejo.as_ref().unwrap().actor, None);
}
