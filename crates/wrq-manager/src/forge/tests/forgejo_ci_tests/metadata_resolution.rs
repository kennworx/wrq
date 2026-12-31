#[test]
fn metadata_failure_keeps_the_job_and_retries() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, status, body) in [
            ("/repositories/42", "404 Not Found", "{}"),
            (
                "/repositories/42",
                "200 OK",
                r#"{"id":42,"full_name":"team/demo"}"#,
            ),
            (
                "/repos/team/demo/actions/runs/99",
                "200 OK",
                r#"{"id":99,"repository":{"id":42},"trigger_user":{"id":3,"login":"pusher"},"event":"push","head_commit":{"author":{"login":"commit-author"}},"workflow_id":"checks.yml","commit_sha":"3a4b5c6d01234567","index_in_repo":2739,"prettyref":"main","title":"change","html_url":"https://git.example.test/team/demo/actions/runs/2739"}"#,
            ),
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
    let config = host(&url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config.clone());
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    jobs[0].1.run_id = 99;
    jobs[0].1.name = "gate".into();
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let job = &coordinator.state.jobs[&ci_job_id("h")];
    let source = job.forgejo.clone().unwrap();
    assert_eq!(source.project, "repo-42");
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    assert!(!source.resolved_repository);
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    let json = serde_json::to_value(&source).unwrap();
    assert_eq!(json["actor"], "pusher");
    assert_eq!(json["event"], "push");
    assert_eq!(source.project, "team/demo");
    assert_eq!(source.commit.as_deref(), Some("3a4b5c6d"));
    assert_eq!(source.run, Some(2739));
    assert_eq!(source.r#ref.as_deref(), Some("main"));
    assert!(source.run_url.unwrap().ends_with("/runs/2739"));
    assert_eq!(source.title.as_deref(), Some("change"));
    assert_eq!(source.workflow_id.as_deref(), Some("checks.yml"));
    server.join().unwrap();
}

#[test]
fn run_trigger_requires_matching_run_and_a_real_user() {
    use serde_json::json;
    for (run_id, repo_id, event, schedule, user, expected_event) in [
        (
            99,
            2,
            "schedule",
            0,
            json!({"id":3,"login":"owner"}),
            Some("schedule"),
        ),
        (
            99,
            2,
            "push",
            1,
            json!({"id":3,"login":"owner"}),
            Some("schedule"),
        ),
        (
            99,
            2,
            "workflow_dispatch",
            0,
            json!(null),
            Some("workflow_dispatch"),
        ),
        (
            99,
            2,
            "push",
            0,
            json!({"id":-1,"login":"ghost"}),
            Some("push"),
        ),
        (99, 2, "push", 0, json!({"id":3,"login":""}), Some("push")),
        (
            99,
            2,
            "push",
            0,
            json!({"id":3,"login":"bad\nlogin"}),
            Some("push"),
        ),
        (99, 2, "", 0, json!({"id":3,"login":"owner"}), None),
        (
            99,
            2,
            "bad\nevent",
            0,
            json!({"id":3,"login":"owner"}),
            None,
        ),
        (100, 2, "push", 0, json!({"id":3,"login":"owner"}), None),
        (99, 3, "push", 0, json!({"id":3,"login":"owner"}), None),
    ] {
        let mut source = crate::http_tests::forgejo_source();
        assert_eq!((source.run_id, source.repo_id), (99, 2));
        crate::forgejo_ci::record_run_trigger(
            &mut source,
            &json!({
                "id": run_id, "repository": {"id":repo_id}, "event":event,
                "ScheduleID": schedule, "trigger_user": user,
                "trigger_event": if schedule > 0 { "schedule" } else { "" },
                "event_payload": {"sender":{"id":3,"login":"owner"}},
            }),
        );
        assert_eq!(source.event.as_deref(), expected_event);
        assert_eq!(source.actor, None);
    }
}

#[test]
fn waiting_ci_uses_enriched_workflow_then_freezes_it_at_admission() {
    use crate::run_figures::{FiguresKey, RunFigures};
    use crate::sample_store::SampleStore;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for body in [
            r#"{"id":42,"full_name":"owner/repo"}"#,
            r#"{"workflow_id":"checks.yml"}"#,
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).unwrap() > 0);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut config = HostConfig::parse("[cpus]\ngeneral=[0,1,2,3]\ntla=[]\n[memory]\ntotal='20GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\n").unwrap();
    config.forges = host(&url, &token_file(dir.path()), "/cfg").forges;
    let mut coordinator = open(dir.path(), config.clone());
    let mut jobs = waiting(&["h", "h2"]);
    for (_, job) in &mut jobs {
        job.repo_id = 42;
        job.run_id = 99;
        job.name = "gate".into();
    }
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("h");
    let source = coordinator.state.jobs[&id].forgejo.clone().unwrap();
    assert!(coordinator.state.jobs[&id].figures_key().is_none());
    let source = crate::forgejo_ci::resolve(config.only_forgejo().unwrap(), source);
    server.join().unwrap();
    for handle in ["h", "h2"] {
        coordinator
            .state
            .jobs
            .get_mut(&ci_job_id(handle))
            .unwrap()
            .forgejo = Some(source.clone());
    }
    let key = FiguresKey::Ci {
        repo_id: 42,
        workflow: "checks.yml".into(),
        job: "gate".into(),
    };
    let figures = RunFigures {
        cpu_mean: 0.2,
        cpu_median: 0.2,
        cpu_p90: 0.2,
        cpu_peak: 0.2,
        memory_peak: 0,
        throttled_usec: 0,
        contended_share: None,
        frozen_usec: 0,
        memory_summed: false,
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for n in 0..3 {
            store
                .save_figures(&format!("ci-old-{n}"), 0, Some(&key), "passed", n, &figures)
                .unwrap();
        }
    }
    crate::admission_cpu::refresh_running(&mut coordinator, 100_000);
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator
        .state
        .jobs
        .get_mut(&admission.id.to_string())
        .unwrap();
    job.record_admission(&admission, None, None);
    job.forgejo.as_mut().unwrap().workflow_id = Some("later.yml".into());
    assert_eq!(job.figures_key(), Some(key));
    assert!(
        coordinator.state.ledger.admit_next().is_some(),
        "both measured CI jobs fit"
    );
}

#[test]
fn repository_scope_refusal_is_logged_once_and_visible_in_status() {
    for missing in [true, false] {
        let dir = root();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 2048];
                assert!(stream.read(&mut request).unwrap() > 0);
                let (status, body) = if missing {
                    (
                        "403 Forbidden",
                        r#"{"message":"token does not have at least one of required scope(s): [read:repository]"}"#,
                    )
                } else {
                    ("200 OK", r#"{"id":42,"full_name":"owner/repo"}"#)
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let config = host(&url, &token_file(dir.path()), "/cfg");
        let mut coordinator = open(dir.path(), config.clone());
        let mut jobs = waiting(&["a", "b", "c"]);
        for job in &mut jobs {
            job.1.repo_id = 42;
        }
        coordinator
            .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
            .unwrap();
        let mut poller = CiPoller::default();
        let mut lines = Vec::new();
        for (i, (_, job)) in jobs.iter().enumerate() {
            let source = coordinator.state.jobs[&ci_job_id(&job.handle)]
                .forgejo
                .clone()
                .unwrap();
            let (source, result) =
                crate::forgejo_ci::resolve_observed(config.only_forgejo().unwrap(), source);
            if missing {
                assert_eq!(source.project, "repo-42");
            }
            if let Some(line) = poller.record_repository_result(&mut coordinator, result) {
                lines.push(line);
            }
            let status = coordinator
                .handle(&crate::Request::new("status"), i as u64)
                .unwrap();
            let expected = if missing {
                "HTTP 403: token lacks read:repository: CI project names rely on one-job logs"
            } else {
                "ok"
            };
            assert_eq!(status.forgejo_status.as_deref(), Some(expected));
            let wire = serde_json::to_value(&status).unwrap();
            let generated: wrq_api::types::ClientStatus = serde_json::from_value(wire).unwrap();
            assert_eq!(generated.forgejo_status.as_deref(), Some(expected));
        }
        assert_eq!(lines.len(), usize::from(missing));
        if missing {
            assert!(lines[0].contains("HTTP 403") && lines[0].contains("read:repository"));
        }
        server.join().unwrap();
    }
}

#[test]
fn poller_publishes_observed_scope_refusal() {
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        assert!(stream.read(&mut request).unwrap() > 0);
        let body = r#"{"message":"token does not have at least one of required scope(s): [read:repository]"}"#;
        write!(
            stream,
            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["one"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 1);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
    resolve_at(&mut poller, &mut coordinator, 1);
    assert_eq!(
        coordinator
            .handle(&crate::Request::new("status"), 1)
            .unwrap()
            .forgejo_status
            .as_deref(),
        Some("HTTP 403: token lacks read:repository: CI project names rely on one-job logs")
    );
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("one")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "repo-42"
    );
    server.join().unwrap();
}

#[test]
fn resolved_metadata_survives_failed_save_then_runner_stop() {
    use crate::Store;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        assert!(stream.read(&mut request).unwrap() > 0);
        let body = r#"{"id":42,"full_name":"team/demo"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut coordinator = open(dir.path(), host(&url, &token_file(dir.path()), "/cfg"));
    let mut jobs = waiting(&["h"]);
    jobs[0].1.repo_id = 42;
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 1);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(start.elapsed() < Duration::from_secs(4));
        std::thread::yield_now();
    }
    resolve_at(&mut poller, &mut coordinator, 1);
    server.join().unwrap();
    assert_eq!(
        coordinator.state.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "team/demo"
    );
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    crate::drain::drain(
        &mut coordinator,
        std::collections::BTreeMap::new(),
        Duration::ZERO,
        |_| Ok(()),
        |_, _, _| Ok(()),
    )
    .unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(
        saved.jobs[&ci_job_id("h")]
            .forgejo
            .as_ref()
            .unwrap()
            .project,
        "team/demo"
    );
}

#[test]
fn forge_branch_requires_a_matching_push_with_a_full_branch_ref() {
    for (event, payload, pretty, expected) in [
        ("push", r#"{"ref":"refs/heads/main"}"#, "main", Some("main")),
        ("push", r#"{"ref":"refs/tags/main"}"#, "main", None),
        ("push", r#"{"ref":"refs/heads/other"}"#, "main", None),
        ("push", r#"{"ref":"refs/heads/"}"#, "", None),
        ("push", "invalid", "main", None),
        ("pull_request", r#"{"ref":"refs/heads/main"}"#, "main", None),
    ] {
        let mut source = crate::http_tests::forgejo_source();
        crate::forgejo_ci::record_run_trigger(
            &mut source,
            &serde_json::json!({
                "id": 99, "repository": {"id": 2}, "event": event,
                "prettyref": pretty, "event_payload": payload
            }),
        );
        assert!(source.branch_checked, "{event} {payload}");
        assert_eq!(source.branch.as_deref(), expected, "{event} {payload}");
    }
}

#[test]
fn queued_legacy_forge_run_verifies_its_branch_after_restart() {
    use crate::Store as _;
    let dir = root();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(host(&url, &token_file(dir.path()), "/cfg"));
    let mut coordinator = open_pool(dir.path(), pool.clone());
    coordinator
        .place_ci_jobs(&waiting(&["legacy"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("legacy");
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.forgejo = Some(crate::http_tests::forgejo_source());
    // Previous builds saved the run and display ref, but not a verified branch.
    job.forgejo_trigger_pending = false;
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);

    pool.hosts.get_mut("0").unwrap().accept = Some(wrq_core::PoolAccept {
        branches: Some(vec!["main".into()]),
        ..Default::default()
    });
    let mut coordinator = open_pool(dir.path(), pool);
    let waiting = coordinator.state.pool.as_ref().unwrap();
    assert_eq!(
        waiting.waiting_reason("0", &JobId::new(&id)).as_deref(),
        Some("not accepted by accept.branches")
    );
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 2048];
        let size = stream.read(&mut request).unwrap();
        assert!(String::from_utf8_lossy(&request[..size])
            .starts_with("GET /repos/team/demo/actions/runs/99 "));
        let body = r#"{"id":99,"repository":{"id":2},"event":"push","prettyref":"main","event_payload":"{\"ref\":\"refs/heads/main\"}"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut poller = CiPoller::default();
    resolve_at(&mut poller, &mut coordinator, 2);
    let start = Instant::now();
    while !poller.resolution_finished() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "legacy run lookup did not finish"
        );
        std::thread::yield_now();
    }
    resolve_at(&mut poller, &mut coordinator, 2);
    server.join().unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    let source = saved.jobs[&id].forgejo.as_ref().unwrap();
    assert_eq!(source.run, Some(2739));
    assert!(source.branch_checked);
    assert_eq!(source.branch.as_deref(), Some("main"));
    let mut pool = saved.pool.unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new(id)
    );
}
