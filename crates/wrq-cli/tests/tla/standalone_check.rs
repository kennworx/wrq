#[test]
fn tla_check_packages_standalone_spec_cfg_extra_file_env_and_no_cache() {
    let fixture = Fixture::new();
    let model_dir = fixture.root().join("standalone");
    fs::create_dir_all(model_dir.join("traces")).unwrap();
    fs::write(model_dir.join("Spec.tla"), "---- MODULE Spec ----\n====\n").unwrap();
    fs::write(model_dir.join("Spec.cfg"), "INIT Init\n").unwrap();
    fs::write(model_dir.join("traces/t1.ndjson"), "{\"x\":1}\n").unwrap();

    fs::write(
        fixture.root().join("reply.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION,
            "tla_policy": {
                "refuse_run": true,
                "max_bytes": 16_777_216,
                "max_entries": 2000,
                "history_factor": 1,
                "tlx_rev": "abc",
                "jar_version": "1.8"
            },
            "jobs": [],
            "logs": [],
            "cursor": 0,
            "progress": "queued",
            "error": null,
            "code": 0
        }))
        .unwrap(),
    )
    .unwrap();

    let output = fixture
        .cmd(&[
            "tla",
            "check",
            model_dir.join("Spec.tla").to_str().unwrap(),
            model_dir.join("Spec.cfg").to_str().unwrap(),
            "--engine",
            "tlc",
            "--size",
            "small",
            "--timeout",
            "5m",
            "--extra-file",
            "traces/t1.ndjson",
            "--env",
            "JSON=traces/t1.ndjson",
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let printed_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    assert_eq!(
        printed_id.len(),
        64,
        "expected sha256 content id: {printed_id}"
    );

    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    assert_eq!(sent["submission"]["id"], printed_id);
    assert_eq!(sent["submission"]["no_cache"], true);
    let job_file = sent["submission"]["job_file"].as_str().unwrap();
    assert!(job_file.contains("engine = \"tlc\""), "{job_file}");
    assert!(job_file.contains("traces/t1.ndjson"), "{job_file}");
    assert!(
        job_file.contains("JSON = \"traces/t1.ndjson\""),
        "{job_file}"
    );

    // Also cover --engine tlx, --size medium/big, --summary --json, and non-git cwd fallback.
    let non_git = tempfile::tempdir_in(fixture.root()).unwrap();
    fs::write(
        non_git.path().join("Spec.tla"),
        "---- MODULE Spec ----\n====\n",
    )
    .unwrap();
    fs::write(non_git.path().join("Spec.cfg"), "INIT Init\n").unwrap();
    let tlx_out = fixture
        .cmd(&[
            "tla",
            "check",
            non_git.path().join("Spec.tla").to_str().unwrap(),
            non_git.path().join("Spec.cfg").to_str().unwrap(),
            "--engine",
            "tlx",
            "--size",
            "medium",
        ])
        .current_dir(non_git.path())
        // CI can put temporary directories inside the checkout.
        .env("GIT_CEILING_DIRECTORIES", fixture.root())
        .output()
        .unwrap();
    assert!(
        tlx_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&tlx_out.stderr)
    );
    let request: Request =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    let source = request.submission.unwrap().source;
    assert_eq!(source.worktree, non_git.path().to_string_lossy());
    assert_eq!(source.project, non_git.path().file_name().unwrap().to_string_lossy());
    assert_eq!(source.branch, None);
    assert_eq!(source.repository, None);

    let big_job = serde_json::json!({
        "id": "j-check-wait",
        "name": "check",
        "job_file": "",
        "args": [],
        "tree": "/host",
        "source": {"project": "fixture", "worktree": "/fixture", "agent": null},
        "phase": "Ended",
        "outcome": "Passed",
        "submitted_at":"1970-01-01T00:00:01.000Z",
        "cpu_ids": [],
        "lease_until":"1970-01-01T00:00:00.000Z",
        "size": "Big",
        "tla": {"configuration": "Spec.cfg", "size": null, "identity": "tlx abc"},
        "attempt": null
    });
    fs::write(
        fixture.root().join("reply.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION,
            "tla_policy": {
                "refuse_run": true,
                "max_bytes": 16_777_216,
                "max_entries": 2000,
                "history_factor": 1,
                "tlx_rev": "abc",
                "jar_version": "1.8"
            },
            "jobs": [big_job],
            "logs": [],
            "cursor": 0,
            "progress": "ended",
            "error": null,
            "code": 0
        }))
        .unwrap(),
    )
    .unwrap();
    let wait_out = fixture
        .cmd(&[
            "tla",
            "check",
            model_dir.join("Spec.tla").to_str().unwrap(),
            model_dir.join("Spec.cfg").to_str().unwrap(),
            "--size",
            "big",
            "--summary",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        wait_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&wait_out.stderr)
    );
    let summary: wrq_runner::TlaSummary = serde_json::from_slice(&wait_out.stdout).unwrap();
    assert_eq!(summary.outcome, "passed");

    // Validation errors: non-.tla spec, --env without '=', and bad --engine.
    let bad_spec = fixture
        .cmd(&[
            "tla",
            "check",
            model_dir.join("Spec.cfg").to_str().unwrap(),
            model_dir.join("Spec.cfg").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_spec.status.code(), Some(64));

    let bad_env = fixture
        .cmd(&[
            "tla",
            "check",
            model_dir.join("Spec.tla").to_str().unwrap(),
            model_dir.join("Spec.cfg").to_str().unwrap(),
            "--env",
            "NO_EQUALS",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_env.status.code(), Some(64));

    let bad_engine = fixture
        .cmd(&[
            "tla",
            "check",
            model_dir.join("Spec.tla").to_str().unwrap(),
            model_dir.join("Spec.cfg").to_str().unwrap(),
            "--engine",
            "bogus",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_engine.status.code(), Some(64));
}
