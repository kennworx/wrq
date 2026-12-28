use super::{parse, History, MINUTE};
use std::time::{Duration, Instant};

#[test]
fn thread_cpu_parses_kernel_name_and_excludes_waited_for_children() {
    let stat = "72 (a)b c) S 1 2 3 4 5 6 7 8 9 10 33 47 300 500 0 0 0 0 62";
    assert_eq!(parse(stat), Some(((72, 62), "a)b c", 80)));
    assert!(parse("72 (exiting) Z").is_none());
}

#[test]
fn thread_cpu_groups_threads_keeps_observed_exits_and_handles_reused_ids() {
    let mut history = History::default();
    let start = Instant::now();
    let task = |id, born, ticks| ((id, born), "sampler".to_owned(), ticks);
    let first = history.record(start, 100, [task(4, 1, 30), task(5, 2, 20)]);
    assert_eq!(first.threads.len(), 1);
    assert_eq!(first.threads.first().unwrap().cpu.cpu_millis, 500);
    assert_eq!(first.process.cpu_millis, 1000);
    assert_eq!(first.process.minute_cpu_millis, None);

    let next = history.record(start + Duration::from_secs(5), 125, [task(5, 2, 37)]);
    assert_eq!(next.threads.first().unwrap().cpu.cpu_millis, 670);
    let next = history.record(
        start + MINUTE,
        190,
        [task(5, 3, 13), ((6, 4), "tick".to_owned(), 4)],
    );
    assert_eq!(next.threads.len(), 2);
    assert_eq!(next.threads.first().unwrap().cpu.cpu_millis, 800);
    assert_eq!(
        next.threads.first().unwrap().cpu.minute_cpu_millis,
        Some(300)
    );
    assert_eq!(next.threads.last().unwrap().cpu.minute_cpu_millis, Some(40));
    assert_eq!(next.process.minute_cpu_millis, Some(900));

    let later = history.record(start + Duration::from_secs(66), 200, []);
    assert_eq!(
        later.threads.first().unwrap().cpu.minute_cpu_millis,
        Some(130)
    );
    assert_eq!(later.process.minute_cpu_millis, Some(750));
}

#[cfg(target_os = "linux")]
#[test]
fn thread_cpu_report_reaches_http_with_kernel_names() {
    use super::{report, start};
    use std::io::{Read as _, Write as _};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let _sampling = start(Duration::from_millis(5)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while report().is_none() {
        assert!(Instant::now() < deadline, "no CPU sample");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
    }
    let mut socket = std::net::TcpStream::connect(http.address()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        socket,
        "GET /api/v1/client/version HTTP/1.0\r\nHost: fixture\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains("200 OK"), "{response}");
    let body: wrq_api::types::ClientVersion = serde_json::from_str(body).unwrap();
    let cpu = body.runner_cpu.unwrap();
    for name in ["thread-cpu", "wrq-io"] {
        assert!(
            cpu.threads.iter().any(|row| row.name == name),
            "missing {name}: {cpu:?}"
        );
    }
    assert_eq!(cpu.process.minute_cpu_millis, None);
}
