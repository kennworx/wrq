fn connect(fixture: &Fixture, path: &str) -> std::io::BufReader<TcpStream> {
    connect_http(fixture, path, "1.0")
}

fn connect_http(fixture: &Fixture, path: &str, version: &str) -> std::io::BufReader<TcpStream> {
    use std::io::BufRead;
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(socket, "GET {path} HTTP/{version}\r\nHost: fixture\r\n\r\n").unwrap();
    let mut reader = std::io::BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("200"), "{line}");
    let mut timing = false;
    loop {
        line.clear();
        assert_ne!(
            reader.read_line(&mut line).unwrap(),
            0,
            "connection closed in headers"
        );
        if line == "\r\n" {
            break;
        }
        timing |= line
            .to_ascii_lowercase()
            .starts_with("server-timing: total;dur=");
    }
    assert!(timing, "missing Server-Timing for {path}");
    reader
}

// r[verify api.log-raw]
#[test]
fn http_raw_streams_and_live_tail_preserve_output() {
    use std::io::BufRead;
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", false)],
        false,
    );
    for (suffix, expected) in [
        ("", "first\nsecond"),
        ("?stream=stdout", "first\n"),
        ("?stream=stderr", "second"),
    ] {
        let mut reader = connect(&fixture, &format!("/api/v1/jobs/job-1/log/raw{suffix}"));
        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();
        assert_eq!(output, expected);
    }
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail?from=0");
    let mut event = String::new();
    tail.read_line(&mut event).unwrap();
    assert!(event.starts_with("data: "));
    let page: serde_json::Value = serde_json::from_str(event.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["lines"], serde_json::json!(["first", "second"]));
    assert_eq!(page["streams"], serde_json::json!(["stdout", "stderr"]));
    log(
        &fixture,
        &[
            (1, "Stdout", "first", true),
            (2, "Stderr", "second", false),
            (3, "Stderr", "third", true),
        ],
        true,
    );
    loop {
        event.clear();
        let count = tail.read_line(&mut event).unwrap();
        assert_ne!(count, 0, "tail ended before new output");
        if event.starts_with("data: ") {
            break;
        }
    }
    let page: serde_json::Value = serde_json::from_str(event.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["lines"], serde_json::json!(["third"]));
    assert_eq!(page["from"], 2);
    assert_eq!(fixture.get("/api/v1/jobs").0, 200);
}

// r[verify api.log-tail]
#[test]
fn http_tail_starts_at_current_end_and_reports_expiration() {
    use std::io::BufRead;
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "head", true), (2, "Stderr", "old tail", true)],
        false,
    );
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail");
    log(
        &fixture,
        &[
            (1, "Stdout", "head", true),
            (10, "Stderr", "new tail", true),
        ],
        false,
    );
    let mut line = String::new();
    loop {
        line.clear();
        assert!(tail.read_line(&mut line).unwrap() > 0);
        if line.starts_with("data: ") {
            break;
        }
    }
    let page: serde_json::Value = serde_json::from_str(line.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["sequences"], serde_json::json!([9, 10]));
    assert_eq!(page["reset"], true);
    std::fs::create_dir_all(fixture.root.path().join("attempts/expired")).unwrap();
    std::fs::write(
        fixture.root.path().join("attempts/expired/job-1"),
        "expired",
    )
    .unwrap();
    wrq_runner::delete_attempt_from_db(&fixture.root.path().join("attempts"), "job-1").unwrap();
    let mut ending = String::new();
    tail.read_to_string(&mut ending).unwrap();
    assert!(ending.contains("event: error\ndata: {\"error\":\"logs expired\"}"));
    assert_eq!(fixture.get("/api/v1/config").0, 200);
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.task.take().unwrap().join().unwrap();
    }
}

// r[verify api.attempt-log]
#[test]
fn two_earlier_attempts_and_current_have_distinct_logs() {
    let fixture = Fixture::with_three_attempts();
    for (number, text) in [(1, "first"), (2, "second"), (3, "current")] {
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.id = format!("attempt-{number}");
        attempt.host = "fixture".into();
        wrq_runner::save_attempt_with_logs_to_db(
            &fixture.root.path().join("attempts"),
            &attempt,
            &[wrq_runner::LogLine {
                sequence: 1,
                stream: wrq_runner::Stream::Stdout,
                text: text.into(),
                newline: true,
                timestamp_ms: 1,
                service: "job".into(),
            }],
        )
        .unwrap();
    }
    for (number, text) in [(1, "first"), (2, "second"), (3, "current")] {
        let (status, page) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/{number}/log"));
        assert_eq!(status, 200);
        assert_eq!(page["lines"], serde_json::json!([text]));
    }
}

struct ThreeHistories {
    root: std::path::PathBuf,
}
impl crate::http_attempt_log::HistoricalLogSource for ThreeHistories {
    fn historical(
        &self,
        job: &crate::Job,
        number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        assert_eq!(job.id, "job-1");
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            attempts_root: self.root.join("attempts"),
            attempt_id: format!("attempt-{number}"),
            stale_as_of: None,
        })
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

// r[verify api.log-expiry]
#[test]
fn remote_http_reports_expiration_without_inventing_a_policy() {
    struct RemoteExpired;
    impl crate::runner_transport::RunnerClient for RemoteExpired {
        fn call(
            &self,
            request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            anyhow::ensure!(
                request.verb == "runner-log-check" && request.id == "job-1",
                "unexpected runner request"
            );
            Ok(crate::runner_transport::RunnerReply {
                host: Some("fixture".into()),
                log_state: Some(crate::historical_cache::Remote::Expired),
                ..Default::default()
            })
        }
    }
    let fixture = Fixture::with_source(
        |coordinator| {
            coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("fixture".into());
        },
        |root| {
            let mut runners = crate::runner_transport::Runners::new();
            runners.insert("fixture".into(), Arc::new(RemoteExpired));
            Arc::new(crate::http_attempt_log::RemoteHistory::new(
                root.to_owned(),
                runners,
                crate::http::ListSnapshots::shared("fixture"),
            ))
        },
    );
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert!(body.get("retention_age_s").is_none());
}

#[test]
fn local_http_reads_each_recorded_attempt_and_its_markers() {
    let fixture = Fixture::with_source(
        |coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.host = Some("fixture".into());
            job.attempt_number = 2;
            for attempt in 0..2 {
                job.attempts.push(wrq_runner::AttemptEnd {
                    attempt,
                    exit_code: Some(0),
                    signal: wrq_runner::Signal::None,
                    oom_killed: false,
                    error: None,
                    reason: wrq_runner::EndReason::Exited,
                    ran_s: 1,
                    started_at: None,
                    ended_at: None,
                    waited_s: None,
                });
            }
        },
        |root| {
            Arc::new(crate::http_attempt_log::LocalHistory::new(
                root.to_owned(),
                "fixture".into(),
                (&wrq_runner::RunnerConfig::default()).into(),
            ))
        },
    );
    for (number, id, text) in [
        (1, "job-1", "first"),
        (2, "job-1-1", "second"),
        (3, "job-1-2", "current"),
    ] {
        let attempt: wrq_runner::Attempt = serde_json::from_value(serde_json::json!({
            "id": id,
            "host": "fixture",
            "project_name": format!("wrq-{id}"),
            "tree": ".",
            "compose": "compose.yml",
            "service": "job",
            "source_project": "fixture",
            "source_worktree": "/fixture",
            "cpu_ids": [0],
            "memory_limit": 134_217_728,
            "phase": "Ended",
            "outcome": "Passed",
            "started_at": "1970-01-01T00:00:01.000Z",
            "ended_at": "1970-01-01T00:00:02.000Z",
            "timeout": "1m",
            "boot_id": "fixture",
            "outputs": [],
            "stop_reason": null,
            "cleaned": false,
            "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
            "last_output_at": null,
            "steps": [],
            "diagnostics": [],
            "log": [
                {"sequence":1,"stream":"Stderr","text":text,"newline":true,"timestamp":"1970-01-01T00:00:00.001Z","service":"job"},
                {"sequence":2,"stream":"Marker","text":"omitted","newline":true,"timestamp":"1970-01-01T00:00:00.002Z","service":"wrq"}
            ],
            "next_log_sequence": 2,
            "omitted": 0,
            "seen": {},
        }))
        .unwrap();
        wrq_runner::save_attempt_to_db(&fixture.root.path().join("attempts"), &attempt).unwrap();
        let (status, body) = fixture.get(&format!(
            "/api/v1/jobs/job-1/attempts/{number}/log?stream=stderr&from=0&count=2"
        ));
        assert_eq!(status, 200);
        assert_eq!(body["lines"], serde_json::json!([text, "omitted"]));
    }
}

// r[verify api.log-expiry]
#[test]
fn local_http_serves_kept_and_expired_attempt_logs() {
    let fixture = Fixture::with_source(
        |coordinator| {
            coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("fixture".into());
        },
        |root| {
            Arc::new(crate::http_attempt_log::LocalHistory::new(
                root.to_owned(),
                "fixture".into(),
                (&wrq_runner::RunnerConfig::default()).into(),
            ))
        },
    );
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=1&count=1");
    assert_eq!(status, 200);
    assert_eq!(body["lines"], serde_json::json!(["line 1"]));
    std::fs::create_dir_all(fixture.root.path().join("attempts/expired")).unwrap();
    std::fs::write(fixture.root.path().join("attempts/expired/job-1"), "").unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert_eq!(
        body["retention_age_s"],
        wrq_runner::RunnerConfig::default().retention_age.as_secs()
    );
}

struct TestHistory {
    root: std::path::PathBuf,
}

impl crate::http_attempt_log::HistoricalLogSource for TestHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            attempts_root: self.root.join("attempts"),
            attempt_id: "job-1".into(),
            stale_as_of: None,
        })
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        Some(crate::historical_log::RetentionPolicy {
            retention_age_secs: 123,
            disk_floor_bytes: 0,
            log_cap_bytes: 100,
        })
    }
}

struct RemovedHistory(std::path::PathBuf);

impl crate::http_attempt_log::HistoricalLogSource for RemovedHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        let attempts_root = self.0.join("attempts");
        wrq_runner::delete_attempt_from_db(&attempts_root, "job-1")
            .map_err(|_| crate::historical_log::HistoricalLog::Missing)?;
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            attempts_root,
            attempt_id: "job-1".into(),
            stale_as_of: None,
        })
    }

    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        None
    }
}
