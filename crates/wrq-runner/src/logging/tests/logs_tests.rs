use crate::logs::*;
use std::fmt::Write;

fn capture(
    attempt: &mut crate::Attempt,
    containers: &[crate::docker::Container],
    cap: usize,
    retry: std::time::Duration,
    timeout: std::time::Duration,
) -> crate::runner::Result<()> {
    crate::logs::capture(
        attempt,
        containers,
        &crate::job_logs::JobLogs::default(),
        cap,
        retry,
        timeout,
    )
}

#[test]
fn a_replacement_during_capture_retries_only_with_the_new_generation() {
    use std::fs;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("engine.log");
    fs::write(&path, "old").unwrap();
    let mut generations = Vec::new();
    let captured = crate::job_logs::read_stable(&path, |generation| {
        generations.push(generation.unwrap());
        let contents = fs::read_to_string(&path).unwrap();
        if contents == "old" {
            let new = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            fs::write(new.path(), "new").unwrap();
            new.persist(&path).unwrap();
        }
        contents
    })
    .unwrap();
    assert_eq!(captured, Some((true, "new".to_owned())));
    assert!(matches!(generations.as_slice(), [old, new] if old != new));

    let kept = crate::job_logs::read_stable(&path, |_| {
        tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .persist(&path)
            .unwrap();
    })
    .unwrap();
    assert_eq!(kept, None);
}

#[test]
fn timeout_keeps_records_before_an_incomplete_frame() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let program = dir.path().join("docker");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/podman-logs/mixed-exited-stdout.http");
    fs::write(
        &program,
        format!(
            "#!/bin/sh\nread -r line\ncat '{}'\nprintf '\\001\\000\\000\\000'\nsleep 30\n",
            fixture.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let mut attempt = crate::retention_tests::attempt();
    let container: crate::docker::Container = serde_json::from_str(r#"{"Id":"probe","State":{"Running":false,"Status":"exited","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
    let result = capture(
        &mut attempt,
        &[container],
        4096,
        Duration::ZERO,
        Duration::from_secs(1),
    );
    std::env::set_var("PATH", old_path);
    result.unwrap();
    let text: Vec<_> = attempt.log.iter().map(|line| line.text.as_str()).collect();
    assert!(text.contains(&"out-1"), "{text:?}");
    assert!(text.contains(&"out-2"), "{text:?}");
    assert!(
        text.contains(&"wrq: log capture truncated after deadline"),
        "{text:?}"
    );
}

fn capture_script(script: &str) -> crate::runner::Result<crate::model::Attempt> {
    capture_script_with_attempt(script, crate::retention_tests::attempt())
}

#[expect(
    clippy::unwrap_in_result,
    reason = "fixture setup failures should fail the test"
)]
fn capture_script_with_attempt(
    script: &str,
    mut attempt: crate::model::Attempt,
) -> crate::runner::Result<crate::model::Attempt> {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let program = dir.path().join("docker");
    fs::write(&program, format!("#!/bin/sh\nread -r line\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let container: crate::docker::Container = serde_json::from_str(r#"{"Id":"probe","State":{"Running":false,"Status":"exited","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
    let result = capture(
        &mut attempt,
        &[container],
        4096,
        Duration::ZERO,
        Duration::from_secs(2),
    );
    std::env::set_var("PATH", old_path);
    result.map(|()| attempt)
}

#[test]
fn incomplete_frame_after_records_is_marked_truncated_without_timeout() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/podman-logs/mixed-exited-stdout.http");
    let attempt = capture_script(&format!("case \"$line\" in *stderr*) printf 'HTTP/1.0 200 OK\\r\\n\\r\\n';; *) cat '{}'; printf '\\001\\000\\000\\000';; esac", fixture.display())).unwrap();
    assert!(attempt.log.iter().any(|line| line.text == "out-1"));
    assert!(attempt
        .log
        .iter()
        .any(|line| line.text.contains("log capture truncated")));
}

#[test]
fn partial_replay_never_decreases_a_prior_cursor() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/podman-logs/mixed-exited-stdout.http");
    let mut attempt = crate::retention_tests::attempt();
    attempt.seen.insert("probe".into(), [5, 4]);
    let script = format!("case \"$line\" in *stderr*) printf 'HTTP/1.0 200 OK\\r\\n\\r\\n';; *) cat '{}'; printf '\\001\\000\\000\\000';; esac", fixture.display());
    let attempt = capture_script_with_attempt(&script, attempt).unwrap();
    assert_eq!(attempt.seen.get("probe"), Some(&[5, 4]));
}

#[test]
fn one_failed_stream_keeps_the_other_stream_and_its_cursor() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/podman-logs/mixed-exited-stderr.http");
    let script = format!(
        "case \"$line\" in *stderr*) cat '{}';; *) exit 42;; esac",
        fixture.display()
    );
    let attempt = capture_script(&script).unwrap();
    assert!(attempt.log.iter().any(|line| line.text == "err-1"));
    assert!(attempt.seen["probe"][1] > 0);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("log capture failed")));
}

#[test]
fn unsuccessful_log_command_is_noted() {
    let attempt = capture_script("exit 42").unwrap();
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("Docker log connection failed")));
}

#[test]
fn incomplete_first_frame_preserves_the_error() {
    let attempt =
        capture_script("printf 'HTTP/1.0 200 OK\\r\\n\\r\\n\\001\\000\\000\\000'").unwrap();
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("failed to fill whole buffer")));
}

#[test]
fn blocked_capture_marks_the_log_truncated() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let program = dir.path().join("docker");
    fs::write(&program, "#!/bin/sh\nsleep 5\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let mut attempt = crate::retention_tests::attempt();
    attempt.seen.insert("missing".into(), [4, 5]);
    let container: crate::docker::Container = serde_json::from_str(r#"{"Id":"missing","State":{"Running":true,"Status":"running","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
    let result = capture(
        &mut attempt,
        &[container],
        4096,
        Duration::ZERO,
        Duration::from_secs(1),
    );
    std::env::set_var("PATH", old_path);
    result.unwrap();
    assert_eq!(attempt.seen.get("missing"), Some(&[4, 5]));
    assert!(attempt
        .log
        .iter()
        .any(|line| line.text.contains("log capture truncated after deadline")));
}

#[test]
fn timed_out_capture_does_not_replay_previously_seen_streams() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/podman-logs");
    let mut stdout = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
    for text in ["[step 0 sample: started]\n", "out-2\n"] {
        let payload = format!("2026-11-14T12:00:00Z {text}");
        stdout.extend_from_slice(&[1, 0, 0, 0]);
        stdout.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        stdout.extend_from_slice(payload.as_bytes());
    }
    let stdout_path = dir.path().join("stdout.http");
    fs::write(&stdout_path, stdout).unwrap();
    let script = format!("#!/bin/sh\nread -r line\nif [ -n \"$BLOCK_LOG\" ]; then sleep 5; fi\ncase \"$line\" in *stderr*) cat '{}';; *) cat '{}';; esac\n", root.join("mixed-exited-stderr.http").display(), stdout_path.display());
    let program = dir.path().join("docker");
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let mut attempt = crate::retention_tests::attempt();
    let container: crate::docker::Container = serde_json::from_str(r#"{"Id":"probe","State":{"Running":false,"Status":"exited","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
    capture(
        &mut attempt,
        std::slice::from_ref(&container),
        4096,
        Duration::ZERO,
        Duration::from_secs(2),
    )
    .unwrap();
    let seen = attempt.seen.get("probe").copied().unwrap();
    assert_eq!(seen, [2, 2]);
    std::env::set_var("BLOCK_LOG", "1");
    capture(
        &mut attempt,
        std::slice::from_ref(&container),
        4096,
        Duration::ZERO,
        Duration::from_secs(1),
    )
    .unwrap();
    std::env::remove_var("BLOCK_LOG");
    assert_eq!(attempt.seen.get("probe"), Some(&seen));
    capture(
        &mut attempt,
        &[container],
        4096,
        Duration::ZERO,
        Duration::from_secs(2),
    )
    .unwrap();
    std::env::set_var("PATH", old_path);
    assert_eq!(
        attempt
            .steps
            .iter()
            .filter(|step| step.name == "sample")
            .count(),
        1
    );
    for text in ["[step 0 sample: started]", "out-2", "err-1", "err-2"] {
        assert_eq!(
            attempt.log.iter().filter(|line| line.text == text).count(),
            1,
            "{text}"
        );
    }
}

#[test]
fn timestamps_streams_and_markers() {
    let mut line = parse(
        "2026-11-14T12:00:00.123456789Z [step 2 nested name: started]",
        "job",
        Stream::Stderr,
    )
    .unwrap();
    assert_eq!(line.timestamp_ms, 1_794_657_600_123);
    assert_eq!(step(&line).unwrap().depth, 2);
    for status in ["passed in 12s", "failed (exit 23) in 1s"] {
        line.text = format!("[step 0 test: {status}]");
        assert_eq!(step(&line).unwrap().status, status);
    }
    for text in [
        "hello",
        "[step 0 : started]",
        "[step a test: started]",
        "[step 1 test: passed in xs]",
        "[step 1 test: failed (exit x) in 1s]",
        "[step 1 test: failed (exit 1) in xs]",
        "[step 1 test: failed]",
        "[step 1 test: passed in 2m]",
    ] {
        line.text = text.into();
        assert!(step(&line).is_none(), "{text}");
    }
    for raw in ["missing", "wrong text", "1960-01-01T00:00:00Z before epoch"] {
        assert!(parse(raw, "", Stream::Stdout).is_none());
    }
}

#[test]
fn head_tail_cap_and_marker() {
    let mut lines: Vec<_> = (0..100)
        .map(|i| LogLine {
            sequence: 0,
            newline: true,
            timestamp_ms: i,
            service: "job".into(),
            stream: Stream::Stdout,
            text: format!("line {i}"),
        })
        .collect();
    let mut omitted = 0;
    bound(&mut lines, &mut omitted, 1024).unwrap();
    assert_eq!(lines.first().unwrap().text, "line 0");
    assert_eq!(lines.last().unwrap().text, "line 99");
    assert!(omitted > 0);
    assert!(
        lines
            .iter()
            .map(|l| serde_json::to_vec(l).unwrap().len() + 1)
            .sum::<usize>()
            <= 768
    );
    let marked = with_marker(lines.clone(), omitted);
    assert!(marked.iter().any(|l| l.stream == Stream::Marker));
    assert_eq!(with_marker(lines.clone(), 0), lines);
    bound(&mut lines, &mut omitted, 0).unwrap();
    assert_eq!(lines.len(), 0);
}

#[test]
fn resource_units_and_exit_codes() {
    use crate::{lifecycle::scaled, Outcome};
    assert_eq!(scaled("12.34", 10), 123);
    assert_eq!(scaled("x", 10), 0);
    for (outcome, code) in [
        (Outcome::Passed, 0),
        (Outcome::Failed(23), 23),
        (Outcome::Oom, 137),
        (Outcome::Timeout, 124),
        (Outcome::Cancelled, 130),
        (Outcome::Error("host".into()), 70),
    ] {
        assert_eq!(outcome.exit_code(), code);
    }
}

#[test]
fn streaming_large_and_partial_lines_replay_without_duplicates() {
    let prefix = "2026-11-14T12:00:00Z ";
    let input = format!(
        "{prefix}first\n{prefix}{}end\n{prefix}partial",
        "x".repeat(100_000)
    );
    let captured = read_stream(input.as_bytes(), "job", Stream::Stdout, 0, 4096, false).unwrap();
    assert_eq!(captured.count, 2);
    assert_eq!(captured.lines.first().unwrap().text, "first");
    assert!(captured.lines.last().unwrap().text.ends_with("end"));
    assert!(captured
        .lines
        .last()
        .unwrap()
        .text
        .contains("middle of long line omitted"));
    assert!(captured.omitted > 0);
    let completed = format!("{input} rest\n");
    let replay = read_stream(
        completed.as_bytes(),
        "job",
        Stream::Stdout,
        captured.count,
        4096,
        true,
    )
    .unwrap();
    assert_eq!(replay.count, 3);
    assert_eq!(replay.lines.len(), 1);
    assert_eq!(replay.lines.first().unwrap().text, "partial rest");
    let end = read_stream(input.as_bytes(), "job", Stream::Stdout, 2, 4096, true).unwrap();
    assert_eq!(end.lines.first().unwrap().text, "partial");
    let many = (0..200).fold(String::new(), |mut s, i| {
        writeln!(s, "{prefix}line {i}").unwrap();
        s
    });
    let capped = read_stream(many.as_bytes(), "job", Stream::Stderr, 0, 1024, true).unwrap();
    assert_eq!(capped.count, 200);
    assert_eq!(capped.lines.first().unwrap().text, "line 0");
    assert_eq!(capped.lines.last().unwrap().text, "line 199");
    assert!(capped.omitted > 0);
    let invalid = read_stream(&b"bad\n"[..], "job", Stream::Stdout, 0, 1024, true).unwrap();
    assert_eq!(invalid.lines.len(), 0);
}
#[test]
fn a_truncated_long_line_is_one_output_record() {
    let input = format!("2026-11-14T00:00:00Z {}\n", "x".repeat(2000));
    let collected = read_stream(input.as_bytes(), "job", Stream::Stdout, 0, 1024, true).unwrap();
    assert_eq!(collected.count, 1);
    assert_eq!(collected.omitted, 1);
    let replay = read_stream(input.as_bytes(), "job", Stream::Stdout, 1, 1024, true).unwrap();
    assert_eq!(replay.truncated_lines, 0);
    assert!(replay.lines.is_empty());
    let mut attempt = crate::retention_tests::attempt();
    append(
        &mut attempt,
        collected.lines,
        collected.omitted,
        collected.truncated_lines,
        1024,
    )
    .unwrap();
    assert_eq!(attempt.replay_line_count(), Some(1));
    let restored: crate::Attempt =
        serde_json::from_slice(&serde_json::to_vec(&attempt).unwrap()).unwrap();
    assert_eq!(restored.replay_line_count(), Some(1));
}

#[test]
fn older_attempt_with_unknown_truncations_has_no_count() {
    let attempt = crate::retention_tests::attempt();
    let mut value = serde_json::to_value(attempt).unwrap();
    value.as_object_mut().unwrap().remove("truncated_lines");
    let restored: crate::Attempt = serde_json::from_value(value).unwrap();
    assert_eq!(restored.replay_line_count(), None);
}

#[test]
fn the_attempt_lines_counter_grows_with_appended_lines() {
    let mut attempt = crate::retention_tests::attempt();
    let line = parse("2026-11-14T00:00:00Z output", "job", Stream::Stdout).unwrap();
    assert_eq!(attempt.replay_line_count(), Some(0));
    append(&mut attempt, vec![line.clone(), line.clone()], 0, 0, 4096).unwrap();
    assert_eq!(attempt.replay_line_count(), Some(2));
    append(&mut attempt, vec![line], 0, 0, 4096).unwrap();
    assert_eq!(attempt.replay_line_count(), Some(3));
}

#[test]
fn a_new_attempt_resets_the_counter() {
    let mut first = crate::retention_tests::attempt();
    let line = parse("2026-11-14T00:00:00Z output", "job", Stream::Stdout).unwrap();
    append(&mut first, vec![line], 0, 0, 4096).unwrap();
    let next = crate::retention_tests::attempt();
    assert_eq!(first.replay_line_count(), Some(1));
    assert_eq!(next.replay_line_count(), Some(0));
}

#[test]
fn a_restart_restores_the_counter_without_recomputing() {
    let mut attempt = crate::retention_tests::attempt();
    let line = parse("2026-11-14T00:00:00Z output", "job", Stream::Stdout).unwrap();
    append(&mut attempt, vec![line], 0, 0, 4096).unwrap();
    let mut saved = serde_json::to_value(attempt).unwrap();
    saved["log"] = serde_json::json!([]);
    let restored: crate::Attempt = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.replay_line_count(), Some(1));
}

#[test]
fn recorded_sequences_survive_retention() {
    let mut attempt = crate::retention_tests::attempt();
    let lines = vec![
        crate::logs::parse("2026-11-14T00:00:00Z same", "job", crate::Stream::Stdout)
            .unwrap();
        2
    ];
    crate::logs::append(&mut attempt, lines.clone(), 0, 0, 4096).unwrap();
    assert_eq!(
        attempt.log.iter().map(|l| l.sequence).collect::<Vec<_>>(),
        [1, 2]
    );
    crate::logs::append(&mut attempt, lines, 0, 0, 512).unwrap();
    assert_eq!(attempt.next_log_sequence, 4);
    assert_eq!(attempt.replay_line_count(), Some(4));
    assert!(attempt.log.iter().all(|l| l.sequence > 0));
}

#[test]
fn initial_feed_and_reconnect_report_each_omitted_span_once() {
    let mut attempt = crate::retention_tests::attempt();
    let line = parse("2026-11-14T00:00:00Z output", "job", Stream::Stdout).unwrap();
    for dropped in [0, 2, 2] {
        crate::logs::append(&mut attempt, vec![line.clone()], dropped, 0, 4096).unwrap();
    }
    let page = crate::logs::page(&attempt, 0).sequence_initial_omissions();
    let spans: Vec<_> = page
        .lines
        .iter()
        .filter(|line| line.stream == Stream::Marker)
        .collect();
    assert_eq!(
        spans.iter().map(|line| line.sequence).collect::<Vec<_>>(),
        [3, 6]
    );
    assert!(spans
        .iter()
        .all(|line| line.text.contains("2 log records omitted")));
    for (i, line) in page.lines.iter().enumerate() {
        assert_eq!(
            crate::logs::page(&attempt, line.sequence).lines,
            page.lines[i + 1..]
        );
    }
}

#[test]
fn cursor_reports_new_gaps_once_including_drops_before_append() {
    let mut attempt = crate::retention_tests::attempt();
    let line = parse("2026-11-14T00:00:00Z output", "job", Stream::Stdout).unwrap();
    crate::logs::append(&mut attempt, vec![line.clone()], 0, 0, 4096).unwrap();
    crate::logs::append(&mut attempt, vec![line], 2, 0, 4096).unwrap();
    assert_eq!(attempt.replay_line_count(), Some(4));
    let fresh = crate::logs::page(&attempt, 0);
    assert_eq!(
        fresh
            .lines
            .iter()
            .filter(|line| line.stream == Stream::Marker)
            .count(),
        1
    );
    let resumed = crate::logs::page(&attempt, 1);
    assert_eq!(resumed.cursor, 4);
    assert_eq!(
        resumed
            .lines
            .iter()
            .map(|line| line.sequence)
            .collect::<Vec<_>>(),
        [3, 4]
    );
    assert_eq!(crate::logs::page(&attempt, resumed.cursor).lines.len(), 0);
    attempt.log.clear();
    attempt.omitted += 2;
    assert_eq!(attempt.replay_line_count(), Some(4));
    let trailing = crate::logs::page(&attempt, 1);
    assert_eq!(trailing.lines.len(), 1);
    assert_eq!(trailing.cursor, 4);
    assert_eq!(crate::logs::page(&attempt, trailing.cursor).lines.len(), 0);
}

#[test]
fn log_cursor_deduplicates_boundary_timestamps_and_pages_from_rows() {
    use crate::attempt_db::AttemptLogMeta;
    use crate::logs::{page_from_rows, read_stream_partial, LogCursor};
    let first_input = b"2026-01-01T00:00:05.100Z one\n2026-01-01T00:00:05.100Z two\n";
    let (first, err) = read_stream_partial(
        &first_input[..],
        "job",
        Stream::Stdout,
        0,
        LogCursor::default(),
        4096,
        false,
    );
    assert!(err.is_none());
    assert_eq!(first.lines.len(), 2);
    assert!(first.cursor.is_active());
    assert!(first.cursor.since_secs().is_some());

    // Second poll overlaps the boundary timestamp and adds one same-ms line plus one newer line.
    let second_input = b"2026-01-01T00:00:04.000Z stale\n\
                         2026-01-01T00:00:05.100Z one\n\
                         2026-01-01T00:00:05.100Z two\n\
                         2026-01-01T00:00:05.100Z three\n\
                         2026-01-01T00:00:06.000Z four\n";
    let (second, err) = read_stream_partial(
        &second_input[..],
        "job",
        Stream::Stdout,
        0,
        first.cursor,
        4096,
        false,
    );
    assert!(err.is_none());
    let texts: Vec<_> = second.lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["three", "four"]);

    let meta = AttemptLogMeta {
        ended: true,
        next_log_sequence: 4,
        omitted: 1,
    };
    let mut rows = second.lines;
    rows[0].sequence = 2;
    rows[1].sequence = 4;
    let initial = page_from_rows(meta, rows.clone(), 0);
    assert_eq!(initial.cursor, 4);
    let resumed = page_from_rows(meta, rows, 1);
    assert_eq!(resumed.cursor, 4);
    assert_eq!(resumed.lines.len(), 3); // seq 2, omission marker for 3, seq 4
}
