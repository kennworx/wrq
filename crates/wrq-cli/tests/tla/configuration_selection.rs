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
