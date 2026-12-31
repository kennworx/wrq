// r[verify api.service-state]
#[test]
fn the_queue_route_answers_the_hold_and_what_a_restart_waits_for() {
    let fixture = Fixture::new();
    let (status, free) = fixture.get("/api/v1/queue");
    assert_eq!(status, 200, "{free}");
    assert_eq!(
        free,
        serde_json::json!({"queue_hold": null, "drain": {"jobs": [], "idle_in_s": 0}})
    );
    fixture.json("POST", "/api/v1/queue/hold", "{\"reason\":\"deploying\"}");
    let (_, held) = fixture.get("/api/v1/queue");
    assert_eq!(held["queue_hold"]["reason"], "deploying");
    assert_eq!(held["drain"]["idle_in_s"], 0);
    assert_eq!(fixture.json("POST", "/api/v1/queue", "").0, 405);
}

pub(crate) struct Fixture {
    pub(crate) root: tempfile::TempDir,
    address: String,
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
    commands: mpsc::Sender<Command>,
    handler_ids: Arc<std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
    ask_count: Arc<std::sync::atomic::AtomicUsize>,
    status_count: Arc<std::sync::atomic::AtomicUsize>,
    poll_clock: crate::http_replay::PollClockControl,
    active_http: Arc<std::sync::atomic::AtomicUsize>,
    replay_context: Arc<crate::http::ContextData>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_state(|_| {})
    }

    pub(crate) fn with_state(configure: impl FnOnce(&mut Manager<SqliteStore>)) -> Self {
        Self::with_source(configure, |_| Arc::new(crate::http_attempt_log::NoHistory))
    }

    fn with_three_attempts() -> Self {
        Self::with_source(
            |coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.attempt_number = 2;
                for attempt in 0..2 {
                    job.attempts.push(wrq_runner::AttemptEnd {
                        attempt,
                        exit_code: Some(0),
                        signal: wrq_runner::Signal::None,
                        oom_killed: false,
                        error: None,
                        reason: wrq_runner::EndReason::Exited,
                        ran_s: 1,
                        started_at: None,
                        ended_at: None,
                        waited_s: None,
                    });
                }
            },
            |root| {
                Arc::new(ThreeHistories {
                    root: root.to_owned(),
                })
            },
        )
    }

    fn with_history() -> Self {
        Self::with_source(
            |coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.attempt_number = 1;
                job.attempts.push(wrq_runner::AttemptEnd {
                    attempt: 0,
                    exit_code: Some(0),
                    signal: wrq_runner::Signal::None,
                    oom_killed: false,
                    error: None,
                    reason: wrq_runner::EndReason::Exited,
                    ran_s: 1,
                    started_at: None,
                    ended_at: None,
                    waited_s: None,
                });
            },
            |root| {
                Arc::new(TestHistory {
                    root: root.to_owned(),
                })
            },
        )
    }

    fn with_source(
        configure: impl FnOnce(&mut Manager<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Self {
        Self::spawn(configure, source, true)
    }

    fn spawn(
        configure: impl FnOnce(&mut Manager<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        publish_each_pass: bool,
    ) -> Self {
        Self::spawn_with_replay(configure, source, publish_each_pass, None)
    }

    fn spawn_with_replay(
        configure: impl FnOnce(&mut Manager<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        publish_each_pass: bool,
        replay: Option<std::net::TcpListener>,
    ) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
        configure(&mut coordinator);
        let mut http = crate::http::HttpServer::bind_with_source(
            "127.0.0.1:0",
            root.path(),
            "fixture",
            crate::http::ListSnapshots::shared("fixture"),
            source(root.path()),
        )
        .unwrap()
        .with_replay(replay)
        .unwrap();
        http.publish_list_snapshot(&mut coordinator);
        http.poll(&mut coordinator).unwrap();
        let address = http.address();
        let handler_ids = http.handler_ids();
        let ask_count = http.ask_count();
        let status_count = http.status_count();
        let poll_clock = http.poll_clock();
        let replay_context = http.client_list_context();
        let active_http = Arc::clone(&replay_context.active_http);
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&stop);
        let (commands, receive) = mpsc::channel::<Command>();
        let task = std::thread::spawn(move || {
            while !running.load(Ordering::Relaxed) {
                http.poll(&mut coordinator).unwrap();
                for command in receive.try_iter() {
                    match command {
                        Command::Call(request, reply) => {
                            let result = coordinator.handle(&request, crate::service::now());
                            http.publish_list_snapshot(&mut coordinator);
                            let _sent = reply.send(result);
                        }
                        Command::Configure(configure, reply) => {
                            configure(&mut coordinator);
                            http.publish_list_snapshot(&mut coordinator);
                            let _sent = reply.send(());
                        }
                    }
                }
                if publish_each_pass {
                    http.publish_list_snapshot(&mut coordinator);
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
            }
        });
        Self {
            root,
            address,
            stop,
            task: Some(task),
            commands,
            handler_ids,
            ask_count,
            status_count,
            poll_clock,
            active_http,
            replay_context,
        }
    }

    pub(crate) fn set_page_now(&self, now: u64) {
        *self.replay_context.page_now.lock().unwrap() = Some(now);
    }

    pub(crate) fn get(&self, path: &str) -> (u16, serde_json::Value) {
        self.json("GET", path, "")
    }

    fn call(&self, request: Request) -> anyhow::Result<crate::Response> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Call(Box::new(request), reply))
            .map_err(|_error| anyhow::anyhow!("fixture stopped"))?;
        receive.recv_timeout(Duration::from_secs(1))?
    }

    fn configure(&self, configure: impl FnOnce(&mut Manager<SqliteStore>) + Send + 'static) {
        let (reply, receive) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Configure(Box::new(configure), reply))
            .unwrap();
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    /// One request answered with its status, headers and raw body.
    pub(crate) fn raw(&self, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        self.raw_with_headers(method, path, "")
    }

    fn raw_with_headers(
        &self,
        method: &str,
        path: &str,
        headers: &str,
    ) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let mut socket = TcpStream::connect(&self.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.0\r\nHost: fixture\r\n{headers}\r\n"
        )
        .unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(response[..split].to_vec()).unwrap();
        let mut lines = head.lines();
        let status = lines.next().unwrap().split_whitespace().nth(1).unwrap();
        let headers = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        (
            status.parse().unwrap(),
            headers,
            response[split + 4..].to_vec(),
        )
    }

    pub(crate) fn json(&self, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
        request(&self.address, method, path, body)
    }
}

// r[verify api.snapshot-age]
#[test]
fn jobs_and_hosts_stamp_the_snapshot_they_actually_read() {
    let fixture = Fixture::spawn(
        |_| {},
        |_| Arc::new(crate::http_attempt_log::NoHistory),
        false,
    );
    let stamp = |path| {
        let (status, headers, _) = fixture.raw("GET", path);
        assert_eq!(status, 200);
        if path == "/api/v1/jobs" {
            assert!(headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("X-Wrq-Snapshot-Age-Ms") && value.parse::<u64>().is_ok()
            }));
        }
        let value = headers
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Snapshot"))
            .expect("snapshot publication header")
            .1;
        let (epoch, seq) = value.split_once(':').unwrap();
        (epoch.to_owned(), seq.parse::<u64>().unwrap())
    };
    let hosts = stamp("/api/v1/hosts");
    assert_eq!(hosts, stamp("/api/v1/jobs"));
    fixture.configure(|_| {});
    let jobs = stamp("/api/v1/jobs");
    assert_eq!(jobs, stamp("/api/v1/hosts"));
    assert_eq!(hosts.0, jobs.0);
    assert!(jobs.1 > hosts.1);
}

/// One HTTP/1.0 request to `address`, answered with its status and JSON body.
fn request(address: &str, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        socket,
        "{method} {path} HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap())
}

/// GET each of `paths` from a listener on `coordinator`, which the calling thread keeps polling.
pub(crate) fn get_while_serving(
    coordinator: &mut Manager<SqliteStore>,
    root: &std::path::Path,
    paths: Vec<String>,
) -> Vec<(u16, serde_json::Value)> {
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root, "fixture").unwrap();
    let address = http.address();
    let client = std::thread::spawn(move || {
        paths
            .iter()
            .map(|path| request(&address, "GET", path, ""))
            .collect::<Vec<_>>()
    });
    while !client.is_finished() {
        http.poll(coordinator).unwrap();
        wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
    }
    client.join().unwrap()
}

// r[verify api.pool-state]
#[test]
fn http_config_ledger_history_and_shared_controls() {
    let fixture = Fixture::new();
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(hosts[0]["host"], "fixture");
    assert_eq!(hosts[0]["general_cpus"], serde_json::json!([0, 1]));
    assert_eq!(hosts[0]["free_memory_mib"], 1024);
    assert_eq!(hosts[0]["usable_memory_mib"], 1024);
    assert_eq!(hosts[0]["state"], "up");
    assert_eq!(hosts[0]["waiting"][0]["id"], "job-1");
    let (_, config) = fixture.get("/api/v1/config");
    assert_eq!(config["config"]["general_cpus"], serde_json::json!([0, 1]));
    assert!(config["loaded_ms"].as_u64().unwrap() > 0);
    assert_eq!(config["config"]["history"]["keep_runs"], 50);
    assert_eq!(config["history"]["cap_bytes"], 1u64 << 30);
    assert_eq!(config["history"]["runs"], 0);
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", "{\"priority\":99}")
            .0,
        200
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["priority"], 99);
    assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 200);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["outcome"], "cancelled");
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", "{\"priority\":10}")
            .0,
        409
    );
    assert_eq!(
        fixture
            .get("/api/v1/history?project=test&worktree=%2Fa&kind=container&outcome=cancelled&from=0")
            .1["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let none = serde_json::json!({"total":0, "jobs":[]});
    assert_eq!(fixture.get("/api/v1/history?project=elsewhere").1, none);
    assert_eq!(fixture.get("/api/v1/history?to=0").1, none);
    assert_eq!(fixture.json("POST", "/api/v1/config", "{}").0, 405);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/cancel").0, 405);
    assert_eq!(
        fixture.json("PATCH", "/api/v1/jobs/job-1/priority", "{}").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?from=bad").0, 400);
}

fn log(fixture: &Fixture, lines: &[(u64, &str, &str, bool)], ended: bool) {
    write_log(&fixture.root.path().join("attempts/job-1"), lines, ended);
}

fn write_log(directory: &std::path::Path, lines: &[(u64, &str, &str, bool)], ended: bool) {
    let id = directory
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("job-1");
    let attempts = directory.parent().unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = id.into();
    attempt.host = "fixture".into();
    attempt.phase = if ended {
        wrq_runner::Phase::Ended
    } else {
        wrq_runner::Phase::Running
    };
    let max_seq = lines.last().map_or(0, |line| line.0);
    let mut value = serde_json::to_value(&attempt).unwrap();
    value["next_log_sequence"] = max_seq.into();
    let attempt: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
    let log_lines: Vec<wrq_runner::LogLine> = lines
        .iter()
        .map(|(sequence, stream, text, newline)| {
            serde_json::from_value(serde_json::json!({
                "sequence": sequence,
                "stream": stream,
                "text": text,
                "newline": newline,
                "timestamp": wrq_core::UnixMillis::from_millis(sequence * 1000).to_utc_text().unwrap(),
                "service": "job"
            }))
            .unwrap()
        })
        .collect();
    wrq_runner::save_attempt_with_logs_to_db(attempts, &attempt, &log_lines).unwrap();
    wrq_runner::publish_log(directory, max_seq);
}

pub(crate) fn get_build_feed(address: &str, id: &str, seq: u64, offset: u64) -> serde_json::Value {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket, "GET /api/v1/client/replay?id={id}&seq={seq}&offset={offset} HTTP/1.0\r\nHost: fixture\r\nwrq-build-feed: 1\r\n\r\n").unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
