#[test]
fn selected_attempt_log_removed_before_open_is_unavailable() {
    let fixture = Fixture::with_source(|_| {}, |root| Arc::new(RemovedHistory(root.to_owned())));
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 404);
    assert_eq!(body["error"], "missing or legacy");
}

#[test]
fn an_unconfigured_source_reports_not_yet_available() {
    let fixture = Fixture::new();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 503);
    assert_eq!(body["error"], "historical log source not yet available");
}

struct StaleHistory(std::path::PathBuf);
impl crate::http_attempt_log::HistoricalLogSource for StaleHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            attempts_root: self.0.join("attempts"),
            attempt_id: "job-1".into(),
            stale_as_of: Some(42),
        })
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

// r[verify api.log-availability]
#[test]
fn a_stale_cached_log_is_served_with_stale_as_of() {
    let fixture = Fixture::with_source(|_| {}, |root| Arc::new(StaleHistory(root.to_owned())));
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 200);
    assert_eq!(body["stale_as_of"], 42);
}

#[test]
fn an_unknown_attempt_number_is_404() {
    let fixture = Fixture::with_history();
    for number in [0, 3, 999] {
        let (status, body) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/{number}/log"));
        assert_eq!(status, 404);
        assert_eq!(body["error"], "no such attempt");
    }
}

// r[verify api.attempt-log]
#[test]
fn search_and_raw_of_an_earlier_attempt_are_405() {
    let fixture = Fixture::with_history();
    for operation in ["search?q=needle", "raw"] {
        let (status, body) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/1/log/{operation}"));
        assert_eq!(status, 405);
        assert_eq!(body["error"], "not available for an earlier attempt");
    }
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/3/log/search").0,
        404
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1/other").0, 404);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/2/log/search").0,
        404
    );
}

#[test]
fn the_current_attempt_route_is_unchanged() {
    let fixture = Fixture::new();
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/log?from=1&count=1");
    assert_eq!(status, 200);
    assert_eq!(body["lines"], serde_json::json!(["line 1"]));
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log/search?q=Needle").0, 200);
    assert_eq!(fixture.raw("GET", "/api/v1/jobs/job-1/log/raw").0, 200);
}

struct CacheErrorHistory(bool);
impl crate::http_attempt_log::HistoricalLogSource for CacheErrorHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(if self.0 {
            crate::historical_log::HistoricalLog::CacheBusy
        } else {
            crate::historical_log::HistoricalLog::CacheUnavailable
        })
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        None
    }
}

#[test]
fn cache_faults_do_not_claim_the_host_is_unreachable() {
    for (busy, error) in [
        (true, "historical log cache busy; retry"),
        (false, "historical log cache unavailable"),
    ] {
        let fixture = Fixture::with_source(|_| {}, |_| Arc::new(CacheErrorHistory(busy)));
        let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
        assert_eq!(status, 503);
        assert_eq!(body["error"], error);
    }
}

struct OfflineHistory;
impl crate::http_attempt_log::HistoricalLogSource for OfflineHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Unreachable)
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

// r[verify api.log-availability]
#[test]
fn an_unreachable_host_without_cache_is_503() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(OfflineHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 503);
    assert_eq!(body["error"], "host unreachable");
}

struct MissingHistory;
impl crate::http_attempt_log::HistoricalLogSource for MissingHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Missing)
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

// r[verify api.log-expiry]
#[test]
fn a_missing_attempt_is_404_with_a_reason() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(MissingHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 404);
    assert_eq!(body["error"], "missing or legacy");
}

struct ExpiredHistory;
impl crate::http_attempt_log::HistoricalLogSource for ExpiredHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Expired)
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        Some(crate::historical_log::RetentionPolicy {
            retention_age_secs: 123,
            disk_floor_bytes: 0,
            log_cap_bytes: 100,
        })
    }
}

// r[verify api.log-expiry]
#[test]
fn an_expired_attempt_is_410_with_the_retention_age() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(ExpiredHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert_eq!(body["retention_age_s"], 123);
}

#[test]
fn historical_log_filters_keep_markers() {
    let fixture = Fixture::with_history();
    service_log(&fixture);
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?service=db&stream=stderr");
    assert_eq!(status, 200);
    assert_eq!(
        body["lines"],
        serde_json::json!(["LOG:  checkpoint starting", "wrq: note"])
    );
}

// r[verify api.attempt-log]
#[test]
fn a_kept_old_attempt_log_is_served_in_windows() {
    let fixture = Fixture::with_history();
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, page) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=1&count=2");
    assert_eq!(status, 200);
    assert_eq!(page["lines"], serde_json::json!(["line 1", "Needle 2"]));
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=bad").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/no/log").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1").0, 404);
    wrq_runner::delete_attempt_from_db(&fixture.root.path().join("attempts"), "job-1").unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1/log").0, 404);
}

#[test]
fn http_jobs_match_the_prototype_without_private_submission_data() {
    let fixture = Fixture::new();
    let (status, jobs) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    assert_eq!(jobs[0]["id"], "job-1");
    assert_eq!(jobs[0]["state"], "queued");
    assert_eq!(jobs[0]["cpus"], 1);
    assert_eq!(jobs[0]["mem_gib"], 0.125);
    assert_eq!(jobs[0]["position"], 1);
    assert!(!jobs.to_string().contains("secret"));
    assert!(jobs[0].get("job_file").is_none());
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["attempt_number"], 0);
    assert_eq!(
        detail.get("attempt_started_at"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(detail["steps"], serde_json::json!([]));
    assert_eq!(detail["series"], serde_json::json!([]));
    assert_eq!(fixture.get("/api/v1/jobs/missing").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").1["total"], 0);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log/search?q=text").1["scanned"],
        0
    );
}

#[test]
fn reused_log_scan_preserves_records_and_errors() {
    let fixture = Fixture::new();
    log(&fixture, &[], true);
    let path = fixture.root.path().join("attempts/job-tail-fixture.json");
    for (data, valid) in [
        ("null", false),
        (r#"{"phase":"Ended","log":{}}"#, false),
        (
            r#"{"phase":"Ended","next_log_sequence":5,"log":[{"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.003Z","service":"one","stream":"Stdout","text":"hello"},{"sequence":4,"newline":false,"timestamp":"1970-01-01T00:00:00.008Z","service":"two","stream":"Stderr","text":"escaped \\\"text\\\""}]}"#,
            true,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.003Z","service":"one","stream":"Stdout"}]}"#,
            false,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp":"bad","service":"one","stream":"Stdout","text":"hi"}]}"#,
            false,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp_ms":3,"service":"one","stream":"Stdout","text":"hi"}]}"#,
            false,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.003Z","service":"one","stream":"Stdout","text":"hi"},{"sequence":2,"newline":true,"timestamp":"1970-01-01T00:00:00.004Z","service":"two","stream":"Stdout"}]}"#,
            false,
        ),
    ] {
        std::fs::write(&path, data).unwrap();
        let mut old = Vec::new();
        let a = crate::http_logs::scan(
            crate::http_logs::LogSource::File(std::fs::File::open(&path).unwrap()),
            |i, line| {
                old.push((i, line));
                Ok(())
            },
        );
        let mut new = Vec::new();
        let b = crate::http_logs::scan_reusing(
            crate::http_logs::LogSource::File(std::fs::File::open(&path).unwrap()),
            |i, line| {
                new.push((i, line.clone()));
                Ok(())
            },
        );
        assert_eq!(a.is_ok(), valid);
        assert_eq!(b.is_ok(), valid);
        assert_eq!(old, new);
        if let (Ok(a), Ok(b)) = (a, b) {
            assert_eq!((a.total, a.ended), (4, true));
            assert_eq!((a.total, a.ended), (b.total, b.ended));
            assert_eq!(
                new.iter()
                    .map(|(_, line)| (line.sequence, line.stream, line.text.as_str(), line.newline))
                    .collect::<Vec<_>>(),
                [
                    (1, wrq_runner::Stream::Stdout, "hello", true),
                    (
                        3,
                        wrq_runner::Stream::Marker,
                        "wrq: output omitted by retention",
                        true
                    ),
                    (4, wrq_runner::Stream::Stderr, "escaped \\\"text\\\"", false),
                    (
                        5,
                        wrq_runner::Stream::Marker,
                        "wrq: output omitted by retention",
                        true
                    ),
                ]
            );
        }
    }
}

// r[verify api.log-search]
#[test]
fn http_windows_and_search_stream_a_long_log() {
    let fixture = Fixture::new();
    let text = "x".repeat(64);
    let needle = format!("Needle {text}");
    let get = |path: &str| {
        let (status, headers, body) =
            fixture.raw_with_headers("GET", path, "X-Wrq-Measure-Allocations: 1\r\n");
        assert_eq!(status, 200);
        let peak = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Peak-Live-Bytes"))
            .unwrap()
            .1
            .parse::<isize>()
            .unwrap();
        (
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            peak,
        )
    };
    let measure = |count: u64| {
        let lines: Vec<_> = (0..count)
            .map(|i| {
                let stream = if i % 2 == 0 { "Stdout" } else { "Stderr" };
                let line = if i % (count / 4) == 0 { &needle } else { &text };
                (i + 1, stream, line.as_str(), true)
            })
            .collect();
        log(&fixture, &lines, true);
        let (page, window_peak) = get(&format!(
            "/api/v1/jobs/job-1/log?from={}&count=20",
            count - 2
        ));
        assert_eq!(page["from"], count - 2);
        assert_eq!(page["count"], 2);
        assert_eq!(page["total"], count);
        assert_eq!(page["lines"], serde_json::json!([text, text]));
        assert_eq!(page["streams"], serde_json::json!(["stdout", "stderr"]));
        assert_eq!(page["sequences"], serde_json::json!([count - 1, count]));
        let (search, search_peak) = get("/api/v1/jobs/job-1/log/search?q=NEEDLE&limit=2");
        assert_eq!(search["matches"], serde_json::json!([0, count / 4]));
        assert_eq!(search["total_matches"], 4);
        assert_eq!(search["scanned"], count);
        (window_peak, search_peak)
    };
    let small = measure(16);
    let large = measure(1024);
    // Response sizes and line lengths stay nearly constant. Allow 16 KiB of
    // growth, less than 17 bytes per additional record, and bound fixed memory too.
    assert!(
        large.0 <= small.0 + 16 * 1024 && large.1 <= small.1 + 16 * 1024,
        "handler peak live bytes (window, search): {small:?} at 16 records, {large:?} at 1024"
    );
    assert!(
        large.0 < 512 * 1024 && large.1 < 512 * 1024,
        "handler peak live bytes: {large:?}"
    );
}

// r[verify api.log-raw]
#[test]
fn http_log_windows_clamp_and_raw_download_crosses_the_chunk_boundary() {
    use std::fmt::Write as _;

    let fixture = Fixture::new();
    // One more than the maximum page; the raw body also exceeds a 16 KiB chunk.
    let lines = 2001;
    crate::fixtures::long_log(fixture.root.path(), "Ended", lines).unwrap();
    let (status, past_end) = fixture.get("/api/v1/jobs/job-1/log?from=999999&count=1");
    assert_eq!(status, 200);
    assert_eq!(past_end["from"], lines);
    assert_eq!(past_end["count"], 0);
    let (status, page) = fixture.get("/api/v1/jobs/job-1/log?count=999999");
    assert_eq!(status, 200);
    assert_eq!(page["count"], 2000);
    assert_eq!(page["total"], lines);

    let mut expected = String::new();
    for index in 0..lines {
        let prefix = if index % (lines / 5) == 0 {
            "Needle"
        } else {
            "line"
        };
        writeln!(expected, "{prefix} {index}").unwrap();
    }
    assert!(expected.len() > 16 * 1024);
    let (status, _, body) = fixture.raw("GET", "/api/v1/jobs/job-1/log/raw");
    assert_eq!(status, 200);
    assert_eq!(body, expected.as_bytes());
}

// r[verify api.log-tail]
#[test]
fn http_retention_reconnect_expiration_and_bad_requests() {
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "head", true), (8, "Stderr", "tail", true)],
        true,
    );
    let (_, page) = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(page["total"], 3);
    assert_eq!(
        page["streams"],
        serde_json::json!(["stdout", "marker", "stderr"])
    );
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail?after=2");
    let mut output = String::new();
    tail.read_to_string(&mut output).unwrap();
    assert!(output.contains("omitted by retention"));
    assert!(output.contains("\"reset\":true"));
    log(&fixture, &[(1, "Stdout", "head", true)], true);
    let attempts = fixture.root.path().join("attempts");
    let conn = rusqlite::Connection::open(attempts.join("attempts.sqlite")).unwrap();
    conn.execute(
        "UPDATE attempts SET next_log_sequence = 10 WHERE id = 'job-1'",
        [],
    )
    .unwrap();
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log").1["sequences"],
        serde_json::json!([1, 10])
    );
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log/raw?stream=other").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/tail?from=bad").0, 400);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?count=-1").0, 400);
    assert_eq!(
        fixture.json("DELETE", "/api/v1/jobs/job-1/log/raw", "").0,
        405
    );
    std::fs::create_dir_all(attempts.join("expired")).unwrap();
    std::fs::write(attempts.join("expired/job-1"), "expired").unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log/raw").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/tail").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").0, 200);
}
