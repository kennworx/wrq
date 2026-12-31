#[test]
fn quint_unexpected_result_explains_expected_and_observed_properties() {
    let fixture = Fixture::new();
    let job = serde_json::json!({
        "id":"abc", "name":"q", "job_file":"", "args":[], "tree":"/host",
        "source":{"project":"fixture","worktree":"/fixture","agent":null},
        "phase":"Ended", "outcome":"Unexpected", "submitted_at":"1970-01-01T00:00:00.000Z",
        "cpu_ids":[], "lease_until":"1970-01-01T00:00:00.000Z", "size":"Small",
        "tla":{"configuration":"holder.qnt","size":null,"identity":"quint"},
        "expectation":{"Fail":"q_inv_Safe"},
        "attempt":{"host":"host","started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(),"memory_limit":1024,"usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},"steps":[],"diagnostics":[],"facts":{"output_truncated":false,"exit_status":12,"signal":null,"elapsed_ms":1,"cap_exhausted":false,"tla":{"counts":null,"errors":["Error: Invariant q_inv_Other is violated."],"out_of_memory":false,"checkpoint":null}}}
    });
    fs::write(fixture.root().join("reply.json"), serde_json::to_vec(&serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"jobs":[job],"logs":[],"cursor":0,"progress":"ended","error":null,"code":0})).unwrap()).unwrap();
    let output = fixture.cmd(&["wait", "abc"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stderr.lines().count(), 1);
    assert!(
        stderr.contains("q_inv_Safe") && stderr.contains("q_inv_Other"),
        "{stderr}"
    );
}

#[test]
fn tla_resume_sends_validated_overrides_without_repackaging() {
    let fixture = Fixture::new();
    let output = fixture
        .cmd(&[
            "tla",
            "resume",
            "abc",
            "--size",
            "big",
            "--timeout",
            "2h",
            "--memory",
            "48g",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "abc\n");
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("resume.json")).unwrap()).unwrap();
    assert_eq!(json["id"], "abc");
    assert_eq!(json["resume"]["size"], "Big");
    assert_eq!(json["resume"]["timeout_secs"], 7200);
    assert_eq!(json["resume"]["memory_mib"], 49152);
    for args in [
        vec!["--timeout", "0s"],
        vec!["--memory", "0g"],
        vec!["--size", "huge"],
    ] {
        let mut command = vec!["tla", "resume", "abc"];
        command.extend(args);
        assert_eq!(
            fixture.cmd(&command).output().unwrap().status.code(),
            Some(64)
        );
    }
}

#[test]
fn tla_wait_reports_pause_probe_and_oom_with_resume_instructions() {
    let fixture = Fixture::new();
    let mut job = serde_json::json!({
        "id":"abc", "name":"model", "job_file":"", "args":[], "tree":"/host",
        "source":{"project":"fixture","worktree":"/fixture","agent":null},
        "phase":"Paused", "outcome":{"Paused":"at its 300s cap"}, "submitted_at":"1970-01-01T00:00:00.000Z",
        "cpu_ids":[], "lease_until":"1970-01-01T00:00:00.000Z", "size":"Small",
        "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlx abc"},
        "checkpoint":{"attempt":"abc", "recovery":{"cpus":4,"fingerprint":null}}
    });
    for probe in [
        serde_json::Value::Null,
        serde_json::json!({"queue_percent":41,"growth_percent":12,"expanding":true}),
        serde_json::json!({"queue_percent":12,"growth_percent":null,"expanding":false}),
    ] {
        job["attempt"] = serde_json::json!({
            "host":"host", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(300_001).to_utc_text().unwrap(), "memory_limit":1024, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "steps":[], "diagnostics":[],
            "facts":{"output_truncated":false,"exit_status":null,"signal":9,"elapsed_ms":300_000,"cap_exhausted":true,"tla":{"probe":probe,"counts":null,"errors":[],"out_of_memory":false,"checkpoint":"scratch"}}
        });
        if probe.is_null() {
            job["attempt"]["facts"] = serde_json::Value::Null;
        }
        fs::write(fixture.root().join("reply.json"), serde_json::to_vec(&serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"jobs":[job],"logs":[],"cursor":0,"progress":"paused","error":null,"code":0})).unwrap()).unwrap();
        let output = fixture.cmd(&["wait", "abc"]).output().unwrap();
        assert_eq!(output.status.code(), Some(75));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(stderr.lines().count(), 4);
        assert!(stderr.contains("Stopped at its 300 s cap after 5m00s of running"));
        assert!(stderr.contains("wrq tla resume abc --size medium"));
        if !probe.is_null() {
            assert!(stderr.contains(&format!("queue {}%", probe["queue_percent"])));
        }
    }
    for checkpoint in [true, false] {
        job["outcome"] = serde_json::json!("Oom");
        job["size"] = serde_json::json!("Medium");
        if !checkpoint {
            job["checkpoint"] = serde_json::Value::Null;
        }
        fs::write(fixture.root().join("reply.json"), serde_json::to_vec(&serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"jobs":[job],"logs":[],"cursor":0,"progress":"ended","error":null,"code":0})).unwrap()).unwrap();
        let output = fixture.cmd(&["wait", "abc"]).output().unwrap();
        assert_eq!(output.status.code(), Some(137));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(if checkpoint {
            "wrq tla resume abc --size big"
        } else {
            "wrq submit model --size big"
        }));
    }
}

#[test]
fn tla_big_hints_increase_time_or_memory() {
    let fixture = Fixture::new();
    let mut job = serde_json::json!({
        "id":"abc", "name":"model", "job_file":"", "args":[], "tree":"/host",
        "source":{"project":"fixture","worktree":"/fixture","agent":null},
        "phase":"Paused", "outcome":{"Paused":"at its 10800s cap"}, "submitted_at":"1970-01-01T00:00:00.000Z",
        "cpu_ids":[], "lease_until":"1970-01-01T00:00:00.000Z", "size":"Big",
        "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlx abc"},
        "checkpoint":{"attempt":"abc", "recovery":{"cpus":16,"fingerprint":null}}
    });
    for (outcome, checkpoint, code, hint) in [
        (
            serde_json::json!({"Paused":"at its 10800s cap"}),
            true,
            75,
            "wrq tla resume abc --timeout 360m --size big",
        ),
        (
            serde_json::json!("Oom"),
            true,
            137,
            "wrq tla resume abc --memory <higher>",
        ),
        (
            serde_json::json!("Oom"),
            false,
            137,
            "wrq submit model --memory <higher>",
        ),
    ] {
        job["outcome"] = outcome;
        if !checkpoint {
            job["checkpoint"] = serde_json::Value::Null;
        }
        fs::write(
            fixture.root().join("reply.json"),
            serde_json::to_vec(&serde_json::json!({
                "version":wrq_core::PROTOCOL_VERSION,"jobs":[job],"logs":[],"cursor":0,
                "progress":"paused","error":null,"code":0
            }))
            .unwrap(),
        )
        .unwrap();
        let output = fixture.cmd(&["wait", "abc"]).output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        let stderr = String::from_utf8(output.stderr).unwrap();
        if code == 75 {
            assert_eq!(stderr.lines().count(), 4);
            assert_eq!(stderr.lines().nth(2).unwrap().trim(), hint);
        } else {
            assert_eq!(stderr.lines().count(), 1);
            assert!(stderr.contains(hint), "{stderr}");
            assert!(!stderr.contains("--size big"), "{stderr}");
        }
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("bin/docker"), "#!/bin/sh\ncat > \"$WRQ_CAPTURE/$8.json\"\nif [ \"$8\" = capabilities ]; then cat \"$WRQ_CAPTURE/policy.json\"; else cat \"$WRQ_CAPTURE/reply.json\"; fi\n").unwrap();
        fs::set_permissions(root.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        fs::create_dir(root.join("model")).unwrap();
        fs::create_dir(root.join("lib")).unwrap();
        fs::write(root.join("model/Spec.tla"), "---- MODULE Spec ----\n====").unwrap();
        fs::write(
            root.join("lib/Library.tla"),
            "---- MODULE Library ----\n====",
        )
        .unwrap();
        fs::write(
            root.join("model/Spec.cfg"),
            "\\* must fail Safety\nINVARIANT Safety",
        )
        .unwrap();
        fs::write(root.join(".wrq.toml"), "[jobs.model]\nkind='tla'\nmodel_dir='model'\nspec='Spec'\ncfgs=['Spec.cfg']\nextends=['../lib']\nsize='medium'").unwrap();
        let response = Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Response::default()
        };
        fs::write(
            root.join("reply.json"),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
        let fixture = Self { dir };
        fixture.policy(true);
        fixture
    }
    fn root(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap()
    }
    fn policy(&self, refuse_run: bool) {
        let response = Response {
            version: wrq_core::PROTOCOL_VERSION,
            tla_policy: Some(wrq_core::TlaPolicy {
                refuse_run,
                tlx_rev: Some("abc".into()),
                jar_version: Some("J".into()),
                ..Default::default()
            }),
            ..Response::default()
        };
        fs::write(
            self.root().join("policy.json"),
            serde_json::to_vec(&response).unwrap(),
        )
        .unwrap();
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrq"));
        cmd.args(args)
            .current_dir(self.root())
            .env("XDG_CONFIG_HOME", self.root())
            .env("WRQ_CAPTURE", self.root())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root().join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            );
        cmd
    }
}
