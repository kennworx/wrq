use std::io::{self, Write};
use wrq_manager::{CpuTime, Response, ThreadCpuReport};

/// A sink that rejects output after the given number of complete lines.
struct FailAfter(usize);

impl Write for FailAfter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0 == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if bytes.ends_with(b"\n") {
            self.0 -= 1;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn runner_usage_prints_the_age_of_the_stored_minute() {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let mut wire = serde_json::to_value(Response::default()).unwrap();
    wire["runner_usage_minute"] = serde_json::json!({
        "sampled_at": wrq_core::UnixMillis::from_millis(now - 135_000).to_utc_text().unwrap(), "build": "fixture", "process_cpu_ms": 2000,
        "rss_mib": 100, "threads": 4, "open_connections": null, "queue_waiting": 1, "queue_running": 3,
        "thread_groups": [{"thread": "exited", "cpu_ms": 500, "threads": 0}],
        "paths": [{"route": "/api/v1/jobs/{id}", "status_class": "2xx", "requests": 3,
                   "cpu_us": 41, "response_bytes": 200, "p50_us": 15, "p99_us": 63}]
    });
    let reply = serde_json::from_value(wire).unwrap();
    let mut out = Vec::new();
    super::runner_usage(&mut out, &reply).unwrap();
    let text = String::from_utf8(out).unwrap();
    let heading = text
        .lines()
        .find(|line| line.starts_with("Runner usage minute"))
        .unwrap();
    assert!(
        heading.contains("ended 1m") && heading.contains("ago"),
        "{heading}"
    );
    assert!(text.contains("unknown open connections"), "{text}");
    assert!(
        text.contains("exited") && text.contains("/api/v1/jobs/{id}"),
        "{text}"
    );
    // A closed pipe must stop each write, including the last route row.
    for lines in 2..text.lines().count() {
        let error = super::runner_usage(&mut FailAfter(lines), &reply).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}

#[test]
fn runner_usage_rejects_a_numeric_timestamp_instead_of_printing_a_false_age() {
    let reply = Response {
        runner_usage_minute: Some(wrq_api::types::RunnerUsageMinute {
            sampled_at: "1735689600000".into(),
            build: "fixture".into(),
            process_cpu_ms: 0,
            rss_mib: None,
            threads: 1,
            open_connections: None,
            queue_waiting: None,
            queue_running: None,
            thread_groups: Vec::new(),
            paths: Vec::new(),
        }),
        ..Response::default()
    };
    let mut out = Vec::new();
    let error = super::runner_usage(&mut out, &reply).unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(error.to_string(), "invalid runner usage timestamp");
    assert!(!String::from_utf8(out)
        .unwrap()
        .contains("Runner usage minute"));
}

#[test]
fn runner_usage_propagates_write_errors() {
    let with_version = Response {
        runner_version: Some("0.1.0".into()),
        ..Response::default()
    };
    let with_cpu = Response {
        runner_cpu: Some(ThreadCpuReport {
            process: CpuTime {
                cpu_millis: 42,
                minute_cpu_millis: None,
            },
            threads: Vec::new(),
        }),
        ..Response::default()
    };
    for (reply, lines) in [(with_version, 0), (with_cpu, 1), (Response::default(), 1)] {
        let error = super::runner_usage(&mut FailAfter(lines), &reply).unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
