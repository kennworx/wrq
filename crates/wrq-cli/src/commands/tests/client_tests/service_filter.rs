#[test]
fn wait_never_calls_the_worktree_status_when_the_summary_has_a_main_service() {
    let mut job = job_with("Running", &serde_json::Value::Null);
    job.main_service = Some("job".into());
    let listed = job.clone();
    let result = crate::client::http_job_with("abc", |request| {
        assert_eq!(request.verb, "ls");
        Ok(wrq_manager::Response {
            jobs: vec![listed.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(main_service(&result).as_deref(), Some("job"));
}

#[test]
fn wait_for_a_job_omitted_from_a_truncated_status_replays_it_through_the_single_job_lookup() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.main_service = Some("job".into());
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let body = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let replay = server.recv().unwrap();
        assert!(replay.url().contains("/replay?"));
        replay.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        let ls = server.recv().unwrap();
        assert!(ls.url().contains("/ls?"));
        ls.respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    let mut out = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut out,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(0)
    );
    assert_eq!(out, b"out\n");
    thread.join().unwrap();
    std::env::remove_var("XDG_CONFIG_HOME");
}

#[test]
fn wait_falls_back_to_the_status_lookup_for_an_older_coordinator() {
    let job = job_with("Running", &serde_json::Value::Null);
    let mut calls = Vec::new();
    let result = crate::client::http_job_with("abc", |request| {
        calls.push(request.verb.clone());
        Ok(wrq_manager::Response {
            jobs: vec![job.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(calls, ["ls", "status"]);
    assert_eq!(result.id, "abc");
}

#[test]
fn wait_with_an_empty_main_service_filters_no_sidecars() {
    let mut job = job_with("Running", &serde_json::Value::Null);
    job.main_service = Some(String::new());
    let result = crate::client::http_job_with("abc", |_| {
        Ok(wrq_manager::Response {
            jobs: vec![job.clone()],
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(main_service(&result), None);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let lines = vec![LogLine {
        sequence: 1,
        timestamp_ms: 0,
        stream: Stream::Stdout,
        service: "db".into(),
        text: "sidecar".into(),
        newline: true,
    }];
    replay(lines, main_service(&result).as_deref(), &mut out, &mut err).unwrap();
    assert_eq!(out, b"sidecar\n");
}

#[test]
fn http_wait_reads_job_details_for_default_service_filter() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with("Running", &serde_json::Value::Null)],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        let first = server.recv().unwrap();
        assert!(first.url().contains("/replay?"));
        first.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        let ls = server.recv().unwrap();
        assert!(ls.url().contains("/ls?"));
        ls.respond(wrq_runner::test_http::Response::from_string(body.clone()))
            .unwrap();
        let status = server.recv().unwrap();
        assert!(status.url().contains("/status?"));
        status
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let result = crate::client::http_wait(
        &base,
        "abc",
        false,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(7));
    assert_eq!(out, b"out\n");
    std::env::remove_var("XDG_CONFIG_HOME");
    thread.join().unwrap();
}

// r[verify client.exit-status]
#[test]
fn wait_http_and_exec_return_same_output_and_exit_code() {
    for outcome in [
        wrq_runner::Outcome::Passed,
        wrq_runner::Outcome::Failed(23),
        wrq_runner::Outcome::Cancelled,
    ] {
        compare_http_and_exec(&outcome);
    }
}

fn compare_http_and_exec(outcome: &wrq_runner::Outcome) {
    use std::os::unix::fs::PermissionsExt;
    let _fake = super::vm_stub::VmExecStub::on_path();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let code = outcome.exit_code();
    let mut replay_job = job_with("Ended", &serde_json::Value::Null);
    replay_job.outcome = Some(outcome.clone());
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        let body = serde_json::json!({"next":{"seq":2,"offset":0},"text":"same\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":null,"job":replay_job}});
        req.respond(wrq_runner::test_http::Response::from_string(
            body.to_string(),
        ))
        .unwrap();
        let req = server.recv().unwrap();
        let body = serde_json::json!({"next":{"seq":3,"offset":0},"text":"err\n","stream":"stderr","service":"job","gap":false,"ended":true,"exit_code":code,"wait_job":{"main_service":null,"job":replay_job}});
        req.respond(wrq_runner::test_http::Response::from_string(
            body.to_string(),
        ))
        .unwrap();
    });
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(root.path().join("wrq")).unwrap();
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(outcome.clone());
    let explanation = format!(
        "wrq: job abc {}\n",
        crate::client::job_explanation(&job, outcome)
    );
    let line = LogLine {
        sequence: 1,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stdout,
        text: "same".into(),
    };
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        logs: vec![
            line,
            LogLine {
                sequence: 2,
                newline: true,
                timestamp_ms: 0,
                service: "job".into(),
                stream: Stream::Stderr,
                text: "err".into(),
            },
        ],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let executable = bin.join("docker");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    let config = root.path().join("wrq/config.toml");
    let mut outputs = Vec::new();
    for text in [format!("url = {base:?}\n"), String::new()] {
        std::fs::write(&config, text).unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = crate::client::wait_with_err(
            "abc",
            None,
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        outputs.push((code, out, err));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(
        outputs[0],
        (
            u8::try_from(code).unwrap(),
            b"same\n".to_vec(),
            format!("err\n{explanation}").into_bytes()
        )
    );
    thread.join().unwrap();
}

// r[verify client.run-interrupt]
#[test]
fn an_interrupted_run_cancels_its_own_job_over_exec() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root_path)
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root_path).unwrap();
    std::fs::create_dir(root_path.join("wrq")).unwrap();
    std::fs::write(root_path.join("wrq/config.toml"), "").unwrap();
    let response = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "cancel", &response);
    std::env::set_var("XDG_CONFIG_HOME", &root_path);
    let result = crate::client::wait_with_err(
        "submitted-job",
        Some("secret".into()),
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(true),
    );
    std::env::set_current_dir(previous).unwrap();
    assert_eq!(result.unwrap(), 130);
    let requests: Vec<serde_json::Value> = fake
        .vm_requests()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["verb"], "cancel");
    assert_eq!(requests[0]["id"], "submitted-job");
}

#[test]
fn wait_without_url_or_with_foreground_lease_uses_exec() {
    use std::os::unix::fs::PermissionsExt;
    let _fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let root_path = std::fs::canonicalize(root.path()).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root_path)
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(&root_path).unwrap();
    let bin = root_path.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(root_path.join("wrq")).unwrap();
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Failed(7));
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let executable = bin.join("docker");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    std::env::set_var("PATH", path);
    std::env::set_var("XDG_CONFIG_HOME", &root_path);
    for (config, lease) in [
        ("", None),
        ("url = 'http://127.0.0.1:1'\n", None),
        ("url = 'http://127.0.0.1:1'\n", Some("lease".into())),
    ] {
        std::fs::write(root_path.join("wrq/config.toml"), config).unwrap();
        let code = crate::client::wait(
            "abc",
            lease,
            true,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(code, 7);
    }
    std::env::set_current_dir(previous).unwrap();
}
