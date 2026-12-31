use super::*;
use std::io::{BufRead, BufReader, Write};
use wrq_core::UnixMillis as Stamp;

#[test]
fn multiple_jobs_sum_recorded_durations_or_remain_unavailable() {
    for missing in [false, true] {
        let mut stats = CallStats::default();
        for index in 0..3 {
            stats.begin_job();
            stats.record_job(
                Stamp::from_millis(1000),
                if missing && index == 1 {
                    None
                } else {
                    Some(Stamp::from_millis(3000))
                },
            );
        }
        let expected = if missing { "unavailable" } else { "6000" };
        assert_eq!(
            stats.summary(),
            format!("wrq: timing calls=0 longest_ms=0 jobs=3 job_ms={expected}")
        );
    }
    let mut stats = CallStats::default();
    stats.begin_job();
    assert!(stats.summary().ends_with("job_ms=unavailable"));
}

#[test]
fn job_timing_uses_record_timestamps_or_says_unavailable() {
    let mut stats = CallStats::default();
    stats.record(Duration::from_millis(300));
    stats.begin_job();
    stats.record_job(Stamp::from_millis(1_000), Some(Stamp::from_millis(5_000)));
    assert_eq!(
        stats.summary(),
        "wrq: timing calls=1 longest_ms=300 job_ms=4000"
    );
    for (submitted, ended) in [(0, Some(5_000)), (1_000, None), (5_000, Some(1_000))] {
        let mut stats = CallStats::default();
        stats.record(Duration::from_millis(300));
        stats.begin_job();
        stats.record_job(Stamp::from_millis(submitted), ended.map(Stamp::from_millis));
        assert_eq!(
            stats.summary(),
            "wrq: timing calls=1 longest_ms=300 job_ms=unavailable"
        );
    }
}

#[test]
fn job_timing_keeps_zero_and_rejects_millisecond_total_overflow() {
    let mut stats = CallStats::default();
    let start = Stamp::from_millis(1);
    for (end, expected) in [
        (1, "0"),
        (u64::MAX, "18446744073709551614"),
        (2, "18446744073709551615"),
        (2, "unavailable"),
    ] {
        stats.begin_job();
        stats.record_job(start, Some(Stamp::from_millis(end)));
        assert_eq!(stats.summary().rsplit_once('=').unwrap().1, expected);
    }
}

#[test]
fn command_timing_counts_concurrent_calls_and_reports_job_time() {
    let stats = std::sync::Arc::new(std::sync::Mutex::new(CallStats::default()));
    for millis in [100, 300] {
        stats.lock().unwrap().record(Duration::from_millis(millis));
    }
    let lease = stats.clone();
    std::thread::spawn(move || lease.lock().unwrap().record(Duration::from_millis(50)))
        .join()
        .unwrap();
    stats.lock().unwrap().begin_job();
    stats
        .lock()
        .unwrap()
        .record_job(Stamp::from_millis(1_000), Some(Stamp::from_millis(5_000)));
    assert_eq!(
        stats.lock().unwrap().summary(),
        "wrq: timing calls=3 longest_ms=300 job_ms=4000"
    );
}

#[test]
fn cloned_transport_counts_requests_from_lease_thread() {
    std::env::set_var("WRQ_TIMING", "1");
    let guard = CommandTiming::start().unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let serving = std::thread::spawn(move || {
        for _ in 0..3 {
            server
                .recv()
                .unwrap()
                .respond(wrq_runner::test_http::Response::from_string("ok"))
                .unwrap();
        }
    });
    let transport = UreqTransport::new(Duration::from_secs(1));
    let request = http::Request::get(&base).body(Bytes::new()).unwrap();
    pollster::block_on(transport.send(request)).unwrap();
    let follower = UreqTransport::new(Duration::from_secs(1));
    let request = http::Request::get(&base).body(Bytes::new()).unwrap();
    pollster::block_on(follower.send(request)).unwrap();
    let lease = follower.clone();
    std::thread::spawn(move || {
        let request = http::Request::post(&base).body(Bytes::new()).unwrap();
        pollster::block_on(lease.send(request)).unwrap();
    })
    .join()
    .unwrap();
    serving.join().unwrap();
    assert_eq!(guard.stats.lock().unwrap().count, 3);
    drop(guard);
    std::env::remove_var("WRQ_TIMING");
}

#[test]
fn timing_line_reports_total_and_server_without_query() {
    let request = http::Request::get("https://example.invalid/replay?lease=secret")
        .body(Bytes::new())
        .unwrap();
    let mut timing = Timing::new(&request);
    timing.server = Some("total;dur=12.5".into());
    let line = timing.line(Duration::from_millis(100));
    assert!(line.contains("GET /replay total_ms="), "{line}");
    assert!(line.contains("server_timing=total;dur=12.5"), "{line}");
    assert!(!line.contains("secret"), "{line}");
    timing.server = None;
    assert!(timing
        .line(Duration::ZERO)
        .contains("server_timing=unavailable"));
}

#[test]
fn timing_mode_retains_plain_http_transport() {
    std::env::set_var("WRQ_TIMING", "1");
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}/test?secret=hidden", server.server_addr());
    let thread = std::thread::spawn(move || {
        let request = server.recv().unwrap();
        let mut response = wrq_runner::test_http::Response::from_string("ok");
        response.add_header(
            wrq_runner::test_http::Header::from_bytes("Server-Timing", "total;dur=1").unwrap(),
        );
        request.respond(response).unwrap();
    });
    let transport = UreqTransport::new(Duration::from_secs(3));
    assert!(transport
        .phase_line(Duration::ZERO)
        .contains("trust_store_ms=0"));
    let request = http::Request::get(&base).body(Bytes::new()).unwrap();
    assert_eq!(
        pollster::block_on(transport.send(request))
            .unwrap()
            .status(),
        200
    );
    thread.join().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unavailable = format!(
        "http://{}/missing?secret=hidden",
        listener.local_addr().unwrap()
    );
    drop(listener);
    let request = http::Request::get(unavailable).body(Bytes::new()).unwrap();
    assert!(pollster::block_on(transport.send(request)).is_err());
    std::env::remove_var("WRQ_TIMING");
}

#[test]
fn command_reuses_connection_and_reconnects_after_idle_close() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut stream, first_peer) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        for _ in 0..2 {
            let mut reader = BufReader::new(&stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                assert_ne!(line, "");
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
        }
        drop(stream);
        let (mut stream, second_peer) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            assert_ne!(line, "");
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .unwrap();
        (first_peer, second_peer)
    });
    let transport = UreqTransport::new(Duration::from_secs(3));
    for _ in 0..3 {
        let request = http::Request::get(&base).body(Bytes::new()).unwrap();
        pollster::block_on(transport.send(request)).unwrap();
    }
    let (first, second) = thread.join().unwrap();
    assert_ne!(first, second);
}
