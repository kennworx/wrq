#[test]
fn tla_submit_packages_and_identifies_content_before_upload() {
    let fixture = Fixture::new();
    let output = fixture
        .cmd(&["submit", "model", "--size", "big"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request: Request =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    let submission = request.submission.unwrap();
    let packed = STANDARD.decode(&submission.archive).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(packed.as_slice()));
    let paths: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        paths,
        ["lib/0/Library.tla", "model/Spec.tla", "model/job.cfg"]
    );
    assert_eq!(
        submission.tla.as_ref().unwrap().size,
        Some(wrq_core::Size::Big)
    );
    assert_eq!(submission.tla.as_ref().unwrap().identity, "tlx abc");
    let id = String::from_utf8(output.stdout).unwrap();
    assert_eq!(id.trim(), submission.id);
    assert_eq!(id.trim().len(), 64);
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), id);
    let repeated: Request =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    assert_eq!(repeated.submission.unwrap().archive, submission.archive);
    fs::write(fixture.root().join("model/Spec.cfg"), "INVARIANT Other").unwrap();
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert_ne!(String::from_utf8(output.stdout).unwrap(), id);
    for args in [vec!["run", "model"], vec!["submit", "model", "--", "extra"]] {
        let output = fixture.cmd(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(64));
    }
    fs::write(fixture.root().join(".wrq.toml"), "[jobs.q]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    let output = fixture.cmd(&["run", "q"]).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("use submit and wait"));
}

#[test]
fn tla_client_checks_limits_versions_size_and_multiple_configurations() {
    let fixture = Fixture::new();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace("['Spec.cfg']", "['Spec.cfg','Renamed.cfg']"),
    )
    .unwrap();
    fs::copy(
        fixture.root().join("model/Spec.cfg"),
        fixture.root().join("model/Renamed.cfg"),
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(output.status.success());
    let ids = String::from_utf8(output.stdout).unwrap();
    let ids: Vec<_> = ids.lines().collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
    fs::write(&path, text.clone() + "\nengine='tlc'\n").unwrap();
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(output.status.success());
    assert_ne!(String::from_utf8(output.stdout).unwrap().trim(), ids[0]);
    let mut response: Response =
        serde_json::from_slice(&fs::read(fixture.root().join("policy.json")).unwrap()).unwrap();
    response.tla_policy.as_mut().unwrap().max_bytes = 1;
    fs::write(
        fixture.root().join("policy.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    assert_eq!(
        fixture
            .cmd(&["submit", "model"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(64)
    );
    fixture.policy(true);
    let output = fixture
        .cmd(&["submit", "model"])
        .env("WRQ_ARCHIVE_CAP", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    let output = fixture
        .cmd(&["submit", "model", "--size", "wrong"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    fs::write(&path, text).unwrap();
    fixture.policy(false);
    let reply = Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("reached submit".into()),
        code: 64,
        ..Response::default()
    };
    fs::write(
        fixture.root().join("reply.json"),
        serde_json::to_vec(&reply).unwrap(),
    )
    .unwrap();
    let output = fixture.cmd(&["run", "model"]).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("reached submit"));
    let request: Request =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    assert!(request.submission.unwrap().lease.is_some());
}

#[test]
fn waiting_line_shows_queued_progress_then_stays_silent_while_running() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let fixture = Fixture::new();
    let reply = |phase: &str, outcome: serde_json::Value, progress: &str| {
        let job = serde_json::json!({
            "id":"abc", "name":"model", "job_file":"", "args":[], "tree":"/host",
            "source":{"project":"fixture","worktree":"/fixture","agent":null},
            "phase":phase, "outcome":outcome, "submitted_at":"1970-01-01T00:00:00.000Z", "cpu_ids":[], "lease_until":"1970-01-01T00:00:00.000Z",
            "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlx abc"}
        });
        let path = fixture.root().join("reply.json");
        let next = fixture.root().join("reply.next");
        fs::write(
            &next,
            serde_json::to_vec(&serde_json::json!({
                "version":wrq_core::PROTOCOL_VERSION,"jobs":[job],"logs":[],"cursor":0,
                "progress":progress,"error":null,"code":0
            }))
            .unwrap(),
        )
        .unwrap();
        fs::rename(next, path).unwrap();
    };
    let line = "queued, position 2; waiting for CPUs";
    reply("Queued", serde_json::Value::Null, line);
    // The default is ten seconds; use one second to check the cadence.
    let mut child = fixture
        .cmd(&["wait", "abc"])
        .env("WRQ_PROGRESS_SECS", "1")
        .env("WRQ_POLL_MS", "50")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let started = std::time::Instant::now();
    for _ in 0..2 {
        assert_eq!(
            lines.next().unwrap().unwrap(),
            format!("wrq: job abc {line}")
        );
    }
    // The first line is immediate; the second follows one interval later.
    assert!(started.elapsed() >= std::time::Duration::from_secs(1));
    reply("Running", serde_json::Value::Null, "running");
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(200));
    reply("Ended", serde_json::json!("Passed"), "ended");
    assert_eq!(
        lines.next().unwrap().unwrap(),
        "wrq: job abc passed (exit 0)"
    );
    assert!(child.wait().unwrap().success());
}
