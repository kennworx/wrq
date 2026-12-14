use crate::docker_logs::{response, LogFrames};
use std::io::{self, Read};

const TIMESTAMP: &[u8] = b"2026-11-14T12:00:00.123456789Z ";

#[test]
fn deadline_exit_statuses_distinguish_early_signal() {
    use crate::docker_logs::deadline_status;
    use std::os::unix::process::ExitStatusExt;
    assert!(deadline_status(
        std::process::ExitStatus::from_raw(124 << 8),
        true
    ));
    assert!(deadline_status(
        std::process::ExitStatus::from_raw(137 << 8),
        true
    ));
    assert!(deadline_status(std::process::ExitStatus::from_raw(9), true));
    assert!(!deadline_status(
        std::process::ExitStatus::from_raw(9),
        false
    ));
    assert!(!deadline_status(
        std::process::ExitStatus::from_raw(137 << 8),
        false
    ));
    assert!(!deadline_status(
        std::process::ExitStatus::from_raw(1 << 8),
        true
    ));
}

#[test]
fn captured_podman_responses_preserve_timestamp_stream_order_and_text() {
    use crate::logs::{read_stream, Stream};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/podman-logs");
    for name in ["plain", "mixed", "empty"] {
        for state in ["live", "exited"] {
            for (parameter, stream_id, stream) in
                [("stdout", 1, Stream::Stdout), ("stderr", 2, Stream::Stderr)]
            {
                let raw =
                    std::fs::read(root.join(format!("{name}-{state}-{parameter}.http"))).unwrap();
                let collected = read_stream(
                    LogFrames::new(response(raw.as_slice()).unwrap(), stream_id),
                    "job",
                    stream,
                    0,
                    4096,
                    state == "exited",
                )
                .unwrap();
                let expected = match (name, stream) {
                    ("plain", Stream::Stdout) => vec!["ok"],
                    ("mixed", Stream::Stdout) => vec!["out-1", "out-2"],
                    ("mixed", Stream::Stderr) => vec!["err-1", "err-2"],
                    _ => vec![],
                };
                assert_eq!(
                    collected
                        .lines
                        .iter()
                        .map(|line| line.text.as_str())
                        .collect::<Vec<_>>(),
                    expected
                );
                let timestamp = match name {
                    "plain" => "2026-11-15T14:16:44+03:00",
                    _ => "2026-11-15T14:16:52+03:00",
                };
                let timestamp = u64::try_from(
                    chrono::DateTime::parse_from_rfc3339(timestamp)
                        .unwrap()
                        .timestamp_millis(),
                )
                .unwrap();
                for line in collected.lines {
                    assert_eq!(line.stream, stream);
                    assert_eq!(line.timestamp_ms, timestamp);
                    assert!(line.newline);
                }
            }
        }
    }
}

#[test]
fn incomplete_frame_keeps_preceding_records() {
    use crate::logs::{read_stream_partial, LogCursor, Stream};
    let mut input = [frame(1, b"first\n"), frame(1, b"second\n")].concat();
    let last = frame(1, b"third\n");
    input.extend_from_slice(&last[..last.len() / 2]);
    let (captured, error) = read_stream_partial(
        LogFrames::new(input.as_slice(), 1),
        "job",
        Stream::Stdout,
        0,
        LogCursor::default(),
        4096,
        true,
    );
    assert_eq!(
        captured
            .lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(error.is_some());
}

#[test]
fn blocked_streams_share_one_deadline() {
    use std::{
        os::unix::fs::PermissionsExt as _,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let shim = root.join("docker");
    std::fs::write(&shim, "#!/bin/sh\nexec sleep 5\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH");
    let old_sock = std::env::var_os("WRQ_CONTAINER_SOCKET");
    let mut new_path = std::ffi::OsString::from(root.as_os_str());
    if let Some(ref existing) = old_path {
        new_path.push(":");
        new_path.push(existing);
    }
    std::env::set_var("PATH", &new_path);
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let container: crate::docker::Container = serde_json::from_str(r#"{"Id":"missing","State":{"Running":true,"Status":"running","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#).unwrap();
    let start = Instant::now();
    let streams = crate::docker_logs::collect(
        &container,
        "job",
        [0, 0],
        [crate::logs::LogCursor::default(); 2],
        4096,
        Duration::ZERO,
        start + Duration::from_secs(1),
    );
    match old_path {
        Some(p) => std::env::set_var("PATH", p),
        None => std::env::remove_var("PATH"),
    }
    match old_sock {
        Some(s) => std::env::set_var("WRQ_CONTAINER_SOCKET", s),
        None => std::env::remove_var("WRQ_CONTAINER_SOCKET"),
    }
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(streams.into_iter().all(|stream| stream.unwrap().timed_out));
}

#[test]
fn incomplete_first_frame_returns_error_without_records() {
    use crate::logs::{read_stream_partial, LogCursor, Stream};
    let input = frame(1, b"first\n");
    let (captured, error) = read_stream_partial(
        LogFrames::new(&input[..input.len() / 2], 1),
        "job",
        Stream::Stdout,
        0,
        LogCursor::default(),
        4096,
        true,
    );
    assert_eq!(captured.lines.len(), 0);
    assert!(
        matches!(error, Some(crate::Error::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof)
    );
}

fn frame(stream: u8, payload: &[u8]) -> Vec<u8> {
    timestamped_frame(stream, TIMESTAMP, payload)
}

fn timestamped_frame(stream: u8, timestamp: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![stream, 0, 0, 0];
    bytes.extend_from_slice(
        &u32::try_from(timestamp.len() + payload.len())
            .unwrap()
            .to_be_bytes(),
    );
    bytes.extend_from_slice(timestamp);
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn variable_timestamp_prefixes_preserve_continuations_and_literal_job_timestamps() {
    for timestamp in [
        b"2026-11-15T14:13:18+03:00 ".as_slice(),
        b"2026-11-15T11:13:18Z ",
        b"2026-11-15T11:13:18.123Z ",
        b"2026-11-15T14:13:18.123456789+03:00 ",
        TIMESTAMP,
    ] {
        for stream in [1, 2] {
            let bytes = [
                timestamped_frame(stream, timestamp, b"long "),
                timestamped_frame(stream, timestamp, timestamp),
                timestamped_frame(stream, timestamp, b"line\n"),
                timestamped_frame(stream, timestamp, b"next"),
            ]
            .concat();
            let expected = [
                timestamp, b"long ", timestamp, b"line\n", timestamp, b"next",
            ]
            .concat();
            for buffer_size in [1, 3, 4096] {
                let mut reader = LogFrames::new(bytes.as_slice(), stream);
                let mut actual = Vec::new();
                let mut buffer = vec![0; buffer_size];
                loop {
                    let count = reader.read(&mut buffer).unwrap();
                    if count == 0 {
                        break;
                    }
                    actual.extend_from_slice(&buffer[..count]);
                }
                assert_eq!(actual, expected);
            }
        }
    }
}

#[test]
fn invalid_timestamp_prefixes_are_bounded_by_the_frame_and_a_fixed_limit() {
    for timestamp in [
        b" ".as_slice(),
        b"invalid ",
        b"2026-13-15T11:13:18Z ",
        b"\xff ",
        &[b'x'; 65],
        b"2026-11-15T11:13:18Z", // Missing separator; do not read into the next frame.
    ] {
        let mut bytes = timestamped_frame(1, timestamp, b"");
        bytes.extend(frame(1, b"next\n"));
        let mut reader = bytes.as_slice();
        let error = LogFrames::new(&mut reader, 1)
            .read_to_end(&mut Vec::new())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(reader.ends_with(&frame(1, b"next\n")));
    }
    for bytes in [
        vec![1, 0, 0, 0, 0, 0, 0, 0],
        timestamped_frame(1, TIMESTAMP, b""),
        [vec![1, 0, 0, 0, 255, 255, 255, 255], vec![b'x'; 64]].concat(),
    ] {
        assert_eq!(
            LogFrames::new(bytes.as_slice(), 1)
                .read_to_end(&mut Vec::new())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn frame_boundaries_remove_only_docker_timestamps() {
    for stream in [1, 2] {
        let mut frames = frame(stream, b"long ");
        frames.extend(frame(stream, TIMESTAMP)); // A timestamp in the job's own text must survive.
        frames.extend(frame(stream, b"line\n"));
        frames.extend(frame(stream, b"next\n"));
        let expected = [
            TIMESTAMP, b"long ", TIMESTAMP, b"line\n", TIMESTAMP, b"next\n",
        ]
        .concat();
        for buffer_size in [1, 3, 4096] {
            let mut reader = LogFrames::new(frames.as_slice(), stream);
            assert_eq!(reader.read(&mut []).unwrap(), 0);
            let mut output: Vec<u8> = Vec::new();
            let mut buffer = vec![0; buffer_size];
            loop {
                let count = reader.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                output.extend(buffer.iter().take(count));
            }
            assert_eq!(output, expected);
        }
    }
}

#[test]
fn malformed_and_truncated_frames_fail_without_silent_data_loss() {
    let mut wrong_stream = frame(2, b"text\n");
    let mut reserved = frame(1, b"text\n");
    if let Some(byte) = reserved.get_mut(1) {
        *byte = 1;
    }
    let mut truncated_payload = frame(1, b"text\n");
    truncated_payload.pop();
    let mut truncated_timestamp = frame(1, b"text\n");
    truncated_timestamp.truncate(20);
    for bytes in [
        &mut wrong_stream,
        &mut reserved,
        &mut vec![1, 0, 0, 0, 0, 0, 0, 31],
        &mut vec![1, 0],
        &mut truncated_timestamp,
        &mut truncated_payload,
    ] {
        let mut output = Vec::new();
        let error = LogFrames::new(bytes.as_slice(), 1)
            .read_to_end(&mut output)
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        ));
    }
}

#[test]
fn http_response_preserves_frames_and_rejects_invalid_headers() {
    let frames = frame(1, b"text\n");
    let raw = [
        b"HTTP/1.0 200 OK\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\n\r\n"
            .as_slice(),
        frames.as_slice(),
    ]
    .concat();
    let mut result = Vec::new();
    response(raw.as_slice())
        .unwrap()
        .read_to_end(&mut result)
        .unwrap();
    assert_eq!(result, frames);
    for raw in [
        b"HTTP/1.0 404 Not Found\r\n\r\n".to_vec(),
        b"HTTP/1.0 200 OK\r\nincomplete".to_vec(),
        [b"HTTP/1.0 200 OK\r\n".as_slice(), &vec![b'x'; 8192]].concat(),
        [
            b"HTTP/1.0 200 OK\r\n".as_slice(),
            &b"X: y\r\n".repeat(12000),
        ]
        .concat(),
    ] {
        assert!(matches!(
            response(raw.as_slice()),
            Err(crate::Error::Docker(_) | crate::Error::Invalid(_) | crate::Error::LogHttp(_))
        ));
    }
}

#[test]
fn engine_log_stream_handles_mid_stream_timeout_and_http_errors() {
    use crate::{
        docker::Container,
        docker_logs::collect,
        engine::container_engine::{with_engine, SocketEngine},
        logs::LogCursor,
    };
    use std::{
        io::Write,
        os::unix::net::UnixListener,
        sync::Arc,
        time::{Duration, Instant},
    };

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("logs.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let payload = frame(1, b"partial-line\n");
    let server = std::thread::spawn(move || {
        // 1. stdout: send one frame then stall past the deadline (mid-stream TimedOut).
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0_u8; 512];
        let _ = s.read(&mut buf);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len() + 64
        );
        s.write_all(header.as_bytes()).unwrap();
        s.write_all(&payload).unwrap();
        s.flush().unwrap();
        crate::clock::sleep_blocking(Duration::from_millis(250));
        drop(s);

        // 2. HTTP 500 -> Error::LogHttp(500) (retried once by collect_stream).
        for _ in 0..2 {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.read(&mut buf);
            s.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            drop(s);
        }

        // 3. Stderr for second collect call: immediate EOF / invalid HTTP -> Error::Docker.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut buf);
        s.write_all(b"NOT-HTTP\r\n\r\n").unwrap();
        drop(s);
    });

    let engine = Arc::new(SocketEngine::new(sock));
    let container: Container = serde_json::from_str(
        r#"{"Id":"cid","State":{"Running":true,"Status":"running","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#,
    )
    .unwrap();

    with_engine(engine, || {
        let [stdout, stderr] = collect(
            &container,
            "job",
            [0, 0],
            [LogCursor::default(), LogCursor::default()],
            4096,
            Duration::from_millis(1),
            Instant::now() + Duration::from_millis(80),
        );
        let stdout = stdout.unwrap();
        assert!(stdout.timed_out);
        assert_eq!(stdout.lines.len(), 1);
        assert_eq!(stdout.lines[0].text, "partial-line");
        assert!(stderr.unwrap().timed_out);

        let [stdout_err, stderr_err] = collect(
            &container,
            "job",
            [0, 0],
            [LogCursor::default(), LogCursor::default()],
            4096,
            Duration::from_millis(1),
            Instant::now() + Duration::from_secs(2),
        );
        assert!(matches!(stdout_err, Err(crate::Error::LogHttp(500))));
        assert!(matches!(stderr_err, Err(crate::Error::Docker(_))));
    });

    server.join().unwrap();
}

#[test]
fn engine_log_stream_reassembles_multi_chunk_frames() {
    use crate::{
        docker::Container,
        docker_logs::collect,
        engine::container_engine::{with_engine, SocketEngine},
        logs::LogCursor,
    };
    use std::{
        io::Write,
        os::unix::net::UnixListener,
        sync::Arc,
        time::{Duration, Instant},
    };

    // 200 lines * ~700 bytes ≈ 145 KiB, split into odd 4093-byte HTTP chunks so frames cross chunks.
    let expected_lines: Vec<String> = (0..200)
        .map(|i| format!("line-{i:04}-{}", "x".repeat(680)))
        .collect();
    let mut raw_frames = Vec::new();
    for line in &expected_lines {
        raw_frames.extend_from_slice(&frame(1, format!("{line}\n").as_bytes()));
    }
    assert!(raw_frames.len() > 128 * 1024);

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock = dir.path().join("logs-multi.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let server = std::thread::spawn(move || {
        // stdout: chunked multi-frame response.
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let _ = s.read(&mut buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .unwrap();
        for piece in raw_frames.chunks(4093) {
            write!(s, "{:x}\r\n", piece.len()).unwrap();
            s.write_all(piece).unwrap();
            s.write_all(b"\r\n").unwrap();
        }
        s.write_all(b"0\r\n\r\n").unwrap();
        drop(s);

        // stderr: empty 200 OK.
        let (mut s, _) = listener.accept().unwrap();
        let _ = s.read(&mut buf);
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        drop(s);
    });

    let engine = Arc::new(SocketEngine::new(sock));
    let container: Container = serde_json::from_str(
        r#"{"Id":"cid","State":{"Running":false,"Status":"exited","FinishedAt":"","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#,
    )
    .unwrap();

    with_engine(engine, || {
        let [stdout, stderr] = collect(
            &container,
            "job",
            [0, 0],
            [LogCursor::default(), LogCursor::default()],
            512 * 1024,
            Duration::from_millis(1),
            Instant::now() + Duration::from_secs(5),
        );
        let stdout = stdout.unwrap();
        assert!(!stdout.timed_out);
        let got: Vec<&str> = stdout.lines.iter().map(|l| l.text.as_str()).collect();
        let want: Vec<&str> = expected_lines.iter().map(String::as_str).collect();
        assert_eq!(got, want);
        assert!(stderr.unwrap().lines.is_empty());
    });

    server.join().unwrap();
}
