use super::{follow_job, Chunk, Cursor, ReplayClient};
use anyhow::Result;
use std::collections::VecDeque;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

struct ProgressClock {
    start: std::time::Instant,
    elapsed: std::rc::Rc<std::cell::Cell<Duration>>,
}
impl super::Sleeper for ProgressClock {
    fn now(&self) -> std::time::Instant {
        self.start + self.elapsed.get()
    }
    fn sleep(&mut self, duration: Duration) {
        self.elapsed.set(self.elapsed.get() + duration);
    }
}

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

#[test]
fn generated_replay_maps_cursor_and_chunk() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/replay?id=job&seq=4&offset=2");
        request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":5,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":true,"ended":true,"exit_code":7,"phase":"ended","more":true}"#)).unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let reply = client.replay("job", Cursor { seq: 4, offset: 2 }).unwrap();
    assert_eq!(reply.text, "hello\n");
    assert_eq!(reply.next, Cursor { seq: 5, offset: 0 });
    assert_eq!(reply.stream, Some(wrq_runner::Stream::Stdout));
    assert_eq!(reply.service.as_deref(), Some("job"));
    assert!(reply.gap && reply.ended);
    assert_eq!(reply.exit_code, Some(7));
    assert_eq!(reply.phase, "ended");
    assert!(reply.more);
    thread.join().unwrap();
}

#[test]
fn generated_replay_refusal_is_not_a_connection_fault() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string("denied").with_status_code(403))
            .unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let error = client
        .replay("job", Cursor { seq: 0, offset: 0 })
        .err()
        .unwrap();
    assert!(error.is::<crate::transport::RemoteFault>());
    thread.join().unwrap();
}

#[test]
fn generated_replay_classifies_streams_and_errors() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for (body, status) in [
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"stderr","service":"job","gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"marker","service":null,"gap":false,"ended":false,"exit_code":null,"phase":"running","more":false}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"unknown","service":null,"gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            ("invalid json", 200),
            ("unavailable", 503),
            ("404 page not found", 404),
        ] {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let cursor = Cursor { seq: 0, offset: 0 };
    let old_reply = client.replay("job", cursor).unwrap();
    assert_eq!(old_reply.stream, Some(wrq_runner::Stream::Stderr));
    assert_eq!(old_reply.phase, "");
    assert!(old_reply.more);
    let reply = client.replay("job", cursor).unwrap();
    assert_eq!(reply.stream, Some(wrq_runner::Stream::Marker));
    assert_eq!(reply.phase, "running");
    assert!(!reply.more);
    assert!(client.replay("job", cursor).is_err());
    let empty = client.replay("job", cursor).unwrap();
    assert_eq!(empty.phase, "");
    assert!(!empty.more);
    let decode = client.replay("job", cursor).err().unwrap();
    assert!(!decode.is::<crate::transport::HttpFault>());
    assert!(decode.to_string().contains("could not be decoded"));
    for _ in 0..2 {
        assert!(client
            .replay("job", cursor)
            .err()
            .unwrap()
            .is::<crate::transport::HttpFault>());
    }
    thread.join().unwrap();
}

#[test]
fn generated_replay_preserves_remote_errors_and_transport_cuts() {
    use std::io::{Read, Write};
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("no such job".into()),
        code: 64,
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(body).with_status_code(404))
            .unwrap();
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string("failed").with_status_code(500))
            .unwrap();
    });
    let cursor = Cursor { seq: 0, offset: 0 };
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let error = client.replay("job", cursor).err().unwrap();
    assert_eq!(
        error
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .message,
        "no such job"
    );
    assert_eq!(
        client
            .replay("job", cursor)
            .err()
            .unwrap()
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        70
    );
    thread.join().unwrap();
    let mut malformed = super::HttpReplay::new("http://runner?bad".into(), Duration::from_secs(1));
    assert!(malformed.replay("job", cursor).is_err());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0; 1024];
        assert!(socket.read(&mut buffer).unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}")
            .unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    assert!(client
        .replay("job", cursor)
        .err()
        .unwrap()
        .is::<crate::transport::HttpFault>());
    thread.join().unwrap();
}

#[test]
fn reports_progress_while_following() {
    struct ProgressFake(usize);
    impl ReplayClient for ProgressFake {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.0 += 1;
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor {
                    seq: self.0 as u64,
                    offset: 0,
                },
                gap: false,
                ended: self.0 == 2,
                exit_code: (self.0 == 2).then_some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Ok(Some("queued, position 2".into()))
        }
    }
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut err = Vec::new();
    follow_job(
        &mut ProgressFake(0),
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert_eq!(err, b"wrq: job job queued, position 2\n");
}

#[test]
fn progress_is_optional_for_replay_clients() {
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut client = Fake(VecDeque::from([
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 1, offset: 0 },
            gap: false,
            ended: false,
            exit_code: None,
            phase: "queued".into(),
            more: false,
        }),
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 1, offset: 0 },
            gap: false,
            ended: true,
            exit_code: Some(0),
            phase: "ended".into(),
            more: false,
        }),
    ]));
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
        &mut |_| {},
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert_eq!(err, b"");
}

struct Fake(VecDeque<Result<Chunk>>);
impl ReplayClient for Fake {
    fn replay(&mut self, _id: &str, _cursor: Cursor) -> Result<Chunk> {
        self.0.pop_front().expect("unexpected replay")
    }
}

#[test]
fn follows_chunks_after_retry_and_reports_gap_and_end() {
    let chunk = |seq, text: &str, gap, ended, exit_code| Chunk {
        text: text.into(),
        stream: Some(wrq_runner::Stream::Stdout),
        service: Some("job".into()),
        next: Cursor { seq, offset: 0 },
        gap,
        ended,
        exit_code,
        phase: "queued".into(),
        more: false,
    };
    let mut client = Fake(VecDeque::from([
        Ok(chunk(1, "first\n", false, false, None)),
        Err(crate::transport::HttpFault("connection cut".into()).into()),
        Ok(chunk(1, "first\n", false, false, None)),
        Ok(chunk(4, "last\n", true, true, Some(7))),
    ]));
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut out,
            &mut err,
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {}
        )
        .unwrap(),
        7
    );
    assert_eq!(out, b"first\nlast\n");
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("wrq: output omitted by retention\n"));
}

#[test]
fn output_matches_exec_for_streams_and_sidecars() {
    use wrq_runner::{LogLine, Stream};
    let lines = vec![
        LogLine {
            sequence: 1,
            newline: true,
            timestamp_ms: 0,
            service: "job".into(),
            stream: Stream::Stdout,
            text: "out".into(),
        },
        LogLine {
            sequence: 2,
            newline: true,
            timestamp_ms: 0,
            service: "job".into(),
            stream: Stream::Stderr,
            text: "err".into(),
        },
        LogLine {
            sequence: 3,
            newline: true,
            timestamp_ms: 0,
            service: "sidecar".into(),
            stream: Stream::Stdout,
            text: "hidden".into(),
        },
        LogLine {
            sequence: 4,
            newline: true,
            timestamp_ms: 0,
            service: String::new(),
            stream: Stream::Marker,
            text: "wrq: output omitted by retention".into(),
        },
    ];
    for main in [Some("job"), None] {
        let mut expected_out = Vec::new();
        let mut expected_err = Vec::new();
        crate::client::replay(lines.clone(), main, &mut expected_out, &mut expected_err).unwrap();
        let mut client = Fake(
            lines
                .iter()
                .map(|line| {
                    Ok(Chunk {
                        text: if line.stream == Stream::Marker {
                            String::new()
                        } else if line.newline {
                            format!("{}\n", line.text)
                        } else {
                            line.text.clone()
                        },
                        stream: Some(line.stream),
                        service: Some(line.service.clone()),
                        next: Cursor {
                            seq: line.sequence + 1,
                            offset: 0,
                        },
                        gap: line.stream == Stream::Marker,
                        ended: line.sequence == 4,
                        exit_code: (line.sequence == 4).then_some(0),
                        phase: "queued".into(),
                        more: false,
                    })
                })
                .collect(),
        );
        let mut out = Vec::new();
        let mut err = Vec::new();
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 1, offset: 0 },
            main,
            &mut out,
            &mut err,
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!((out, err), (expected_out, expected_err));
    }
}

#[test]
fn long_sleep_stops_promptly_on_interrupt() {
    let stop = AtomicBool::new(false);
    let mut sleeps = Vec::new();
    super::sleep_interruptibly(Duration::from_secs(10), &stop, &mut |duration| {
        sleeps.push(duration);
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(sleeps, [Duration::from_millis(100)]);
}

#[test]
fn idle_waits_then_interrupts_before_next_replay() {
    let stop = AtomicBool::new(false);
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: String::new(),
        stream: None,
        service: None,
        next: Cursor { seq: 0, offset: 0 },
        gap: false,
        ended: false,
        exit_code: None,
        phase: "queued".into(),
        more: false,
    })]));
    let mut waits = Vec::new();
    let result = follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Duration::from_millis(20),
        &mut |duration| {
            waits.push(duration);
            stop.store(true, Ordering::Relaxed);
        },
    );
    assert!(result.unwrap_err().is::<std::io::Error>());
    assert_eq!(waits.len(), 1);
    assert!(waits[0] <= Duration::from_secs(1));
    assert!(waits[0] >= Duration::from_millis(900));
}

#[test]
fn unterminated_stderr_gets_a_newline() {
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: "error".into(),
        stream: Some(wrq_runner::Stream::Stderr),
        service: Some("job".into()),
        next: Cursor { seq: 2, offset: 0 },
        gap: false,
        ended: true,
        exit_code: Some(1),
        phase: "ended".into(),
        more: false,
    })]));
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 1, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(err, b"error\n");
}

#[test]
fn refusal_and_missing_exit_code_are_errors() {
    for item in [
        Err(anyhow::anyhow!("refused")),
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 0, offset: 0 },
            gap: false,
            ended: true,
            exit_code: None,
            phase: "ended".into(),
            more: false,
        }),
    ] {
        let mut client = Fake(VecDeque::from([item]));
        let error = follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut Vec::new(),
            &mut Vec::new(),
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(!error.is::<crate::transport::ConnectionFault>());
    }
}

#[test]
fn expired_contact_is_a_connection_fault() {
    std::env::set_var("WRQ_RECONNECT_SECS", "0");
    let mut client = Fake(VecDeque::from([Err(crate::transport::HttpFault(
        "cut".into(),
    )
    .into())]));
    let mut err = Vec::new();
    let error = follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap_err();
    std::env::remove_var("WRQ_RECONNECT_SECS");
    assert!(error.is::<crate::transport::ConnectionFault>());
    assert!(error.to_string().contains("gave up after waiting 0 s"));
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("lost the coordinator, reconnecting"));
}

#[test]
fn immediately_ended_job_returns_exit_code() {
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: String::new(),
        stream: None,
        service: None,
        next: Cursor { seq: 0, offset: 0 },
        gap: false,
        ended: true,
        exit_code: Some(0),
        phase: "ended".into(),
        more: false,
    })]));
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
            &mut |_| {}
        )
        .unwrap(),
        0
    );
}
