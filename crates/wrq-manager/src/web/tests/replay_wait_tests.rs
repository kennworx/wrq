use super::{log, request, Fixture};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

const EOF: &str = "/api/v1/client/replay?id=job-1&seq=4097&offset=0&attempt=1";
const ORDINARY: &str = "/api/v1/client/version";

#[path = "replay_listener_tests.rs"]
mod replay_listener_tests;

fn wait_for(check: impl Fn() -> bool) {
    let guard = Instant::now() + Duration::from_secs(2);
    while !check() {
        assert!(Instant::now() < guard, "expected HTTP event");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
    }
}

#[test]
fn persistent_replay_overflow_leaves_the_last_ordinary_handler_available() {
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let context = http.client_list_context();
    let _full = context.replay_dispatch.reserve_all();
    let address = http.address();
    // These operations cannot finish until the test polls the coordinator again.
    let blockers: Vec<_> = (1..=31).map(|admitted| {
        let mut stream = TcpStream::connect(&address).unwrap();
        write!(stream, "POST /api/v1/jobs/job-1/cancel HTTP/1.1\r\nHost: fixture\r\nContent-Length: 0\r\n\r\n").unwrap();
        // Let each connection reach admission before opening the next.
        wait_for(|| context.active_http.load(Ordering::Acquire) == admitted);
        stream
    }).collect();
    // Even with replay capacity saturated, ordinary handlers remain available
    // and replay overflow returns a clean 503.
    let mut overflow = TcpStream::connect(&address).unwrap();
    overflow
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        overflow,
        "GET {EOF} HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    overflow.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 503"), "{reply}");
    assert_eq!(request(&address, "GET", ORDINARY, "").0, 200);
    drop(http);
    drop(blockers);
}

#[test]
fn deferred_replay_responses_appear_in_http_route_costs() {
    let fixture = replay_fixture();
    let (status, _, body) = fixture.raw("GET", EOF);
    assert_eq!(status, 200);
    assert_eq!(fixture.json("GET", EOF, "body").0, 400);
    let dispatch = &fixture.replay_context.replay_dispatch;
    wait_for(|| dispatch.all_slots_available());
    let _full = dispatch.reserve_all();
    assert_eq!(fixture.raw("GET", EOF).0, 503);

    let (status, report) = fixture.get(ORDINARY);
    assert_eq!(status, 200);
    let rows = report["http_route_costs"].as_array().unwrap();
    for class in ["2xx", "4xx", "5xx"] {
        let row = rows
            .iter()
            .find(|row| row["route"] == crate::replay_http::PATH && row["status_class"] == class)
            .unwrap_or_else(|| panic!("missing replay {class}: {rows:?}"));
        assert_eq!(row["requests"], 1);
        assert!(row["response_bytes"].as_u64().unwrap() > 0);
        if class == "2xx" {
            assert_eq!(row["response_bytes"], body.len());
            assert!(row["p50_us"].as_u64().unwrap() >= 1_000_000);
        }
    }
}

#[test]
fn replay_rejects_unexpected_request_bodies_before_waiting() {
    let fixture = Fixture::new();
    assert_eq!(fixture.json("GET", EOF, "body").0, 400);
    for headers in [
        "Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        "Connection: Upgrade\r\nUpgrade: example\r\n",
    ] {
        assert_eq!(fixture.raw_with_headers("GET", EOF, headers).0, 400);
    }
    assert_eq!(
        fixture
            .replay_context
            .poll_clock
            .replay_parked
            .load(Ordering::Acquire),
        0
    );
}

#[test]
fn build_feed_waits_until_the_mirrored_attempt_is_visible() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    let seq = crate::build_log::ATTEMPT_BASE + 1;
    let path = format!("/api/v1/client/replay?id=job-1&seq={seq}&offset=0&attempt=1");
    let clock = &fixture.replay_context.poll_clock;
    thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        let client = &fixture;
        scope.spawn(move || {
            send.send(client.raw_with_headers("GET", &path, "wrq-build-feed: 1\r\n"))
                .unwrap()
        });
        wait_for(|| clock.replay_parked.load(Ordering::Acquire) == 1);
        log(&fixture, &[(1, "Stdout", "mirrored", true)], false);
        assert!(matches!(
            receive.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        fixture.configure(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap());
        });
        let (status, _, body) = receive.recv_timeout(Duration::from_millis(500)).unwrap();
        assert_eq!(status, 200);
        let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["text"], "mirrored\n");
        assert_eq!(reply["next"]["seq"], seq + 1);
    });
}

#[test]
fn failed_deadline_read_still_accounts_for_the_parked_time() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    log(&fixture, &[(1, "Stdout", "old", true)], false);
    let clock = &fixture.replay_context.poll_clock;
    thread::scope(|scope| {
        let reply = scope.spawn(|| fixture.raw("GET", EOF));
        wait_for(|| clock.replay_parked.load(Ordering::Acquire) == 1);
        std::fs::write(
            fixture.root.path().join("attempts/attempts.sqlite"),
            b"broken",
        )
        .unwrap();
        assert_eq!(reply.join().unwrap().0, 500);
    });
    assert!(
        fixture
            .replay_context
            .replay_dispatch
            .last_parked()
            .unwrap()
            >= Duration::from_millis(900)
    );
}

#[cfg(target_os = "linux")]
fn loaded() -> Fixture {
    let fixture = Fixture::spawn(
        |coordinator| {
            let running = coordinator.state.jobs.get_mut("job-1").unwrap();
            running.phase = wrq_runner::Phase::Running;
            running.outcome = None;
            let mut job = running.clone();
            for index in 1..100 {
                job.id = format!("running-{index}");
                coordinator.state.jobs.insert(job.id.clone(), job.clone());
            }
            job.phase = wrq_runner::Phase::Ended;
            job.outcome = Some(wrq_runner::Outcome::Passed);
            job.ended_ms = Some(1);
            for index in 0..7000 {
                job.id = format!("ended-{index}");
                coordinator.state.jobs.insert(job.id.clone(), job.clone());
            }
        },
        |_| std::sync::Arc::new(crate::http_attempt_log::NoHistory),
        false,
    );
    log(
        &fixture,
        &(1..=4096)
            .map(|seq| (seq, "Stdout", "retained output record", true))
            .collect::<Vec<_>>(),
        false,
    );
    fixture
}

fn replay_fixture() -> Fixture {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    log(&fixture, &[(4096, "Stdout", "retained", true)], false);
    fixture
}

fn drive(fixture: &Fixture, requests: u32) -> (usize, usize) {
    // Warm the index before testing the empty wait, not first-read preparation.
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=4096&offset=0&attempt=1")
            .0,
        200
    );
    let start = Instant::now();
    thread::scope(|scope| {
        let mut clients = std::collections::VecDeque::new();
        let mut held = 0;
        let mut refusals = 0;
        let mut finish = |client: thread::ScopedJoinHandle<'_, (u16, serde_json::Value)>| {
            let (status, reply) = client.join().unwrap();
            if status == 503 {
                refusals += 1;
            } else {
                assert_eq!(status, 200, "{reply}");
                assert!(reply["stream"].is_null(), "{reply}");
            }
        };
        for index in 0..requests {
            wrq_runner::clock::sleep_blocking(
                (start + Duration::from_micros(u64::from(index) * 62_500))
                    .saturating_duration_since(Instant::now()),
            );
            clients.push_back(scope.spawn(|| request(&fixture.address, "GET", EOF, "")));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(40));
            held = held.max(fixture.active_http.load(Ordering::Acquire));
            assert_eq!(fixture.get(ORDINARY).0, 200);
            if clients.len() > 8 {
                finish(clients.pop_front().unwrap());
            }
        }
        clients.into_iter().for_each(finish);
        (held, refusals)
    })
}

#[test]
fn replay_eof_does_not_hold_an_http_thread() {
    // The 7,000-job fixture is used for the explicit process measurement below.
    // This timing regression needs only one retained attempt and concurrent callers.
    let (held, refused) = drive(&replay_fixture(), 4);
    assert_eq!(refused, 0);
    assert_eq!(
        held, 0,
        "EOF replays occupied {held} HTTP threads while waiting"
    );
}

// r[verify api.replay-completion]
#[test]
fn replay_empty_and_published_replies_preserve_legacy_bytes() {
    const LEGACY: &str = "/api/v1/client/replay?id=job-1&seq=2&offset=0";
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    log(&fixture, &[(1, "Stdout", "old", true)], false);
    let started = Instant::now();
    let (status, _, body) = fixture.raw("GET", LEGACY);
    assert_eq!(status, 200);
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "an old client can replay more than once per second: {:?}",
        started.elapsed()
    );
    assert_eq!(body, br#"{"next":{"seq":2,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"running","more":false,"attempt":1,"attempt_changed":false}"#);

    let clock = &fixture.replay_context.poll_clock;
    let before = clock.replay_checks.load(Ordering::Relaxed);
    let count = clock.replay_parked.load(Ordering::Acquire);
    thread::scope(|scope| {
        let response = scope.spawn(|| fixture.raw("GET", LEGACY));
        let guard = Instant::now() + Duration::from_secs(2);
        while clock.replay_parked.load(Ordering::Acquire) == count {
            assert!(Instant::now() < guard, "replay did not park");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
        }
        // Publishing another attempt or rewriting only metadata must not trigger a recheck.
        wrq_runner::publish_log(&fixture.root.path().join("attempts/job-2"), 2);
        log(&fixture, &[(1, "Stdout", "old", true)], false);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
        assert_eq!(clock.replay_checks.load(Ordering::Relaxed) - before, 1);
        log(
            &fixture,
            &[(1, "Stdout", "old", true), (2, "Stdout", "new", true)],
            false,
        );
        let (status, _, body) = response.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, br#"{"next":{"seq":3,"offset":0},"text":"new\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"phase":"running","more":false,"attempt":1,"attempt_changed":false}"#);
    });
    assert_eq!(clock.replay_checks.load(Ordering::Relaxed) - before, 2);
    assert_eq!(clock.publication_wakes.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), 0);

    // Axum also serves HEAD via the GET handler; it must use the same dispatch.
    let (status, _, body) = fixture.raw("HEAD", LEGACY);
    assert_eq!(status, 200);
    assert_eq!(body, b"");
}

#[test]
fn replay_deadline_reads_a_cancellation_even_without_a_log_event() {
    let fixture = Fixture::new();
    let clock = &fixture.replay_context.poll_clock;
    thread::scope(|scope| {
        let pending = scope.spawn(|| fixture.get("/api/v1/client/replay?id=job-1&seq=1&offset=0"));
        let guard = Instant::now() + Duration::from_secs(2);
        while clock.replay_parked.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < guard, "replay did not park");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
        }
        assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 200);
        let (status, reply) = pending.join().unwrap();
        assert_eq!(status, 200);
        assert_eq!(reply["ended"], true);
        assert_eq!(reply["exit_code"], 130);
    });
}

// r[verify api.replay-pressure]
#[test]
fn replay_eof_burst_leaves_room_for_ordinary_calls() {
    let fixture = replay_fixture();
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=4096&offset=0&attempt=1")
            .0,
        200
    );
    thread::scope(|scope| {
        let clients: Vec<_> = (0..40)
            .map(|_| {
                let fixture = &fixture;
                let client = scope.spawn(move || fixture.get(EOF).0);
                wrq_runner::clock::sleep_blocking(Duration::from_millis(2));
                client
            })
            .collect();
        assert_eq!(fixture.get(ORDINARY).0, 200);
        for client in clients {
            assert_eq!(client.join().unwrap(), 200);
        }
    });
}

#[cfg(target_os = "linux")]
fn cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    stat.rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|field| field.parse::<u64>().unwrap())
        .sum()
}

// One in-flight EOF request per old client, immediately repeated with the same cursor.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "manual 30-second process CPU measurement with ten unpaced clients"]
fn measure_ten_unpaced_replay_clients() {
    let fixture = loaded();
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=4096&offset=0&attempt=1")
            .0,
        200
    );
    let before = cpu_ticks();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(30);
    thread::scope(|scope| {
        let clients: Vec<_> = (0..10)
            .map(|_| {
                scope.spawn(|| {
                    let mut replies = 0;
                    while Instant::now() < deadline {
                        let (status, reply) = fixture.get(EOF);
                        assert_eq!(status, 200, "{reply}");
                        assert_eq!(reply["stream"], serde_json::Value::Null);
                        if Instant::now() < deadline {
                            replies += 1;
                        }
                    }
                    replies
                })
            })
            .collect();
        let mut held = 0;
        for index in 0..300 {
            let sample = start + Duration::from_millis(index * 100 + 50);
            wrq_runner::clock::sleep_blocking(sample.saturating_duration_since(Instant::now()));
            held = held.max(fixture.active_http.load(Ordering::Acquire));
        }
        wrq_runner::clock::sleep_blocking(deadline.saturating_duration_since(Instant::now()));
        let elapsed = start.elapsed();
        let ticks = cpu_ticks() - before;
        let replies: u32 = clients
            .into_iter()
            .map(|client| client.join().unwrap())
            .sum();
        eprintln!("unpaced: wall={:.3}s cpu_ticks={ticks} replies={replies} replies_per_sec={:.3} held_http={held}", elapsed.as_secs_f64(), f64::from(replies) / elapsed.as_secs_f64());
    });
}
