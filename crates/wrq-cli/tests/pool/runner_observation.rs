impl Drop for Fixture {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _signalled = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let _waited = child.wait();
        }
        // Remove only the objects that carry one of these two runners' instance ids and their own
        // host name, checked on the inspected labels, including after a panic. A runner that never
        // started has no id and so no objects.
        for name in ["a", "b"] {
            let attempts = self.root().join(name).join("attempts");
            if let Ok(instance) = fs::read_to_string(attempts.join("runner-id")) {
                let instance = instance.trim();
                let filter = format!("label=wrq.image.runner={instance}");
                let images = self
                    .fake
                    .docker(&["image", "ls", "--quiet", "--filter", &filter]);
                for image in images.text().lines() {
                    assert_eq!(self.fake.docker(&["image", "rm", image]).code, 0);
                }
            }
        }
    }
}

#[test]
fn docker_pool_runner_log_records_start_and_poll_phase_marks() {
    let fixture = Fixture::new();
    fixture.job("echo probe");
    let id = fixture.submit();
    let wait = fixture.command(&["wait", &id]);
    let mut bounded = Command::new("timeout");
    bounded
        .arg("4s")
        .arg(wait.get_program())
        .args(wait.get_args())
        .current_dir(fixture.root());
    for (key, value) in wait.get_envs() {
        if let Some(value) = value {
            bounded.env(key, value);
        } else {
            bounded.env_remove(key);
        }
    }
    let output = bounded.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let job = fixture.status(&id);
    let host = job.host.unwrap();
    let log_name = if host.starts_with("a-") {
        "a.log"
    } else {
        "b.log"
    };
    let log = fs::read_to_string(fixture.root().join(log_name)).unwrap();
    let prefix = format!("phase job={id} name=");
    let marks: Vec<_> = log
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(&prefix)?;
            let (name, time) = rest.split_once(" ms=")?;
            Some((
                name,
                time.split_whitespace().next()?.parse::<u64>().unwrap(),
            ))
        })
        .collect();
    assert!(marks.iter().any(|(name, _)| *name == "exit_noted"));
    let ordered = [
        "runner_start",
        "compose_create_begin",
        "compose_create_end",
        "container_start_begin",
        "container_start_end",
        "exit_seen",
        "outputs_copy_begin",
        "outputs_copy_end",
        "ended_recorded",
        "teardown_begin",
        "teardown_end",
    ];
    let positions: Vec<_> = ordered
        .iter()
        .map(|name| {
            marks
                .iter()
                .position(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("missing {name}: {log}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{marks:?}"
    );
    let times: Vec<_> = positions.iter().map(|index| marks[*index].1).collect();
    assert!(times.windows(2).all(|pair| pair[0] <= pair[1]), "{marks:?}");
    let started = marks
        .iter()
        .find(|(name, _)| *name == "process_started")
        .unwrap()
        .1;
    let exited = marks
        .iter()
        .find(|(name, _)| *name == "process_exited")
        .unwrap()
        .1;
    assert!(
        times[3] <= started && started <= exited && exited <= times[5],
        "{marks:?}"
    );
}

// This case can take just over 5 s: the two-second grace leaves time to observe lost contact
// and its CLI displays before the host-lost outcome, even under load.
#[test]
fn docker_pool_lost_contact_ends_after_grace() {
    lost_contact(false);
}

#[test]
fn docker_pool_returning_runner_reports_finished_job() {
    lost_contact(true);
}

fn lost_contact(returns: bool) {
    let mut fixture = Fixture::with_contact(Some(if returns { 20 } else { 2 }));
    fixture.job("sleep 120");
    let first = fixture.submit();
    let first_job = fixture.running(&first);
    if returns {
        fixture.job("until test -f /release; do sleep 0.05; done; exit 0");
    }
    let second = fixture.submit();
    let second_job = fixture.running(&second);
    assert_ne!(first_job.host, second_job.host);
    let stopped = usize::from(second_job.host.as_ref().unwrap().starts_with("b-"));
    let stopped_name = if stopped == 0 { "a" } else { "b" };
    fs::write(fixture.root().join(stopped_name).join("offline"), "").unwrap();
    fixture.children[stopped].kill().unwrap();
    fixture.children[stopped].wait().unwrap();
    let start = Instant::now();
    loop {
        let job = fixture.status(&second);
        if matches!(job.contact, wrq_core::JobContact::LostContact { .. }) {
            assert!(job.grace_left_secs.is_some());
            for args in [["status", "--all"], ["ls", "--all"]] {
                let output = fixture.command(&args).output().unwrap();
                assert!(output.status.success());
                assert!(String::from_utf8_lossy(&output.stdout).contains("lost contact"));
            }
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
    if returns {
        // Release the container only after its runner is stopped and lost contact is visible.
        let containers = fixture.fake.docker(&[
            "ps",
            "--quiet",
            "--filter",
            &format!("label=wrq.job={second}"),
        ]);
        assert_eq!(containers.code, 0);
        let container = String::from_utf8(containers.stdout).unwrap();
        let release = fixture
            .fake
            .docker(&["exec", container.trim(), "touch", "/release"]);
        assert_eq!(release.code, 0, "{}", release.stderr);
        let start = Instant::now();
        loop {
            let state = fixture.fake.docker(&["inspect", container.trim()]);
            assert_eq!(state.code, 0);
            let inspected: serde_json::Value = serde_json::from_slice(&state.stdout).unwrap();
            if inspected[0]["State"]["Status"] == "exited" {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{inspected}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        // The container finished while its runner was stopped; the resumed runner reports it.
        let name = stopped_name;
        let root = fixture.root();
        fs::remove_file(root.join(name).join("offline")).unwrap();
        let suffix = root.file_name().unwrap().to_string_lossy();
        let mut command = fixture.command(&["runner", "--config"]);
        command
            .arg(root.join(format!("{name}.toml")))
            .args(["--host", &format!("{name}-{suffix}")])
            .env("WRQ_ROOT", root.join(name))
            .env("POOL_TEST_HOST", format!("{name}-{suffix}"));
        let log = fs::File::create(root.join(format!("{name}-restart.log"))).unwrap();
        fixture.children[stopped] = command
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            let job = fixture.status(&second);
            if job.outcome.is_some() {
                assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    } else {
        fixture.job("true");
        let queued = fixture.submit();
        assert_eq!(fixture.status(&queued).phase, wrq_runner::Phase::Queued);
        assert!(fixture
            .command(&["cancel", &first])
            .status()
            .unwrap()
            .success());
        let start = Instant::now();
        loop {
            let job = fixture.status(&second);
            if let Some(wrq_runner::Outcome::Error(message)) = job.outcome {
                assert!(message.contains("host lost"));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
        let start = Instant::now();
        loop {
            let job = fixture.status(&queued);
            if job.outcome.is_some() {
                assert_eq!(job.host, first_job.host);
                assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }
}

#[path = "../support/runner_contract.rs"]
mod runner_contract;

#[test]
fn docker_pool_relays_streams_environment_and_protocol_errors() {
    let fixture = Fixture::new();
    fixture.job("echo pool-output; echo pool-error >&2; test \"$POOL_VALUE\" = pool-env");
    let id = fixture.submit();
    let output = fixture
        .command(&["wait", &id, "--replay"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("pool-output"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("pool-error"));
    let job = fixture.status(&id);
    let host = if job.host.as_ref().unwrap().starts_with("a-") {
        "a"
    } else {
        "b"
    };
    let other = if host == "a" { "b" } else { "a" };
    assert!(!fixture.root().join(other).join("archives").exists());
    let inventory = fixture.runner(host, &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-info","id":"","after":0}));
    assert!(inventory["error"].is_null(), "{inventory}");
    assert_eq!(
        inventory["volumes"].as_array().unwrap().len(),
        1,
        "{inventory}"
    );
    let repeated = fixture.runner(host, &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-start","id":id,"job":job,"archive":"ignored on retransmission","after":0}));
    assert_eq!(
        repeated["attempt"]["started_at"],
        wrq_core::UnixMillis::from_millis(job.attempt.as_ref().unwrap().started_ms)
            .to_utc_text().unwrap()
    );
    assert_eq!(
        repeated["attempt"]["platforms"],
        serde_json::json!(["linux/amd64"])
    );
    fixture.job("true");
    let mut declaration = fs::OpenOptions::new()
        .append(true)
        .open(fixture.root().join(".wrq.toml"))
        .unwrap();
    declaration.write_all(b"outputs=['../outside']\n").unwrap();
    drop(declaration);
    let invalid = fixture.submit();
    let output = fixture.command(&["wait", &invalid]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(70),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bad = fixture.runner(
        "a",
        &serde_json::json!({"version":999,"verb":"runner-info","id":"","after":0}),
    );
    assert!(bad["error"].as_str().unwrap().contains("update the runner"));
    let unknown = fixture.runner("a", &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-unknown","id":"absent","after":0}));
    assert!(unknown["error"]
        .as_str()
        .unwrap()
        .contains("unknown runner verb"));
}
