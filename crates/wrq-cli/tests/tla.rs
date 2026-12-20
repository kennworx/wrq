//! TLA client fixture: a transport peer records requests; no checker or Docker runs.
#![expect(
    clippy::unwrap_used,
    reason = "fixture setup failures retain the failing call site"
)]
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};
use wrq_coordinator::{Request, Response};

struct Fixture {
    dir: tempfile::TempDir,
}

#[test]
fn quint_unexpected_result_explains_expected_and_observed_properties() {
    let fixture = Fixture::new();
    let job = serde_json::json!({
        "id":"abc", "name":"q", "job_file":"", "args":[], "tree":"/host",
        "source":{"project":"fixture","worktree":"/fixture","agent":null},
        "phase":"Ended", "outcome":"Unexpected", "submitted_ms":0,
        "cpu_ids":[], "lease_until":0, "size":"Small",
        "tla":{"configuration":"holder.qnt","size":null,"identity":"quint"},
        "expectation":{"Fail":"q_inv_Safe"},
        "attempt":{"host":"host","started_ms":1,"memory_limit":1024,"usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},"steps":[],"diagnostics":[],"facts":{"output_truncated":false,"exit_status":12,"signal":null,"elapsed_ms":1,"cap_exhausted":false,"tla":{"counts":null,"errors":["Error: Invariant q_inv_Other is violated."],"out_of_memory":false,"checkpoint":null}}}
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
        "phase":"Paused", "outcome":{"Paused":"at its 300s cap"}, "submitted_ms":0,
        "cpu_ids":[], "lease_until":0, "size":"Small",
        "tla":{"configuration":"Spec.cfg","size":null,"identity":"tlx abc"},
        "checkpoint":{"attempt":"abc", "recovery":{"cpus":4,"fingerprint":null}}
    });
    for probe in [
        serde_json::Value::Null,
        serde_json::json!({"queue_percent":41,"growth_percent":12,"expanding":true}),
        serde_json::json!({"queue_percent":12,"growth_percent":null,"expanding":false}),
    ] {
        job["attempt"] = serde_json::json!({
            "host":"host", "started_ms":1, "ended_ms":300_001, "memory_limit":1024, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "steps":[], "diagnostics":[],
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
        assert!(stderr.contains("wrq tla resume abc --timeout 10m --size small"));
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
        "phase":"Paused", "outcome":{"Paused":"at its 10800s cap"}, "submitted_ms":0,
        "cpu_ids":[], "lease_until":0, "size":"Big",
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

#[test]
fn quint_submit_packages_sources_and_identifies_expectation() {
    let fixture = Fixture::new();
    let declaration = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']";
    fs::write(fixture.root().join(".wrq.toml"), declaration).unwrap();
    fs::write(fixture.root().join("holder.qnt"), "module holder {}\n").unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = String::from_utf8(output.stdout).unwrap();
    fs::create_dir(fixture.root().join("scratch")).unwrap();
    fs::write(fixture.root().join(".gitignore"), "scratch/\n").unwrap();
    fs::write(fixture.root().join("scratch/ignored.qnt"), "ignored").unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        first,
        "ignored scratch files are not model inputs"
    );
    fs::remove_dir_all(fixture.root().join("scratch")).unwrap();
    fs::write(
        fixture.root().join(".wrq.toml"),
        format!("{declaration}\nmust_fail='Safe'\n"),
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(first, String::from_utf8(output.stdout).unwrap());
}

#[test]
fn quint_submission_rejects_symlinks_and_size_limits() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fs::write(fixture.root().join(".wrq.toml"), "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    fs::write(fixture.root().join("holder.qnt"), "module holder {}\n").unwrap();
    symlink("holder.qnt", fixture.root().join("linked.qnt")).unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not a regular file"));
    fs::remove_file(fixture.root().join("linked.qnt")).unwrap();
    let mut response: Response =
        serde_json::from_slice(&fs::read(fixture.root().join("policy.json")).unwrap()).unwrap();
    response.tla_policy.as_mut().unwrap().max_bytes = 1;
    fs::write(
        fixture.root().join("policy.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("size limit"));
}

#[test]
fn quint_nested_job_file_preserves_paths_for_imports() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root().join("specs")).unwrap();
    fs::write(fixture.root().join("specs/jobs.toml"), "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    fs::write(
        fixture.root().join("specs/holder.qnt"),
        "module holder {\n  import shared.*\n    from /* library */ \"../lib/shared\"\n  // import omitted.* from \"../other/omitted\"\n  val example = \"from\"\n}\n",
    )
    .unwrap();
    fs::write(
        fixture.root().join("lib/shared.qnt"),
        "module shared { import leaf.* from \"./leaf\" }\n",
    )
    .unwrap();
    fs::write(fixture.root().join("lib/leaf.qnt"), "module leaf {}\n").unwrap();
    fs::create_dir(fixture.root().join("other")).unwrap();
    let unrelated = fixture.root().join("other/omitted.qnt");
    fs::write(&unrelated, "module omitted {}\n").unwrap();
    let output = fixture
        .cmd(&["submit", "-f", "specs/jobs.toml", "q"])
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
    assert_eq!(submission.tla.unwrap().configuration, "specs/holder.qnt");
    let packed = STANDARD.decode(submission.archive).unwrap();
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
        [
            "model/lib/leaf.qnt",
            "model/lib/shared.qnt",
            "model/specs/holder.qnt"
        ]
    );
    let submit = || {
        fixture
            .cmd(&["submit", "-f", "specs/jobs.toml", "q"])
            .output()
            .unwrap()
    };
    fs::write(&unrelated, "module omitted { val n = 1 }\n").unwrap();
    assert_eq!(submit().stdout, output.stdout);
    fs::write(
        fixture.root().join("lib/leaf.qnt"),
        "module leaf { val n = 1 }\n",
    )
    .unwrap();
    let changed = submit();
    assert!(changed.status.success());
    assert_ne!(changed.stdout, output.stdout);
    fs::remove_file(fixture.root().join("lib/leaf.qnt")).unwrap();
    let missing = submit();
    assert!(!missing.status.success());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        error.contains("specs/holder.qnt")
            && error.contains("undeclared import")
            && error.contains("lib/leaf.qnt"),
        "{error}"
    );
    for bad in ["/leaf", "../../leaf", "../lib/bad name"] {
        fs::write(
            fixture.root().join("lib/shared.qnt"),
            format!("module shared {{ import leaf.* from \"{bad}\" }}\n"),
        )
        .unwrap();
        let invalid = submit();
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid import"));
    }
    fs::write(fixture.root().join("lib/shared.qnt"), [0xff]).unwrap();
    let invalid = submit();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("is not UTF-8"));
}

#[test]
fn submit_json_names_selected_configurations_and_ids() {
    let fixture = Fixture::new();
    fs::write(fixture.root().join("model/Other.cfg"), "INVARIANT Other").unwrap();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("['Spec.cfg']", "['Spec.cfg','Other.cfg']");
    fs::write(path, text).unwrap();
    let all = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(all.status.success());
    let all_ids: Vec<_> = std::str::from_utf8(&all.stdout).unwrap().lines().collect();
    let one = fixture
        .cmd(&["submit", "model", "--config", "Other.cfg", "--json"])
        .output()
        .unwrap();
    assert!(
        one.status.success(),
        "{}",
        String::from_utf8_lossy(&one.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&one.stdout).unwrap(),
        serde_json::json!([{ "configuration":"Other.cfg", "path":"Other.cfg", "id":all_ids[1] }])
    );
    let two = fixture
        .cmd(&["submit", "model", "--json"])
        .output()
        .unwrap();
    assert!(two.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&two.stdout).unwrap(),
        serde_json::json!([{ "configuration":"Spec.cfg", "path":"Spec.cfg", "id":all_ids[0] }, { "configuration":"Other.cfg", "path":"Other.cfg", "id":all_ids[1] }])
    );
    fs::remove_file(fixture.root().join("capabilities.json")).unwrap();
    fs::remove_file(fixture.root().join("submit.json")).unwrap();
    let run = fixture.cmd(&["run", "model", "--json"]).output().unwrap();
    assert_eq!(run.status.code(), Some(2));
    assert_eq!(String::from_utf8(run.stderr).unwrap(), "error: --json is not available for run: stdout carries the job's output; use submit --json, then wait\n");
    assert!(!fixture.root().join("capabilities.json").exists());
    assert!(!fixture.root().join("submit.json").exists());
    let help = fixture.cmd(&["submit", "--help"]).output().unwrap();
    assert!(String::from_utf8(help.stdout).unwrap().contains("--config"));
}

#[test]
fn submit_json_preserves_accepted_jobs_when_a_later_submit_fails() {
    let fixture = Fixture::new();
    fs::write(fixture.root().join("model/Other.cfg"), "INVARIANT Other").unwrap();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("['Spec.cfg']", "['Spec.cfg','Other.cfg']");
    fs::write(path, text).unwrap();
    let whole = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(whole.status.success());
    let expected = std::str::from_utf8(&whole.stdout)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let refusal = Response {
        version: wrq_core::PROTOCOL_VERSION,
        code: 64,
        error: Some("refused".into()),
        ..Response::default()
    };
    fs::write(
        fixture.root().join("refusal.json"),
        serde_json::to_vec(&refusal).unwrap(),
    )
    .unwrap();
    fs::write(fixture.root().join("bin/docker"), "#!/bin/sh\ncat > /dev/null\nif [ \"$8\" = capabilities ]; then cat \"$WRQ_CAPTURE/policy.json\"; elif [ -f \"$WRQ_CAPTURE/sent\" ]; then cat \"$WRQ_CAPTURE/refusal.json\"; else touch \"$WRQ_CAPTURE/sent\"; cat \"$WRQ_CAPTURE/reply.json\"; fi\n").unwrap();
    let output = fixture
        .cmd(&["submit", "model", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains("refused"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!([{ "configuration":"Spec.cfg", "path":"Spec.cfg", "id":expected }])
    );
}

#[test]
fn quint_submit_json_has_no_tla_configuration() {
    let fixture = Fixture::new();
    fs::write(fixture.root().join(".wrq.toml"), "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    fs::write(fixture.root().join("holder.qnt"), "module holder {}\n").unwrap();
    let output = fixture.cmd(&["submit", "q", "--json"]).output().unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = json[0]["id"].as_str().unwrap();
    assert_eq!(
        json,
        serde_json::json!([{ "configuration": null, "path": null, "id": id }])
    );
}

#[test]
fn autosymmetry_does_not_change_the_content_id() {
    let fixture = Fixture::new();
    let submit = || {
        let output = fixture.cmd(&["submit", "model"]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let original = submit();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{text}\nautosymmetry=false\n")).unwrap();
    assert_eq!(submit(), original);
    fs::write(
        &path,
        text.replace("['Spec.cfg']", "[{name='Spec.cfg',autosymmetry=false}]"),
    )
    .unwrap();
    assert_eq!(submit(), original);
}

#[test]
fn selected_configurations_preserve_ids_and_submit_only_requested() {
    let fixture = Fixture::new();
    fs::write(fixture.root().join("model/Other.cfg"), "INVARIANT Other").unwrap();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("['Spec.cfg']", "['Spec.cfg','Other.cfg']");
    fs::write(path, text).unwrap();
    fs::write(fixture.root().join("bin/docker"), "#!/bin/sh\nif [ \"$8\" = capabilities ]; then cat > \"$WRQ_CAPTURE/capabilities.json\"; cat \"$WRQ_CAPTURE/policy.json\"; else cat >> \"$WRQ_CAPTURE/submissions.jsonl\"; printf '\\n' >> \"$WRQ_CAPTURE/submissions.jsonl\"; cat \"$WRQ_CAPTURE/reply.json\"; fi\n").unwrap();
    let run = |args: &[&str], expected: usize| {
        let capture = fixture.root().join("submissions.jsonl");
        if capture.exists() {
            fs::remove_file(&capture).unwrap();
        }
        let output = fixture.cmd(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests: Vec<Request> = fs::read_to_string(capture)
            .unwrap()
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(requests.len(), expected);
        requests
            .into_iter()
            .map(|r| r.submission.unwrap())
            .collect::<Vec<_>>()
    };
    let all = run(&["submit", "model"], 2);
    let one = run(
        &[
            "submit",
            "model",
            "--config",
            "model/Other.cfg",
            "--size",
            "big",
        ],
        1,
    );
    assert_eq!(one[0].id, all[1].id);
    assert_eq!(one[0].tla.as_ref().unwrap().configuration, "Other.cfg");
    assert_eq!(one[0].tla.as_ref().unwrap().size, Some(wrq_core::Size::Big));
    assert_eq!(
        run(
            &[
                "submit",
                "model",
                "--config",
                "Other.cfg",
                "--config",
                "Spec.cfg"
            ],
            2
        )
        .len(),
        2
    );
    assert_eq!(
        run(
            &[
                "submit",
                "model",
                "--config",
                "Other.cfg",
                "--config",
                "model/Other.cfg"
            ],
            1
        )
        .len(),
        1
    );
}

#[test]
fn selected_configuration_is_sent_over_http() {
    let fixture = Fixture::new();
    fs::write(fixture.root().join("model/Other.cfg"), "INVARIANT Other").unwrap();
    let path = fixture.root().join(".wrq.toml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("['Spec.cfg']", "['Spec.cfg','Other.cfg']");
    fs::write(path, text).unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    fs::create_dir_all(fixture.root().join("config/wrq")).unwrap();
    fs::write(
        fixture.root().join("config/wrq/config.toml"),
        format!("url = '{url}'\n"),
    )
    .unwrap();
    let policy = fs::read_to_string(fixture.root().join("policy.json")).unwrap();
    let reply = fs::read_to_string(fixture.root().join("reply.json")).unwrap();
    let handle = std::thread::spawn(move || {
        let first = server
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(first.url().contains("capabilities"));
        first
            .respond(
                wrq_runner::test_http::Response::from_string(policy).with_header(
                    wrq_runner::test_http::Header::from_bytes("Content-Type", "application/json")
                        .unwrap(),
                ),
            )
            .unwrap();
        let mut second = server
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let path = second.url().to_owned();
        assert!(path.contains("configuration=Other.cfg"), "{path}");
        let mut body = Vec::new();
        std::io::Read::read_to_end(second.as_reader(), &mut body).unwrap();
        second
            .respond(
                wrq_runner::test_http::Response::from_string(reply).with_header(
                    wrq_runner::test_http::Header::from_bytes("Content-Type", "application/json")
                        .unwrap(),
                ),
            )
            .unwrap();
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let output = fixture
        .cmd(&["submit", "model", "--config", "Other.cfg"])
        .env("XDG_CONFIG_HOME", fixture.root().join("config"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    handle.join().unwrap();
}

#[test]
fn configuration_errors_are_local_usage_errors() {
    let fixture = Fixture::new();
    for (name, declaration, error) in [
        ("model", None, "error: job 'model' has no configuration 'missing'; it declares: Spec.cfg\n"),
        ("other", Some("[jobs.other]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'"), "--config requires a TLA job\n"),
        ("other", Some("[jobs.other]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']"), "--config requires a TLA job\n"),
    ] {
        if let Some(declaration) = declaration { fs::write(fixture.root().join(".wrq.toml"), declaration).unwrap(); }
        for verb in ["submit", "run"] {
            let output = fixture.cmd(&[verb, name, "--config", "missing"]).output().unwrap();
            assert_eq!(output.status.code(), Some(2));
            assert_eq!(String::from_utf8(output.stderr).unwrap(), error);
            assert!(!fixture.root().join("capabilities.json").exists());
            assert!(!fixture.root().join("submit.json").exists());
        }
    }
}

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
            "phase":phase, "outcome":outcome, "submitted_ms":0, "cpu_ids":[], "lease_until":0,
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

#[test]
fn tla_controls_send_their_verb_and_say_what_was_asked() {
    let fixture = Fixture::new();
    for (args, verb) in [
        (vec!["tla", "pause", "abc"], "pause"),
        (vec!["tla", "freeze", "abc"], "freeze"),
        (vec!["tla", "unfreeze", "abc"], "unfreeze"),
        (vec!["tla", "release", "abc"], "release"),
        (
            vec!["tla", "hold", "abc", "--reason", "nightly build"],
            "hold",
        ),
    ] {
        let output = fixture.cmd(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("abc {verb}\n")
        );
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.root().join(format!("{verb}.json"))).unwrap())
                .unwrap();
        assert_eq!(json["id"], "abc");
        assert_eq!(json["version"], wrq_core::PROTOCOL_VERSION);
        assert_eq!(json["verb"], verb);
        assert_eq!(
            json["reason"],
            if verb == "hold" {
                "nightly build".into()
            } else {
                serde_json::Value::Null
            }
        );
    }
    assert_eq!(
        fixture
            .cmd(&["tla", "hold"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(64),
        "a job id is required"
    );
}

#[test]
fn tla_runs_and_series_send_their_query_and_print_the_answer_as_json() {
    let fixture = Fixture::new();
    let reply = |body: serde_json::Value| {
        let mut reply = serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"jobs":[],"logs":[],"cursor":0,"progress":"","error":null,"code":0});
        reply
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        fs::write(
            fixture.root().join("reply.json"),
            serde_json::to_vec(&reply).unwrap(),
        )
        .unwrap();
    };
    let list = serde_json::json!({
        "key":{"project":"fixture","job":"model","configuration":"Spec.cfg"},
        "reference":{"spec_hash":"abc","config_hash":null}, "runs":[]
    });
    reply(serde_json::json!({"runs": list}));
    let output = fixture
        .cmd(&[
            "tla",
            "runs",
            "model",
            "--configuration",
            "Spec.cfg",
            "--project",
            "fixture",
            "--outcome",
            "passed",
            "--complete",
            "true",
            "--engine",
            "tlx",
            "--spec",
            "abc",
            "--comparable",
            "false",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        list
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("runs.json")).unwrap()).unwrap();
    assert_eq!(
        sent["runs"],
        serde_json::json!({
            "key":{"project":"fixture","job":"model","configuration":"Spec.cfg"},
            "outcome":"passed","complete":true,"engine":"tlx","spec_hash":"abc",
            "config_hash":null,"comparable":false
        })
    );
    // Without --project the current directory's project is asked for, and a bad flag is refused.
    let output = fixture
        .cmd(&["tla", "runs", "model", "--configuration", "Spec.cfg"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("runs.json")).unwrap()).unwrap();
    assert_eq!(
        sent["runs"]["key"]["project"],
        fixture.root().file_name().unwrap().to_str().unwrap()
    );
    let refused = fixture
        .cmd(&[
            "tla",
            "runs",
            "model",
            "--configuration",
            "Spec.cfg",
            "--complete",
            "maybe",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(64));

    let series = serde_json::json!({"run":"abc-1","series":[]});
    reply(serde_json::json!({"series": series}));
    let output = fixture.cmd(&["tla", "series", "abc-1"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        series
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("series.json")).unwrap()).unwrap();
    assert_eq!(sent["id"], "abc-1");
}

#[test]
fn tla_unsupported_engine_option_exits_2_with_suggestion() {
    let fixture = Fixture::new();
    fs::write(
        fixture.root().join(".wrq.toml"),
        r#"
[jobs.sim]
kind = "tla"
spec = "Spec"
cfgs = ["Spec.cfg"]
simulate = { depth = 50, num = 100 }
"#,
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "sim"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("simulate"), "stderr: {stderr}");
    assert!(stderr.contains("engine = \"tlc\""), "stderr: {stderr}");
}

#[test]
fn help_lists_exit_codes_and_wait_summary_and_tla_trace_work() {
    let fixture = Fixture::new();
    let help = fixture.cmd(&["--help"]).output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Exit codes:"), "{help_text}");
    assert!(help_text.contains("65"), "{help_text}");
    assert!(help_text.contains("75"), "{help_text}");

    let log_text = "Progress(2) at now: 30 states generated, 15 distinct states found, 0 states left on queue.\nError: Invariant Safe is violated.\nState 1: <Initial predicate>\n/\\ x = 0\nState 2: <Bump line 8, col 1 of module Spec>\n/\\ x = 1\n";
    let job = serde_json::json!({
        "id": "j-trace-1",
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/host",
        "source": {"project": "fixture", "worktree": "/fixture", "agent": null},
        "phase": "Ended",
        "outcome": "Unexpected",
        "submitted_ms": 1000,
        "cpu_ids": [],
        "lease_until": 0,
        "size": "Small",
        "tla": {"configuration": "Spec.cfg", "size": null, "identity": "tlc 1.8"},
        "attempt": {
            "host": "host",
            "started_ms": 1000,
            "ended_ms": 1500,
            "memory_limit": 1024,
            "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
            "steps": [],
            "diagnostics": [],
            "facts": {
                "output_truncated": false,
                "exit_status": 12,
                "signal": null,
                "elapsed_ms": 500,
                "cap_exhausted": false,
                "tla": {
                    "counts": {"depth": 2, "generated": 30, "distinct": 15, "queue": 0},
                    "errors": ["Error: Invariant Safe is violated."],
                    "out_of_memory": false,
                    "checkpoint": null
                }
            }
        }
    });
    fs::write(
        fixture.root().join("reply.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION,
            "jobs": [job],
            "logs": [{
                "sequence": 1,
                "newline": true,
                "timestamp_ms": 1100,
                "service": "job",
                "stream": "Stdout",
                "text": log_text
            }],
            "cursor": 1,
            "progress": "ended",
            "error": null,
            "code": 0
        }))
        .unwrap(),
    )
    .unwrap();

    let summary_json = fixture
        .cmd(&["wait", "j-trace-1", "--summary", "--json"])
        .output()
        .unwrap();
    assert_eq!(summary_json.status.code(), Some(1));
    let parsed: wrq_runner::TlaSummary = serde_json::from_slice(&summary_json.stdout).unwrap();
    assert_eq!(parsed.engine.as_deref(), Some("tlc"));
    assert_eq!(parsed.outcome, "unexpected");
    assert_eq!(parsed.violation_type.as_deref(), Some("invariant"));
    assert_eq!(parsed.violation_name.as_deref(), Some("Safe"));
    assert_eq!(parsed.trace_length, 2);
    assert_eq!(parsed.actions, vec!["Bump"]);
    assert_eq!(parsed.running_ms, 500);

    let summary_txt = fixture
        .cmd(&["wait", "j-trace-1", "--summary"])
        .output()
        .unwrap();
    assert_eq!(summary_txt.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&summary_txt.stdout).contains("violation: invariant Safe"));

    let trace_json = fixture
        .cmd(&["tla", "trace", "j-trace-1", "--json"])
        .output()
        .unwrap();
    assert!(trace_json.status.success());
    let trace: wrq_runner::TlaTrace = serde_json::from_slice(&trace_json.stdout).unwrap();
    assert_eq!(trace.states.len(), 2);
    assert_eq!(trace.actions, vec!["Bump"]);

    let trace_txt = fixture
        .cmd(&["tla", "trace", "j-trace-1"])
        .output()
        .unwrap();
    assert!(trace_txt.status.success());
    assert!(String::from_utf8_lossy(&trace_txt.stdout).contains("State 2: <Bump>"));
}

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
    let non_git = tempfile::tempdir().unwrap();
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
        .output()
        .unwrap();
    assert!(
        tlx_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&tlx_out.stderr)
    );
    let big_job = serde_json::json!({
        "id": "j-check-wait",
        "name": "check",
        "job_file": "",
        "args": [],
        "tree": "/host",
        "source": {"project": "fixture", "worktree": "/fixture", "agent": null},
        "phase": "Ended",
        "outcome": "Passed",
        "submitted_ms": 1000,
        "cpu_ids": [],
        "lease_until": 0,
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
