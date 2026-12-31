#[test]
fn foreground_window_covers_delayed_submit_replay_and_last_renewal() {
    use crate::client::with_lease_window;
    use std::time::Duration;
    use wrq_manager::{Manager, Request, SqliteStore, Submission};

    std::env::set_var("WRQ_RECONNECT_SECS", "1200");
    std::env::set_var("WRQ_CALL_SECS", "120");
    std::env::set_var("WRQ_POLL_MS", "500");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.path().join("compose.yml"),
        "services: {job: {image: alpine}}\n",
    )
    .unwrap();
    let submission = with_lease_window(Submission {
        id: "gate-test".into(),
        source: crate::source::identify(dir.path()).unwrap().1,
        job_file: "[jobs.gate]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'".into(),
        name: "gate".into(),
        args: vec![],
        archive: crate::source::package(dir.path(), 1024 * 1024).unwrap().archive,
        lease: Some("secret".into()),
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: None,
        expect_source_sha256: None,
    }).unwrap();
    check_lease_window_serialization(&submission);
    let worktree = submission.source.worktree.clone();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        660_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission);
    coordinator.handle(&submit, 1).unwrap();

    // The lease clock starts before the successful submit reply. Spend nearly the
    // 630 s submit allowance before replay, then exercise the renewal boundary.
    let submit_reply = 629_999;
    let replay_finished = submit_reply + 119_999;
    let first_failed = replay_finished + 120_000;
    let last_started = first_failed + 1_200_000 - 1;
    let last_arrived = last_started + 120_000;
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let serving = std::thread::spawn(move || {
        let next = || {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        next()
            .respond(wrq_runner::test_http::Response::empty(504))
            .unwrap();
        let request = next();
        assert!(
            !coordinator
                .expired(last_arrived)
                .contains(&"gate-test".into()),
            "lease would cancel the job before its final renewal arrives"
        );
        assert!(request
            .url()
            .starts_with("/api/v1/client/lease?id=gate-test"));
        let mut wait = Request::new("wait");
        wait.id = Some("gate-test".into());
        wait.lease = Some("secret".into());
        let reply = coordinator.handle(&wait, last_arrived).unwrap();
        assert_eq!(reply.jobs[0].phase, wrq_runner::Phase::Queued);
        assert!(coordinator.expired(last_arrived + 660_000).is_empty());
        request
            .respond(wrq_runner::test_http::Response::from_string(
                r#"{"renewed":true}"#,
            ))
            .unwrap();
    });
    let guard = crate::lease::LeaseGuard::start(
        base,
        "gate-test".into(),
        worktree,
        "secret".into(),
        Duration::from_millis(20),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    serving.join().unwrap();
    guard.finish().unwrap();
}

fn check_lease_window_serialization(submission: &wrq_manager::Submission) {
    assert_eq!(submission.lease_window_ms, Some(2_191_000));
    std::env::set_var("WRQ_POLL_MS", u64::MAX.to_string());
    let saturated = crate::client::with_lease_window(submission.clone()).unwrap();
    assert_eq!(saturated.lease_window_ms, Some(u64::MAX));
    std::env::set_var("WRQ_POLL_MS", "500");
}
