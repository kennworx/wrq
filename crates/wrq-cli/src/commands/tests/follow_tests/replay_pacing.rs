#[test]
fn initial_slow_progress_counts_toward_replay_pace() {
    struct Client {
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
        calls: usize,
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.calls += 1;
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor { seq: 0, offset: 0 },
                gap: false,
                ended: self.calls == 2,
                exit_code: (self.calls == 2).then_some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            self.elapsed
                .set(self.elapsed.get() + Duration::from_secs(2));
            Ok(Some("queued".into()))
        }
    }
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start: std::time::Instant::now(),
        elapsed: elapsed.clone(),
    };
    let mut client = Client {
        elapsed: elapsed.clone(),
        calls: 0,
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
    assert_eq!(client.calls, 2);
    assert_eq!(elapsed.get(), Duration::from_secs(2));
}

#[test]
fn slow_progress_yields_to_replay_deadline() {
    struct Client {
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
        calls: usize,
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            anyhow::bail!("unexpected replay")
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            self.calls += 1;
            anyhow::ensure!(self.calls <= 10, "progress starved replay");
            self.elapsed
                .set(self.elapsed.get() + Duration::from_secs(1));
            Ok(Some("queued".into()))
        }
    }
    let start = std::time::Instant::now();
    let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let mut clock = ProgressClock {
        start,
        elapsed: elapsed.clone(),
    };
    let mut client = Client {
        elapsed: elapsed.clone(),
        calls: 0,
    };
    let mut last = Some(start);
    super::sleep_with_progress(
        &mut client,
        "job",
        "queued",
        &mut Vec::new(),
        &mut last,
        Duration::from_secs(1),
        Duration::from_secs(3),
        &AtomicBool::new(false),
        &mut clock,
    )
    .unwrap();
    assert_eq!(elapsed.get(), Duration::from_secs(3));
    assert_eq!(client.calls, 1);
}

#[test]
fn queued_progress_continues_during_a_long_pace_sleep() {
    struct Clock {
        start: std::time::Instant,
        elapsed: Duration,
    }
    impl super::Sleeper for Clock {
        fn now(&self) -> std::time::Instant {
            self.start + self.elapsed
        }
        fn sleep(&mut self, duration: Duration) {
            self.elapsed += duration;
        }
    }
    struct Client;
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            anyhow::bail!("unexpected replay")
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Ok(Some("queued".into()))
        }
    }
    let start = std::time::Instant::now();
    let mut clock = Clock {
        start,
        elapsed: Duration::ZERO,
    };
    let mut last = Some(start);
    let mut err = Vec::new();
    super::sleep_with_progress(
        &mut Client,
        "job",
        "queued",
        &mut err,
        &mut last,
        Duration::from_secs(3),
        Duration::from_secs(10),
        &AtomicBool::new(false),
        &mut clock,
    )
    .unwrap();
    assert_eq!(clock.elapsed, Duration::from_secs(10));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "wrq: job job queued\n".repeat(3)
    );
    assert_eq!(last, Some(start + Duration::from_secs(9)));
}

#[test]
fn progress_schedule_is_due_immediately_then_at_the_interval() {
    let start = std::time::Instant::now();
    assert!(super::progress_due(None, Duration::from_secs(10), start));
    assert!(!super::progress_due(
        Some(start),
        Duration::from_secs(10),
        start + Duration::from_secs(9)
    ));
    assert!(super::progress_due(
        Some(start),
        Duration::from_secs(10),
        start + Duration::from_secs(10)
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the fake clock checks the full queued-to-ended sequence"
)]
fn queued_progress_uses_clock_and_running_only_prints_new_output() {
    struct Clock {
        start: std::time::Instant,
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
    }
    impl super::Sleeper for Clock {
        fn now(&self) -> std::time::Instant {
            self.start + self.elapsed.get()
        }
        fn sleep(&mut self, duration: Duration) {
            self.elapsed.set(self.elapsed.get() + duration);
        }
    }
    struct Client {
        count: usize,
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
        reports: std::rc::Rc<std::cell::RefCell<Vec<Duration>>>,
    }
    struct Output {
        elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
        writes: Vec<Duration>,
        text: Vec<u8>,
    }
    impl std::io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes.push(self.elapsed.get());
            self.text.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl ReplayClient for Client {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.count += 1;
            let n = self.count;
            Ok(Chunk {
                text: if n == 23 {
                    "log\n".into()
                } else {
                    String::new()
                },
                stream: (n == 23).then_some(wrq_runner::Stream::Stdout),
                service: None,
                next: Cursor {
                    seq: u64::from(n >= 23),
                    offset: 0,
                },
                gap: false,
                ended: n == 26,
                exit_code: (n == 26).then_some(7),
                phase: if n <= 21 { "queued" } else { "running" }.into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            self.reports.borrow_mut().push(self.elapsed.get());
            Ok(Some("queued, position 9; waiting for general CPUs".into()))
        }
    }
    for (setting, expected) in [(None, 3), (Some("3"), 7)] {
        if let Some(setting) = setting {
            std::env::set_var("WRQ_PROGRESS_SECS", setting);
        } else {
            std::env::remove_var("WRQ_PROGRESS_SECS");
        }
        let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let reports = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut clock = Clock {
            start: std::time::Instant::now(),
            elapsed: elapsed.clone(),
        };
        let mut client = Client {
            count: 0,
            elapsed: elapsed.clone(),
            reports: reports.clone(),
        };
        let mut out = Output {
            elapsed: elapsed.clone(),
            writes: Vec::new(),
            text: Vec::new(),
        };
        let mut err = Vec::new();
        let code = follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut out,
            &mut err,
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut clock,
        )
        .unwrap();
        assert_eq!(code, 7);
        assert_eq!(out.text, b"log\n");
        assert_eq!(out.writes, [Duration::from_secs(22)]);
        let text = String::from_utf8(err).unwrap();
        assert_eq!(text.lines().count(), expected, "{text}");
        let step = if setting.is_some() { 3 } else { 10 };
        assert_eq!(
            *reports.borrow(),
            (0..expected)
                .map(|n| Duration::from_secs(n as u64 * step))
                .collect::<Vec<_>>()
        );
        assert_eq!(elapsed.get(), Duration::from_secs(25));
        assert!(text
            .lines()
            .all(|line| line == "wrq: job job queued, position 9; waiting for general CPUs"));
    }
    std::env::remove_var("WRQ_PROGRESS_SECS");
}

#[test]
fn pace_tracks_silence_backlog_and_failures() {
    use super::Pace;
    let mut pace = Pace::default();
    for (seconds, expected) in [(0, 1), (59, 1), (60, 5), (299, 5), (300, 10)] {
        assert_eq!(
            pace.next_sleep(Duration::from_secs(seconds), Duration::ZERO, false, false),
            Duration::from_secs(expected)
        );
    }
    assert_eq!(
        pace.next_sleep(
            Duration::from_secs(300),
            Duration::from_secs(300),
            false,
            false
        ),
        Duration::from_secs(1)
    );
    assert_eq!(
        pace.next_sleep(Duration::from_secs(300), Duration::ZERO, true, false),
        Duration::ZERO
    );
    for expected in [1, 2, 4, 8, 10, 10] {
        assert_eq!(
            pace.next_sleep(Duration::ZERO, Duration::ZERO, false, true),
            Duration::from_secs(expected)
        );
    }
    assert_eq!(
        pace.next_sleep(Duration::ZERO, Duration::ZERO, false, false),
        Duration::from_secs(1)
    );
}

#[test]
fn loop_resets_on_phase_and_output_and_drains_backlog() {
    struct Clock {
        start: std::time::Instant,
        elapsed: Duration,
        sleeps: Vec<Duration>,
    }
    impl super::Sleeper for Clock {
        fn now(&self) -> std::time::Instant {
            self.start + self.elapsed
        }
        fn sleep(&mut self, duration: Duration) {
            self.sleeps.push(duration);
            self.elapsed += duration;
        }
    }
    struct Script(usize);
    impl ReplayClient for Script {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.0 += 1;
            let n = self.0;
            Ok(Chunk {
                text: if n == 125 {
                    "log".into()
                } else {
                    String::new()
                },
                stream: (n == 125).then_some(wrq_runner::Stream::Stdout),
                service: None,
                next: Cursor {
                    seq: u64::from(n >= 125),
                    offset: 0,
                },
                gap: false,
                ended: n == 127,
                exit_code: (n == 127).then_some(0),
                phase: if n < 63 { "queued" } else { "running" }.into(),
                more: n == 126,
            })
        }
    }
    let mut clock = Clock {
        start: std::time::Instant::now(),
        elapsed: Duration::ZERO,
        sleeps: Vec::new(),
    };
    follow_job(
        &mut Script(0),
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
    assert_eq!(
        clock.sleeps[59..63],
        [
            Duration::from_secs(1),
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(1)
        ]
    );
    assert_eq!(
        clock.sleeps[122..125],
        [
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(1)
        ]
    );
    assert_eq!(clock.sleeps.len(), 125);
}

#[test]
#[expect(
    clippy::items_after_statements,
    reason = "the test's fake clock owns the renewal receiver"
)]
fn foreground_lease_renews_while_slow_poll_sleeps() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (send, receive) = std::sync::mpsc::channel();
    let server_thread = std::thread::spawn(move || {
        for _ in 0..2 {
            server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .respond(wrq_runner::test_http::Response::from_string(
                    r#"{"renewed":true}"#,
                ))
                .unwrap();
            send.send(()).unwrap();
        }
    });
    let guard = crate::lease::LeaseGuard::start(
        base,
        "job".into(),
        "/tree".into(),
        "secret".into(),
        Duration::from_millis(10),
        Duration::from_secs(1),
        Duration::from_secs(1),
    );
    struct Clock {
        start: std::time::Instant,
        elapsed: Duration,
        received: std::sync::mpsc::Receiver<()>,
    }
    impl super::Sleeper for Clock {
        fn now(&self) -> std::time::Instant {
            self.start + self.elapsed
        }
        fn sleep(&mut self, duration: Duration) {
            self.elapsed += duration;
            if duration == Duration::from_secs(10) {
                for _ in 0..2 {
                    self.received.recv_timeout(Duration::from_secs(2)).unwrap();
                }
            }
        }
    }
    struct Silent(usize);
    impl ReplayClient for Silent {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.0 += 1;
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor { seq: 0, offset: 0 },
                gap: false,
                ended: self.0 == 110,
                exit_code: (self.0 == 110).then_some(0),
                phase: "running".into(),
                more: false,
            })
        }
    }
    let mut clock = Clock {
        start: std::time::Instant::now(),
        elapsed: Duration::ZERO,
        received: receive,
    };
    follow_job(
        &mut Silent(0),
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
    assert!(clock.elapsed >= Duration::from_secs(310));
    guard.finish().unwrap();
    server_thread.join().unwrap();
}
