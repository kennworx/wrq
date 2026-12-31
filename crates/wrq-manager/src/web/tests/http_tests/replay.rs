fn save_build_lines(fixture: &Fixture, generation: &str, lines: &[&str], cap: usize) {
    use wrq_runner::{LogLine, Stream};
    let batch = lines
        .iter()
        .enumerate()
        .map(|(i, text)| LogLine {
            sequence: i as u64 + 1,
            text: (*text).into(),
            service: "build:".into(),
            stream: Stream::Stdout,
            timestamp_ms: 0,
            newline: true,
        })
        .collect();
    let root = fixture.root.path();
    let mut log = crate::build_log::BuildLog::read(root, "job-1").unwrap();
    log.save(root, "job-1", vec![(generation.into(), batch)], cap)
        .unwrap();
}

#[test]
fn build_feed_replay_hands_over_and_resumes_at_each_record() {
    let fixture = Fixture::new();
    save_build_lines(&fixture, "old-host/build", &["old build"], 8192);
    let replay = |seq| get_build_feed(&fixture.address, "job-1", seq, 0);
    let live = replay(0);
    assert_eq!(live["text"], "old build\n");
    assert_eq!(live["phase"], "queued");
    assert_eq!(live["service"], "build:");
    save_build_lines(&fixture, "new-host/build", &["new build"], 8192);
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", true)],
        true,
    );
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.attempt = Some(
            serde_json::from_value(serde_json::json!({
                "host":"local", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2).to_utc_text().unwrap(), "memory_limit":1,
                "usage":wrq_runner::ResourceUse::default(), "steps":[], "diagnostics":[]
            }))
            .unwrap(),
        );
        coordinator.revision += 1;
    });
    let mut seq = live["next"]["seq"].as_u64().unwrap();
    for (text, service) in [
        ("new build\n", "build:"),
        ("first\n", "job"),
        ("second\n", "job"),
    ] {
        let reply = replay(seq);
        assert_eq!(reply["text"], text);
        assert_eq!(reply["service"], service);
        assert_eq!(reply["gap"], false);
        seq = reply["next"]["seq"].as_u64().unwrap();
    }
    let done = replay(seq);
    assert_eq!(done["text"], "");
    assert_eq!(done["ended"], true);
    assert_eq!(done["next"]["seq"], seq);
    let (_, legacy) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(legacy["text"], "first\n");
    assert_eq!(legacy["next"]["seq"], 2);
}

#[test]
fn job_page_keeps_the_build_log_after_failure() {
    let fixture = Fixture::new();
    let reason = "building image (12 m 40 s, no output for 11 m)";
    fixture.configure(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().progress = Some(crate::Progress {
            waiting_for: Some(reason.into()),
            ..crate::Progress::default()
        });
        coordinator.revision += 1;
    });
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["build_waiting"], reason);
    let (_, list) = fixture.get("/api/v1/jobs");
    assert_eq!(list[0]["build_waiting"], reason);
    save_build_lines(
        &fixture,
        "host/build",
        &["compiling", "compiler failed"],
        8192,
    );
    let (status, live) = fixture.get("/api/v1/jobs/job-1/build-log");
    assert_eq!(status, 200);
    assert_eq!(
        live["lines"],
        serde_json::json!(["compiling", "compiler failed"])
    );

    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Error(
            "image build failed: exit 1".into(),
        ));
        coordinator.revision += 1;
    });
    let (_, failed) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(failed["note"], "image build failed: exit 1");
    assert!(failed["build_waiting"].is_null());
    assert_eq!(failed["has_build_log"], true);
    let typed: wrq_api::types::JobDetail = serde_json::from_value(failed.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), failed);
    let (_, retained) = fixture.get("/api/v1/jobs/job-1/build-log?from=0");
    assert_eq!(retained, live);
}

#[test]
fn build_feed_replay_resumes_a_partial_record_or_reports_its_compaction() {
    let fixture = Fixture::new();
    let big = "é".repeat(70_000);
    save_build_lines(&fixture, "old-host/build", &["head", &big], 210_000);
    let replay = |seq, offset| get_build_feed(&fixture.address, "job-1", seq, offset);
    let partial = replay(2, 0);
    let offset = partial["next"]["offset"].as_u64().unwrap();
    assert!(offset > 0);
    let suffix = replay(2, offset);
    assert_eq!(
        suffix["text"],
        format!("{}\n", &big[usize::try_from(offset).unwrap()..])
    );
    save_build_lines(&fixture, "new-host/build", &[&big, "tail"], 210_000);
    let omitted = replay(2, offset);
    assert_eq!(omitted["gap"], true);
    assert_eq!(omitted["service"], "build:");
    assert_eq!(omitted["stream"], "marker");
    assert_eq!(omitted["next"]["offset"], 0);
    let next = omitted["next"]["seq"].as_u64().unwrap();
    let resumed = replay(next, 0);
    assert_eq!(resumed["gap"], false);
    assert_eq!(resumed["text"], partial["text"]);
    assert_eq!(resumed["next"]["seq"], 3);
}

#[test]
fn a_replay_without_attempt_behaves_as_today() {
    let fixture = Fixture::with_state(|_| {});
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0");
    assert_eq!(reply["text"], "second\n");
}

#[test]
fn a_replay_response_carries_the_current_attempt_number() {
    let fixture = Fixture::with_state(|_| {});
    log(&fixture, &[(1, "Stdout", "first", true)], false);
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(reply["attempt"], 1);
}

// r[verify api.replay-attempt]
#[test]
fn a_replay_whose_attempt_is_older_restarts_at_the_first_line_and_says_so() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .attempt_number = 2
    });
    write_log(
        &fixture.root.path().join("attempts/job-1-2"),
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=999&attempt=2");
    assert_eq!(reply["attempt"], 3);
    assert_eq!(reply["attempt_changed"], true);
    assert_eq!(reply["text"], "first\nsecond\n");
    assert_eq!(reply["next"]["seq"], 3);
}

// r[verify api.replay-attempt]
#[test]
fn a_replay_with_the_current_attempt_keeps_its_cursor() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 2;
    write_log(
        &root.path().join("attempts/job-1-2"),
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    // Cursor selection needs a snapshot and its log, not a live coordinator poll.
    let job = &coordinator.state.jobs["job-1"];
    let reply = crate::http_replay::replay_once(
        root.path(),
        job,
        || coordinator.state.memory_cap(job),
        crate::http_replay::Position {
            seq: 2,
            offset: 0,
            attempt: Some(3),
            build_feed: false,
        },
        &crate::replay_index::ReplayIndexes::default(),
    )
    .unwrap();
    assert_eq!(reply.text, "second\n");
    assert_eq!(reply.attempt_changed, Some(false));
}

struct GeneratedHttp;

impl wrq_api::client::Transport for GeneratedHttp {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the generated transport returns a future"
    )]
    async fn send(
        &self,
        request: axum::http::Request<axum::body::Bytes>,
    ) -> Result<axum::http::Response<wrq_api::client::ByteStream>, wrq_api::client::TransportError>
    {
        let reply = ureq::get(&request.uri().to_string())
            .call()
            .map_err(wrq_api::client::TransportError::new)?;
        let mut bytes = Vec::new();
        reply
            .into_reader()
            .read_to_end(&mut bytes)
            .map_err(wrq_api::client::TransportError::new)?;
        let stream: wrq_api::client::ByteStream = Box::pin(tokio_stream::once(Ok(bytes.into())));
        axum::http::Response::builder()
            .status(200)
            .body(stream)
            .map_err(wrq_api::client::TransportError::new)
    }
}

#[test]
fn finished_replay_uses_one_coordinator_operation() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        let mut source = job.source.clone();
        source.owner = Some("bob".into());
        job.references.push(crate::JobReference {
            source,
            name: "referenced-name".into(),
            submitted_ms: Some(42),
        });
    });
    let before = fixture.ask_count.load(Ordering::Relaxed);
    let (code, response) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(code, 200);
    assert_eq!(response["ended"], true);
    assert!(response.get("wait_job").is_some());
    assert_eq!(response["wait_job"]["job"]["name"], "referenced-name");
    assert!(response["wait_job"]["job"]["source"].get("owner").is_none());
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed) - before, 1);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}

#[test]
fn replay_reuses_the_published_job_and_indexes_each_immutable_log_once() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    let asks = fixture.ask_count.load(Ordering::Relaxed);
    let scans = crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed);
    let path = "/api/v1/client/replay?id=job-1&seq=2&offset=0&attempt=1";
    log(&fixture, &[(1, "Stdout", "old", true)], false);
    for _ in 0..2 {
        let (status, reply) = fixture.get(path);
        assert_eq!(status, 200, "{reply}");
        assert!(reply["stream"].is_null());
    }
    assert_eq!(
        (
            fixture.ask_count.load(Ordering::Relaxed) - asks,
            crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed) - scans,
        ),
        (0, 1),
        "unchanged replay should not wake the coordinator or rescan the log"
    );

    log(
        &fixture,
        &[(1, "Stdout", "old", true), (2, "Stdout", "new", true)],
        false,
    );
    let (status, reply) = fixture.get(path);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["text"], "new\n");
    assert_eq!(
        crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed) - scans,
        2
    );

    let (_, earlier) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0&attempt=2");
    assert_eq!(earlier["attempt_changed"], true);
    assert_eq!(earlier["text"], "old\nnew\n");
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    let (_, ended) = fixture.get("/api/v1/client/replay?id=job-1&seq=3&offset=0");
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["exit_code"], 0);

    let attempts = fixture.root.path().join("attempts");
    std::fs::create_dir_all(attempts.join("expired")).unwrap();
    std::fs::write(attempts.join("expired/job-1"), "").unwrap();
    wrq_runner::delete_attempt_from_db(&attempts, "job-1").unwrap();
    let (_, expired) = fixture.get(path);
    assert_eq!(expired["stream"], "marker");
    assert!(expired["text"].as_str().unwrap().contains("logs expired"));
}

#[test]
fn replay_running_and_intermediate_chunks_do_not_request_status() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Model.cfg".into(),
            size: None,
            identity: "tlx:test".into(),
        });
    });
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", true)],
        true,
    );
    for query in ["seq=0&offset=0", "seq=0&offset=0", "seq=2&offset=0"] {
        let (status, response) = fixture.get(&format!("/api/v1/client/replay?id=job-1&{query}"));
        assert_eq!(status, 200);
        assert_eq!(response["ended"], false);
        assert_eq!(response["phase"], "running");
        assert_eq!(response["more"], query.starts_with("seq=0&"));
        assert_eq!(
            response.get("wait_job").is_some(),
            query.starts_with("seq=0&")
        );
    }
    // Only the two initial reads ask for job detail; the continuation uses the published view.
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), 2);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}

#[test]
fn replay_keeps_status_memory_cap_for_outcome_wording() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[container]\nmemory_cap='8GiB'\n").unwrap();
        coordinator.state.ledger.reload(config);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Oom);
        job.job_file = job.job_file.replace("128MiB", "22GiB");
    });
    let mut status = Request::new("status");
    status.id = Some("job-1".into());
    let expected = fixture.call(status).unwrap().jobs[0]
        .progress
        .as_ref()
        .unwrap()
        .memory_cap;
    assert!(expected.is_some());
    let (_, response) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    let actual: Option<wrq_core::MemoryCap> =
        serde_json::from_value(response["wait_job"]["job"]["progress"]["memory_cap"].clone())
            .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}
