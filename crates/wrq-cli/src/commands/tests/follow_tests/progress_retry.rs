#[test]
fn an_idempotent_request_is_retried_after_a_503() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for status in [503, 503, 200] {
            let request = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert_eq!(request.method(), &wrq_runner::test_http::Method::Get);
            let body = if status == 200 {
                r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#
            } else {
                "unavailable"
            };
            request
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
    });
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: elapsed.clone(),
    };
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    assert_eq!(
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut Vec::new(),
            &mut Vec::new(),
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut clock
        )
        .unwrap(),
        0
    );
    assert_eq!(elapsed.get(), Duration::from_secs(3));
    thread.join().unwrap();
}

#[test]
fn a_progress_outage_longer_than_the_window_exits_69_even_while_replays_succeed() {
    struct Client {
        calls: usize,
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.calls += 1;
            Ok(Chunk {
                text: if self.calls == 1 { "first" } else { "last" }.into(),
                stream: Some(wrq_runner::Stream::Stdout),
                service: None,
                next: Cursor {
                    seq: self.calls as u64,
                    offset: 0,
                },
                gap: false,
                ended: self.calls == 4,
                exit_code: Some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Err(crate::transport::HttpFault("503".into()).into())
        }
    }
    std::env::set_var("WRQ_RECONNECT_SECS", "1");
    let mut client = Client { calls: 0 };
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO)),
    };
    let mut out = Vec::new();
    let result = follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut out,
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap_err();
    assert!(result.is::<crate::transport::ConnectionFault>());
    assert_eq!(out, b"firstlast");
    assert_eq!(client.calls, 2);
}

struct ProgressOutage {
    progress: VecDeque<bool>,
    calls: usize,
    leave_queue: bool,
}

impl ReplayClient for ProgressOutage {
    fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
        self.calls += 1;
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 0, offset: 0 },
            gap: false,
            ended: self.progress.is_empty(),
            exit_code: Some(0),
            phase: if self.leave_queue && self.calls == 2 {
                "running"
            } else {
                "queued"
            }
            .into(),
            more: false,
        })
    }
    fn progress(&mut self, _: &str) -> Result<Option<String>> {
        if self.progress.pop_front().unwrap() {
            Ok(Some("queued".into()))
        } else {
            Err(crate::transport::HttpFault("503".into()).into())
        }
    }
}

fn progress_outage(sequence: &[bool], window: &str) -> Result<i32> {
    std::env::set_var("WRQ_RECONNECT_SECS", window);
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO)),
    };
    follow_job(
        &mut ProgressOutage {
            progress: sequence.iter().copied().collect(),
            calls: 0,
            leave_queue: false,
        },
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
}

#[test]
fn a_progress_outage_shorter_than_the_window_is_survived() {
    assert_eq!(progress_outage(&[false, true], "2").unwrap(), 0);
}

#[test]
fn a_successful_progress_read_resets_the_progress_window() {
    assert_eq!(
        progress_outage(&[false, true, false, true], "2").unwrap(),
        0
    );
}

#[test]
fn leaving_the_queue_does_not_reset_a_progress_outage() {
    std::env::set_var("WRQ_RECONNECT_SECS", "1");
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO)),
    };
    let error = follow_job(
        &mut ProgressOutage {
            progress: [false, false, true].into(),
            calls: 0,
            leave_queue: true,
        },
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap_err();
    assert!(error.is::<crate::transport::ConnectionFault>());
}

#[test]
fn replay_completion_survives_a_sustained_progress_outage() {
    struct Client(usize);
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.0 += 1;
            Ok(Chunk {
                text: if self.0 == 1 { "first" } else { "last" }.into(),
                stream: Some(wrq_runner::Stream::Stdout),
                service: None,
                next: Cursor {
                    seq: self.0 as u64,
                    offset: 0,
                },
                gap: false,
                ended: self.0 == 2,
                exit_code: Some(7),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Err(crate::transport::HttpFault("503".into()).into())
        }
    }
    std::env::set_var("WRQ_RECONNECT_SECS", "2");
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: elapsed.clone(),
    };
    let mut output = Vec::new();
    let code = follow_job(
        &mut Client(0),
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut output,
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap();
    assert_eq!(code, 7);
    assert_eq!(output, b"firstlast");
    assert_eq!(elapsed.get(), Duration::from_secs(1));
}

#[test]
fn the_progress_retry_stops_when_the_reconnect_window_is_exhausted() {
    struct Client;
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor { seq: 0, offset: 0 },
                gap: false,
                ended: false,
                exit_code: None,
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Err(crate::transport::HttpFault("503".into()).into())
        }
    }
    std::env::set_var("WRQ_RECONNECT_SECS", "0");
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO)),
    };
    let error = follow_job(
        &mut Client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap_err();
    assert!(error.is::<crate::transport::ConnectionFault>());
    assert!(error.to_string().contains("gave up"));
}

#[test]
fn a_progress_read_failure_during_the_sleep_is_retried() {
    struct Client {
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
        replay: usize,
        progress: usize,
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.replay += 1;
            if self.replay == 1 {
                self.elapsed.set(Duration::from_secs(61));
            }
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor { seq: 0, offset: 0 },
                gap: false,
                ended: self.progress >= 3,
                exit_code: Some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            self.progress += 1;
            if self.progress == 2 {
                return Err(crate::transport::HttpFault("503".into()).into());
            }
            Ok(Some("queued".into()))
        }
    }
    std::env::set_var("WRQ_PROGRESS_SECS", "1");
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: elapsed.clone(),
    };
    let mut client = Client {
        elapsed,
        replay: 0,
        progress: 0,
    };
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap();
    assert!(client.progress >= 3);
    assert_eq!(client.replay, 3);
}

#[test]
fn progress_read_retries_a_503() {
    struct Client {
        replay_calls: usize,
        progress_calls: usize,
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.replay_calls += 1;
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor { seq: 0, offset: 0 },
                gap: false,
                ended: self.progress_calls >= 2,
                exit_code: Some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            self.progress_calls += 1;
            if self.progress_calls == 1 {
                return Err(crate::transport::HttpFault("503".into()).into());
            }
            Ok(Some("queued".into()))
        }
    }
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed,
    };
    let mut client = Client {
        replay_calls: 0,
        progress_calls: 0,
    };
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap();
    assert!(client.progress_calls >= 2);
    assert!(String::from_utf8(err).unwrap().contains("queued"));
}
