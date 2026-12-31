// r[verify api.replay-cursor]
#[test]
fn client_wait_and_replay_support_bounded_record_cursors() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(7));
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n".into();
    });
    let large = "€".repeat(100_000);
    log(
        &fixture,
        &[(1, "Stdout", &large, true), (3, "Stderr", "tail", true)],
        true,
    );
    let request = wrq_api::client::wrq::client_wait::request(
        &format!("http://{}", fixture.address),
        &wrq_api::client::wrq::client_wait::Request {
            id: Some("job-1".into()),
        },
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let generated = runtime
        .block_on(wrq_api::client::wrq::client_wait::send(
            &GeneratedHttp,
            &format!("http://{}", fixture.address),
            &wrq_api::client::wrq::client_wait::Request {
                id: Some("job-1".into()),
            },
        ))
        .unwrap();
    assert_eq!(generated.exit_code, Some(7));
    let (status, wait) = fixture.get(request.uri().path_and_query().unwrap().as_str());
    assert_eq!(status, 200);
    assert_eq!(wait["ended"], true);
    assert_eq!(wait["exit_code"], 7);
    assert_eq!(wait["outcome"], serde_json::json!({"Failed": 7}));
    let _: wrq_api::types::ClientWaitResult = serde_json::from_value(wait).unwrap();
    let (_, initial) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(
        initial["wait_job"]["job"]["outcome"],
        serde_json::json!({"Failed":7})
    );
    assert_eq!(initial["wait_job"]["job"]["job_file"], "");
    assert_eq!(
        initial["wait_job"]["job"]["original_selection"]["name"],
        "gate"
    );
    assert_eq!(initial["phase"], "ended");
    assert_eq!(initial["more"], true);
    assert_eq!(initial["wait_job"]["main_service"], "job");
    let request = wrq_api::client::wrq::client_replay::request(
        &format!("http://{}", fixture.address),
        &wrq_api::client::wrq::client_replay::Request {
            id: Some("job-1".into()),
            seq: Some("1".into()),
            offset: Some("0".into()),
            attempt: None,
        },
    )
    .unwrap();
    let generated = runtime
        .block_on(wrq_api::client::wrq::client_replay::send(
            &GeneratedHttp,
            &format!("http://{}", fixture.address),
            &wrq_api::client::wrq::client_replay::Request {
                id: Some("job-1".into()),
                seq: Some("1".into()),
                offset: Some("0".into()),
                attempt: None,
            },
        ))
        .unwrap();
    assert_eq!(generated.next.seq, 1);
    let (status, first) = fixture.get(request.uri().path_and_query().unwrap().as_str());
    assert_eq!(status, 200);
    assert!(first.get("wait_job").is_none());
    let _: wrq_api::types::ClientReplay = serde_json::from_value(first.clone()).unwrap();
    let text = first["text"].as_str().unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(text.len(), 131_070);
    assert!(text.len() <= 131_072);
    assert!(text.len() < large.len());
    let seq = first["next"]["seq"].as_u64().unwrap();
    let offset = first["next"]["offset"].as_u64().unwrap();
    let (_, second) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={seq}&offset={offset}"
    ));
    let seq = second["next"]["seq"].as_u64().unwrap();
    let offset = second["next"]["offset"].as_u64().unwrap();
    let (_, third) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={seq}&offset={offset}"
    ));
    assert_eq!(second["more"], true);
    assert_eq!(third["more"], true);
    let tail_seq = third["next"]["seq"].as_u64().unwrap();
    let tail_offset = third["next"]["offset"].as_u64().unwrap();
    let (_, tail) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={tail_seq}&offset={tail_offset}"
    ));
    assert_eq!(tail["text"], "tail\n");
    assert_eq!(tail["more"], false);
    let joined = format!(
        "{text}{}{}",
        second["text"].as_str().unwrap(),
        third["text"].as_str().unwrap()
    );
    assert_eq!(joined, format!("{large}\n"));
    let (_, gap) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0");
    assert_eq!(gap["gap"], true);
    let (_, empty) = fixture.get("/api/v1/client/replay?id=job-1&seq=99&offset=0");
    assert_eq!(empty["text"], "");
    assert_eq!(empty["ended"], true);
    assert_eq!(empty["more"], false);
    assert_eq!(
        empty["wait_job"]["job"]["outcome"],
        serde_json::json!({"Failed":7})
    );
}

// r[verify api.replay-cursor]
#[test]
fn replay_batches_contiguous_same_stream_records_up_to_chunk_limit() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    log(
        &fixture,
        &[
            (1, "Stdout", "line-1", true),
            (2, "Stdout", "line-2", true),
            (3, "Stdout", "line-3", false),
            (4, "Stderr", "err-1", true),
            (6, "Stderr", "err-after-gap", true),
        ],
        true,
    );
    // Records 1..=3 share Stdout/job and contiguous sequences: batched into one reply.
    let (status, first) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(first["text"], "line-1\nline-2\nline-3");
    assert_eq!(first["stream"], "stdout");
    assert_eq!(first["next"]["seq"], 4);
    assert_eq!(first["more"], true);

    // Record 4 is Stderr; stops before record 6 because seq 5 is missing (gap).
    let (status, second) = fixture.get("/api/v1/client/replay?id=job-1&seq=4&offset=0");
    assert_eq!(status, 200);
    assert_eq!(second["text"], "err-1\n");
    assert_eq!(second["stream"], "stderr");
    assert_eq!(second["next"]["seq"], 5);
    assert_eq!(second["gap"], false);
    assert_eq!(second["more"], true);

    // Record 6 reports the gap and finishes the log.
    let (status, third) = fixture.get("/api/v1/client/replay?id=job-1&seq=5&offset=0");
    assert_eq!(status, 200);
    assert_eq!(third["text"], "err-after-gap\n");
    assert_eq!(third["gap"], true);
    assert_eq!(third["more"], false);
    assert_eq!(third["ended"], true);
}

// r[verify api.replay-completion]
#[test]
fn replay_phase_and_old_shape_compatibility() {
    let _fake = wrq_runner::MockEngine::install();
    for (phase, outcome, expected) in [
        (wrq_runner::Phase::Queued, None, "queued"),
        (wrq_runner::Phase::Running, None, "running"),
        (
            wrq_runner::Phase::Ended,
            Some(wrq_runner::Outcome::Passed),
            "ended",
        ),
    ] {
        let fixture = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = phase;
            job.outcome = outcome;
        });
        let (status, mut reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=1&offset=0");
        assert_eq!(status, 200);
        assert_eq!(reply["phase"], expected);
        assert_eq!(reply["more"], false);
        reply.as_object_mut().unwrap().remove("phase");
        reply.as_object_mut().unwrap().remove("more");
        let old: wrq_api::types::ClientReplay = serde_json::from_value(reply).unwrap();
        assert_eq!(old.phase, None);
        assert_eq!(old.more, None);
    }
}

#[test]
fn replay_omits_oversized_details_and_supplies_running_details() {
    let _fake = wrq_runner::MockEngine::install();
    let large = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.name = "x".repeat(70_000);
    });
    let (status, reply) = large.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], true);
    assert!(reply.get("wait_job").is_none());
    let running = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    let (status, reply) = running.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], false);
    assert!(reply.get("wait_job").is_some());
}

#[test]
fn client_wait_and_replay_report_log_errors() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt = Some(crate::AttemptStatus::from(
            &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
        ));
    });
    for path in [
        "/api/v1/client/wait?id=nope",
        "/api/v1/client/replay?id=nope&seq=0&offset=0",
    ] {
        assert_eq!(fixture.get(path).0, 404, "{path}");
    }
    let path = "/api/v1/client/replay?id=job-1&seq=1&offset=0";
    assert_eq!(fixture.get(path).0, 500);
    let expired = fixture.root.path().join("attempts/expired/job-1");
    std::fs::create_dir_all(expired.parent().unwrap()).unwrap();
    std::fs::write(&expired, "").unwrap();
    assert_eq!(fixture.get(path).0, 410);
    std::fs::remove_file(expired).unwrap();
    log(&fixture, &[(1, "Stdout", "€", false)], false);
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=1&offset=1")
            .0,
        400
    );
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=1&offset=99")
            .0,
        400
    );
}

#[test]
fn client_ended_verdict_is_bounded_and_checks_log_retention() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Oom);
        job.name = "test".into();
        job.job_file = "[jobs.test]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'".into();
        job.args = vec!["x".repeat(910_000)];
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        attempt.oom_reason = Some(format!("memory quota: {}", "€".repeat(200)));
        attempt.facts = Some(
            serde_json::from_value(serde_json::json!({
                "exit_status":null, "elapsed_ms":1, "cap_exhausted":false,
                "tla":{"errors":["first diagnostic", "x".repeat(100_000)], "out_of_memory":true}
            }))
            .unwrap(),
        );
        job.attempt = Some(attempt);
    });
    let lookup = || {
        let (status, _, body) = fixture.raw_with_headers(
            "GET",
            "/api/v1/client/replay?id=job-1&seq=0&offset=0",
            "wrq-verdict-only: 1\r\n",
        );
        assert!(body.len() < 4_096);
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        )
    };
    log(&fixture, &[(1, "Stdout", "not replayed", true)], true);
    let (status, reply) = lookup();
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], true);
    assert_eq!(reply["exit_code"], 137);
    assert_eq!(reply["text"], "");
    assert_eq!(reply["wait_job"]["job"]["outcome"], "Oom");
    assert!(reply["wait_job"]["job"].get("original_selection").is_none());
    let reason = reply["wait_job"]["job"]["attempt"]["oom_reason"]
        .as_str()
        .unwrap();
    assert!(reason.starts_with("memory quota: ") && reason.ends_with('…') && reason.len() <= 512);
    assert_eq!(
        reply["wait_job"]["job"]["attempt"]["facts"]["tla"]["errors"],
        serde_json::json!(["first diagnostic"])
    );
    wrq_runner::delete_attempt_from_db(&fixture.root.path().join("attempts"), "job-1").unwrap();
    let (status, reply) = lookup();
    assert_eq!(status, 500);
    assert_eq!(reply["code"], 70);
    let expired = fixture.root.path().join("attempts/expired/job-1");
    std::fs::create_dir_all(expired.parent().unwrap()).unwrap();
    std::fs::write(expired, "").unwrap();
    log(&fixture, &[(1, "Stdout", "not replayed", true)], true);
    let (status, reply) = lookup();
    assert_eq!(status, 200);
    assert_eq!(reply["exit_code"], 137);
    assert_eq!(reply["stream"], "marker");
    assert!(reply["text"].as_str().unwrap().contains("logs expired"));
}

// r[verify api.lease-renewal]
#[test]
fn client_lease_renewal_uses_the_exec_grace_and_ownership_rules() {
    use crate::Store as _;
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.source.worktree = "/owner".into();
    crate::fixtures::submit(&mut coordinator, submission, crate::service::now()).unwrap();
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let saved_deadline = coordinator.state.jobs.get("leased").unwrap().lease_until;
    let old = crate::service::now() + 5_000;
    coordinator.lease_deadlines.renew_until(
        "leased",
        "secret",
        wrq_core::UnixMillis::from_millis(old),
    );
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let address = http.address();
    for (secret, worktree, expected) in [
        (None, "/owner", 400),
        (Some("wrong"), "/owner", 400),
        (Some("secret"), "/other", 400),
        (Some("secret"), "/owner", 200),
    ] {
        let generated = wrq_api::client::wrq::client_lease::request(
            &format!("http://{address}"),
            &wrq_api::client::wrq::client_lease::Request {
                id: Some("leased".into()),
                worktree: Some(worktree.into()),
                x_wrq_lease: secret.map(str::to_owned),
            },
        )
        .unwrap();
        assert!(secret.is_none_or(|value| !generated.uri().to_string().contains(value)));
        let client = std::thread::spawn(move || {
            let mut call = ureq::post(&generated.uri().to_string());
            if let Some(value) = generated.headers().get("x-wrq-lease") {
                call = call.set("X-Wrq-Lease", value.to_str().unwrap());
            }
            match call.call() {
                Ok(response) | Err(ureq::Error::Status(_, response)) => {
                    let status = response.status();
                    (status, response.into_string().unwrap())
                }
                Err(error) => panic!("{error}"),
            }
        });
        while !client.is_finished() {
            http.poll(&mut coordinator).unwrap();
            wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
        }
        let (status, body) = client.join().unwrap();
        assert_eq!(status, expected);
        if expected == 200 {
            let reply: wrq_api::types::ClientLeaseRenewal = serde_json::from_str(&body).unwrap();
            assert!(reply.renewed);
        }
        assert_eq!(coordinator.revision, revision);
        assert!(coordinator.store.line(None).starts_with("saves=0 "));
        let deadline = coordinator
            .lease_deadlines
            .deadline("leased", "secret")
            .unwrap()
            .as_millis();
        if expected == 200 {
            assert!(deadline > old);
            let saved = SqliteStore::open(&root.path().join("state.sqlite"))
                .unwrap()
                .load()
                .unwrap()
                .unwrap();
            assert_eq!(
                saved.jobs.get("leased").unwrap().lease_until,
                saved_deadline
            );
            assert!(!coordinator.expired(old).contains(&"leased".to_owned()));
            coordinator.cancel_expired(old).unwrap();
            assert_ne!(
                coordinator.state.jobs.get("leased").unwrap().phase,
                wrq_runner::Phase::Ended
            );
            coordinator.cancel_expired(deadline).unwrap();
            assert_eq!(
                coordinator.state.jobs.get("leased").unwrap().outcome,
                Some(wrq_runner::Outcome::Cancelled)
            );
        } else {
            assert_eq!(deadline, old);
        }
    }
}

#[test]
fn poll_clock_only_acknowledges_the_current_sample() {
    use crate::http_replay::{PollClock, TestPollTime, WAIT_POLL_BOUND};

    let clock = PollClock::default();
    let start = std::time::Instant::now();
    let until = start + WAIT_POLL_BOUND;
    let elapsed = Duration::from_millis(1);
    let (pending, observed) = mpsc::channel();
    *clock.control.lock().unwrap() = Some(TestPollTime {
        now: start + elapsed,
        pending: Some(pending),
    });
    clock.signal_pending(until, WAIT_POLL_BOUND);
    assert_eq!(observed.try_recv(), Err(mpsc::TryRecvError::Empty));
    let remaining = WAIT_POLL_BOUND.checked_sub(elapsed).unwrap();
    clock.signal_pending(until, remaining);
    assert_eq!(observed.try_recv(), Ok(remaining));
}

// r[verify api.wait]
#[test]
fn client_short_polls_return_on_timeout_and_end() {
    use crate::http_replay::{TestPollTime, WAIT_POLL_BOUND};

    // Bounds only for a missing event; the poll deadline itself uses the fixture's clock.
    const GUARD: Duration = Duration::from_secs(2);

    fn start_request(
        fixture: &Fixture,
        method: &'static str,
        path: &'static str,
    ) -> mpsc::Receiver<(u16, serde_json::Value)> {
        let address = fixture.address.clone();
        let (send, receive) = mpsc::channel();
        // Don't join a stalled request when the receive guard fails.
        drop(std::thread::spawn(move || {
            let _sent = send.send(request(&address, method, path, ""));
        }));
        receive
    }

    fn reply(
        receive: &mpsc::Receiver<(u16, serde_json::Value)>,
        case: &str,
        path: &str,
    ) -> serde_json::Value {
        let (status, body) = receive
            .recv_timeout(GUARD)
            .unwrap_or_else(|error| panic!("{case} {path} did not reply: {error:?}"));
        assert_eq!(status, 200, "{case} {path}: {body}");
        body
    }

    fn poll(fixture: &Fixture, path: &'static str) -> mpsc::Receiver<(u16, serde_json::Value)> {
        let (pending, observed) = mpsc::channel();
        *fixture.poll_clock.lock().unwrap() = Some(TestPollTime {
            now: std::time::Instant::now(),
            pending: Some(pending),
        });
        let response = start_request(fixture, "GET", path);
        assert_eq!(
            observed.recv_timeout(GUARD),
            Ok(WAIT_POLL_BOUND),
            "{path} did not start pending with a full deadline"
        );
        response
    }

    let _fake = wrq_runner::MockEngine::install();
    let path = "/api/v1/client/wait?id=job-1";
    {
        let running = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.outcome = None;
        });
        let expiry = poll(&running, path);
        let last_increment = Duration::from_millis(1);
        let (pending, observed) = mpsc::channel();
        {
            let mut clock = running.poll_clock.lock().unwrap();
            let time = clock.as_mut().unwrap();
            time.now += WAIT_POLL_BOUND.checked_sub(last_increment).unwrap();
            time.pending = Some(pending);
        }
        assert_eq!(
            observed.recv_timeout(GUARD),
            Ok(last_increment),
            "{path} did not stay pending 1 ms before the deadline"
        );
        running.poll_clock.lock().unwrap().as_mut().unwrap().now += last_increment;
        let expired = reply(&expiry, "expiry", path);
        assert_eq!(expired["ended"], false, "{path}");
        assert!(expired["exit_code"].is_null(), "{path}");
        drop(running);

        let queued = Fixture::new();
        let cancellation = poll(&queued, path);
        let cancel_path = "/api/v1/jobs/job-1/cancel";
        reply(
            &start_request(&queued, "POST", cancel_path),
            "cancel POST",
            cancel_path,
        );
        let ended = reply(&cancellation, "cancelled poll", path);
        assert_eq!(ended["ended"], true, "{path}");
        assert_eq!(ended["exit_code"], 130, "{path}");
        let ended = reply(
            &start_request(&queued, "GET", path),
            "already-ended GET",
            path,
        );
        assert_eq!(ended["ended"], true, "{path}");
    }
}

// r[verify api.wait]
#[test]
fn client_wait_returns_after_its_bound_and_on_cancel() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::new();
    let started = std::time::Instant::now();
    let (status, waiting) = fixture.get("/api/v1/client/wait?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(waiting["ended"], false);
    assert!(started.elapsed() < Duration::from_secs(4));
    let address = fixture.address.clone();
    let waiting =
        std::thread::spawn(move || request(&address, "GET", "/api/v1/client/wait?id=job-1", ""));
    wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 200);
    let (_, ended) = waiting.join().unwrap();
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["exit_code"], 130);
}
