#[test]
fn finished_wait_skips_large_log_unless_replay_is_requested() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let fixture = Fixture::with_env(Fixture::DEFAULT_HOST, "8", &[("WRQ_HTTP_ADDR", &address)]);
    let http = fixture.root().join("config-http");
    fs::create_dir_all(http.join("wrq")).unwrap();
    fs::write(
        http.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let line = "retained-".repeat(1_000);
    fixture.job(
        &format!("{}exit 137", format!("echo {line}; ").repeat(10)),
        "30s",
    );
    // The extra argument is ignored by the command but puts the full replay job over 64 KiB.
    // Exec permits the large input; run streams it and ensures the job has ended before wait.
    let run = fixture
        .cmd(&["run", "gate", "--", &"x".repeat(70_000)])
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(137),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let expected = format!("{line}\n").repeat(10);
    assert!(run.stdout == expected.as_bytes(), "run log did not match");
    let listing = fixture.cmd(&["ls", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    // Older clients can still fetch just the verdict with the pre-replay wait endpoint.
    let response = ureq::get(&format!("http://{address}/api/v1/client/wait?id={id}"))
        .timeout(Duration::from_secs(2))
        .call()
        .unwrap();
    let verdict: serde_json::Value = serde_json::from_reader(response.into_reader()).unwrap();
    assert_eq!(verdict["ended"], true);
    assert_eq!(verdict["exit_code"], 137);
    for config in [&http, &fixture.root().join("config-isolated")] {
        let start = Instant::now();
        let output = fixture
            .cmd(&["wait", id])
            .env("XDG_CONFIG_HOME", config)
            .env("WRQ_TIMING", "1")
            .output()
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(137), "{stderr}");
        assert!(
            output.stdout.is_empty(),
            "wait replayed {} bytes",
            output.stdout.len()
        );
        assert!(stderr.contains("failed (exit 137)"), "{stderr}");
        if config == &http {
            assert!(stderr.contains("GET /api/v1/client/replay"), "{stderr}");
            assert!(stderr.contains("calls=1 "), "{stderr}");
        }
        let replay = fixture
            .cmd(&["wait", id, "--replay"])
            .env("XDG_CONFIG_HOME", config)
            .output()
            .unwrap();
        assert_eq!(replay.status.code(), Some(137));
        assert!(replay.stdout == expected.as_bytes(), "replay did not match");
    }
}

#[test]
fn docker_wait_retention_keeps_container_exit_code() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    drop(socket);
    let mut fixture = Fixture::new();
    fixture.job("echo retained; exit 23", "30s");
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(output.stdout, b"retained\n");
    let attempts = fixture.root().join("state/attempts");
    let saved = wrq_runner::read_attempt_readonly(&attempts, &id)
        .unwrap()
        .unwrap();
    let config = fixture.root().join("host.toml");
    let prior = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{prior}\n[retention]\nattempts='0s'\n")).unwrap();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    fixture.spawn_server_with_address(true, &address);
    fixture.wait_ready();
    assert!(
        wrq_runner::attempt_version_readonly(&attempts, &id).is_none(),
        "startup sweep must actually remove the attempt"
    );
    let http = fixture.root().join("config-http");
    fs::create_dir_all(http.join("wrq")).unwrap();
    fs::write(
        http.join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let replay = fixture
        .cmd(&["wait", &id, "--replay"])
        .env("XDG_CONFIG_HOME", http)
        .env("WRQ_TIMING", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&replay.stderr);
    assert_eq!(replay.status.code(), Some(23), "{stderr}");
    assert!(stderr.contains("logs expired"), "{stderr}");
    assert!(stderr.contains("GET /api/v1/client/replay"), "{stderr}");
    for state_still_exists in [false, true] {
        // Retention publishes the expiry marker before deleting the old attempt row.
        if state_still_exists {
            wrq_runner::save_attempt_to_db(&attempts, &saved).unwrap();
        }
        let output = fixture.cmd(&["wait", &id]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(23), "{stderr}");
        assert_eq!(output.stdout, b"");
        assert!(stderr.contains("logs expired"), "{stderr}");
    }
}

impl Fixture {
    /// Wait until the job's first output shows it runs.
    fn wait_running(&self, id: &str) {
        let started = Instant::now();
        loop {
            let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
            let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
            if jobs
                .iter()
                .find(|job| job["id"] == id)
                .and_then(|job| job.pointer("/attempt/last_output_at"))
                .is_some_and(serde_json::Value::is_string)
            {
                return;
            }
            assert!(started.elapsed() < Duration::from_secs(120));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
    }
    /// The ids of the job containers on the Docker host, running or not.
    fn job_containers(&self) -> Vec<String> {
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        let listed = if let Some(fake) = &self.docker {
            fake.docker(&[
                "ps",
                "--all",
                "--quiet",
                "--filter",
                &host,
                "--filter",
                "label=wrq.job",
            ])
            .text()
        } else {
            let output = Command::new("timeout")
                .args(["600", "docker", "ps", "--all", "--quiet", "--filter", &host])
                .args(["--filter", "label=wrq.job"])
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap()
        };
        listed.split_whitespace().map(str::to_owned).collect()
    }
    /// A job's phase as `ls` shows it.
    fn phase(&self, id: &str) -> String {
        let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        jobs.iter().find(|job| job["id"] == id).unwrap()["phase"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    /// SIGTERM the service and wait for it to exit 0 inside the stop timeout.
    fn terminate(&mut self) {
        Self::signal(&self.server, "-TERM");
        let stopped = Instant::now();
        let status = loop {
            if let Some(status) = self.server.try_wait().unwrap() {
                break status;
            }
            assert!(
                stopped.elapsed() < Duration::from_secs(100),
                "the service did not exit within the stop timeout"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        };
        assert_eq!(status.code(), Some(0));
    }
}

const ONE_CPU: &str = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
const TWO_CPUS: &str = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
const THREE_CPUS: &str = "[cpus]\ntla=[]\ngeneral=[0,1,2]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
