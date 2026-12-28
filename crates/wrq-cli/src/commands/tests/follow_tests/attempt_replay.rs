#[test]
fn wait_prints_the_attempt_once_for_a_multi_attempt_job() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for (seq, ended) in [(1, false), (2, true)] {
            let request = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            let body = format!(
                r#"{{"next":{{"seq":{seq},"offset":0}},"text":"line\n","stream":"stdout","service":"job","gap":false,"ended":{ended},"exit_code":0,"phase":"running","more":true,"attempt":2,"attempt_changed":false}}"#
            );
            request
                .respond(wrq_runner::test_http::Response::from_string(body))
                .unwrap();
        }
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let mut out = Vec::new();
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut out,
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    thread.join().unwrap();
    assert_eq!(out, b"line\nline\n");
    assert_eq!(String::from_utf8(err).unwrap(), "wrq: attempt 2\n");
}

fn check_attempt_replay(
    replies: Vec<(&'static str, &'static str)>,
    expected_out: &str,
    expected_err: &str,
) {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for (query, body) in replies {
            let request = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), query);
            request
                .respond(wrq_runner::test_http::Response::from_string(body))
                .unwrap();
        }
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let mut out = Vec::new();
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut out,
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    thread.join().unwrap();
    assert_eq!(out, expected_out.as_bytes());
    assert_eq!(err, expected_err.as_bytes());
}

#[test]
fn wait_prints_no_attempt_text_for_a_single_attempt_job() {
    check_attempt_replay(
        vec![(
            "/api/v1/client/replay?id=job&seq=0&offset=0",
            r#"{"next":{"seq":1,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"attempt":1,"attempt_changed":false}"#,
        )],
        "hello\n",
        "",
    );
}

#[test]
fn wait_against_an_old_coordinator_without_attempt_is_unchanged() {
    check_attempt_replay(
        vec![(
            "/api/v1/client/replay?id=job&seq=0&offset=0",
            r#"{"next":{"seq":1,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0}"#,
        )],
        "hello\n",
        "",
    );
}

#[test]
fn wait_announces_a_new_attempt_and_restarts_its_cursor() {
    check_attempt_replay(
        vec![
            (
                "/api/v1/client/replay?id=job&seq=0&offset=0",
                r#"{"next":{"seq":10,"offset":0},"text":"old\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"phase":"running","more":true,"attempt":2,"attempt_changed":false}"#,
            ),
            (
                "/api/v1/client/replay?id=job&seq=10&offset=0&attempt=2",
                r#"{"next":{"seq":1,"offset":0},"text":"new\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"phase":"running","more":true,"attempt":3,"attempt_changed":true}"#,
            ),
            (
                "/api/v1/client/replay?id=job&seq=1&offset=0&attempt=3",
                r#"{"next":{"seq":2,"offset":0},"text":"end\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"attempt":3,"attempt_changed":false}"#,
            ),
        ],
        "old\nnew\nend\n",
        "wrq: attempt 2\nwrq: attempt 3 started\n",
    );
}
