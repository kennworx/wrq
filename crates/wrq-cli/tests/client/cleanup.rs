fn hold_container_removal(fixture: &Fixture) {
    let state = fixture.root().join("state");
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, op| {
            if op.starts_with("remove_container ") {
                let _ = fs::write(state.join("removal-started"), "");
                for _ in 0..150 {
                    if state.join("release-removal").exists() {
                        break;
                    }
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
                }
            }
            None
        });
}

#[test]
fn restart_reports_cleanup_while_removal_is_held() {
    use wrq_manager::Store;

    let mut fixture = Fixture::new();
    fixture.job("echo live; sleep 300", "30s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    let root = fixture.root();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let state = root.join("state");
    let store = wrq_manager::SqliteStore::open(&state.join("state.sqlite")).unwrap();
    let saved = store.load().unwrap().unwrap();
    assert_eq!(saved.jobs[&id].phase, wrq_runner::Phase::Running);
    assert!(!saved.jobs[&id].cleaning_up);
    assert_eq!(saved.ledger.running().len(), 1);
    drop(store);

    // Persist the runner's end, as if it exited between recording it and publishing the view.
    let fake = fixture.docker.as_ref().unwrap();
    let container = fake
        .docker(&["ps", "--quiet", "--filter", &format!("label=wrq.job={id}")])
        .text();
    assert!(!container.trim().is_empty());
    let stopped = fake.docker(&["stop", "--time", "0", container.trim()]);
    assert_eq!(stopped.code, 0, "{stopped:?}");
    let attempts = state.join("attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let mut ended = wrq_runner::AttemptStore::load_attempt(&db, &id)
        .unwrap()
        .unwrap();
    ended.phase = wrq_runner::Phase::Ended;
    ended.outcome = Some(wrq_runner::Outcome::Passed);
    ended.ended_ms = Some(ended.started_ms + 1);
    assert!(!ended.cleaned);
    wrq_runner::AttemptStore::save_attempt(&db, &ended, ended.started_ms + 1).unwrap();
    hold_container_removal(&fixture);
    fixture.spawn_server();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut output = String::new();
    while Instant::now() < deadline {
        if state.join("removal-started").is_file() {
            let listed = fixture.cmd(&["ls"]).output().unwrap();
            output = String::from_utf8_lossy(&listed.stdout).into_owned();
            if output.contains("Cleaning up") {
                break;
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let blocked = wrq_runner::read_attempt_readonly(&attempts, &id)
        .unwrap()
        .unwrap();
    let saved = wrq_manager::SqliteStore::open(&state.join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    fs::write(state.join("release-removal"), "").unwrap();
    assert!(fixture
        .cmd(&["wait", &id])
        .output()
        .unwrap()
        .status
        .success());
    assert!(state.join("removal-started").is_file(), "{}", fixture.log());
    assert!(!blocked.cleaned);
    assert_eq!(saved.ledger.running().len(), 1);
    assert!(
        output.contains("Cleaning up"),
        "{output}: {}",
        fixture.log()
    );
}

#[test]
fn slow_teardown_is_reported_as_cleaning_up_before_removal_finishes() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let fixture = Fixture::with_env(Fixture::DEFAULT_HOST, "2", &[("WRQ_HTTP_ADDR", &address)]);
    let root = fixture.root();
    let http_config = root.join("config-http");
    fs::create_dir_all(http_config.join("wrq")).unwrap();
    fs::write(
        http_config.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    hold_container_removal(&fixture);
    fixture.job("exit 23", "30s");
    let id = fixture.submit();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut responses = Vec::new();
    while Instant::now() < deadline {
        if root.join("state/removal-started").is_file() {
            responses = ["status", "ls"]
                .into_iter()
                .flat_map(|verb| [(verb, false), (verb, true)])
                .map(|(verb, http)| {
                    let mut cmd = fixture.cmd(&[verb]);
                    if verb == "status" {
                        cmd.arg(&id);
                    }
                    cmd.env("WRQ_TIMING", "1");
                    if http {
                        cmd.env("XDG_CONFIG_HOME", &http_config);
                    }
                    let output = cmd.output().unwrap();
                    (verb, http, output)
                })
                .collect();
            if responses.iter().all(|(_, _, output)| {
                String::from_utf8_lossy(&output.stdout).contains("Cleaning up")
            }) {
                break;
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let saved: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&root.join("state/attempts"), &id)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let get = |path: &str| {
        ureq::get(&format!("http://{address}{path}"))
            .timeout(Duration::from_secs(1))
            .call()
            .and_then(|response| response.into_string().map_err(Into::into))
    };
    let page = get("/api/v1/jobs");
    let detail = get(&format!("/api/v1/jobs/{id}"));
    let status = get(&format!("/api/v1/client/status?id={id}"));
    let ls = get(&format!("/api/v1/client/ls?id={id}"));
    fs::write(root.join("state/release-removal"), "").unwrap();
    let verdict = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(verdict.status.code(), Some(23));
    assert_eq!(saved["phase"], "Ended");
    assert_eq!(saved["cleaned"], false);
    assert_eq!(responses.len(), 4, "{}", fixture.log());
    for (verb, http, output) in responses {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr.contains(&format!("GET /api/v1/client/{verb}")),
            http,
            "{stderr}"
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("Cleaning up"), "{text}");
        assert!(!text.contains("no reading"), "{text}");
    }
    let page = page.unwrap();
    let detail = detail.unwrap();
    assert_previous_cleanup_wire(&id, &status.unwrap(), &ls.unwrap(), &page, &detail);
    let page: serde_json::Value = serde_json::from_str(&page).unwrap();
    let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
    for view in [&page[0], &detail] {
        assert_eq!(view["id"], id);
        assert_eq!(view["state"], "stopping");
        assert_eq!(view["cleaning_up"], true);
        assert!(view.get("cpu_reading_reason").is_none());
    }
    let detail: serde_json::Value =
        serde_json::from_str(&get(&format!("/api/v1/jobs/{id}")).unwrap()).unwrap();
    assert_eq!(detail["state"], "ended");
    assert!(detail.get("cleaning_up").is_none());
}

// Projections of the required phase and identity fields of the legacy
// ClientJob, ClientJobSummary, JobListRecord, and JobDetail. Like those
// generated readers, these fixtures ignore unknown fields (including cleaning_up).
fn assert_previous_cleanup_wire(id: &str, status: &str, ls: &str, page: &str, detail: &str) {
    #[derive(serde::Deserialize)]
    struct PreviousClient {
        jobs: Vec<PreviousClientJob>,
    }
    #[derive(serde::Deserialize)]
    struct PreviousClientJob {
        id: String,
        phase: wrq_runner::Phase,
        outcome: Option<wrq_runner::Outcome>,
    }
    #[derive(serde::Deserialize)]
    struct PreviousPageJob {
        id: String,
        state: String,
        live: bool,
    }
    for body in [status, ls] {
        let wire: PreviousClient = serde_json::from_str(body).unwrap();
        let [job] = wire.jobs.as_slice() else {
            panic!("expected one job: {body}");
        };
        assert_eq!(job.id, id);
        assert_eq!(job.phase, wrq_runner::Phase::Stopping);
        assert!(job.outcome.is_none());
    }
    let page: Vec<PreviousPageJob> = serde_json::from_str(page).unwrap();
    let [row] = page.as_slice() else {
        panic!("expected one page row");
    };
    let detail: PreviousPageJob = serde_json::from_str(detail).unwrap();
    for view in [row, &detail] {
        assert_eq!(view.id, id);
        assert_eq!(view.state, "stopping");
        assert!(view.live);
    }
}
