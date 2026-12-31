#[test]
fn read_commands_render_the_same_over_http_and_exec() {
    use std::os::unix::fs::PermissionsExt;
    use wrq_manager::{Reference, RunKey, RunList, RunSeries};
    let key = RunKey {
        project: "p".into(),
        job: "model".into(),
        configuration: "Spec.cfg".into(),
    };
    for (verb, args) in [
        ("ls", vec!["ls", "--all", "--json"]),
        ("ls", vec!["ls", "--all", "--all-pages", "--json"]),
        ("status", vec!["status", "--all", "--json"]),
        ("status", vec!["status"]),
        ("cancel", vec!["cancel", "job-1"]),
        ("priority", vec!["priority", "job-1", "42"]),
        ("pause", vec!["tla", "pause", "job-1"]),
        ("freeze", vec!["tla", "freeze", "job-1"]),
        ("unfreeze", vec!["tla", "unfreeze", "job-1"]),
        (
            "hold",
            vec!["tla", "hold", "job-1", "--reason", "maintenance"],
        ),
        ("release", vec!["tla", "release", "job-1"]),
        (
            "resume",
            vec![
                "tla",
                "resume",
                "job-1",
                "--size",
                "medium",
                "--timeout",
                "2h",
                "--memory",
                "2GiB",
            ],
        ),
        ("queue-status", vec!["queue", "status"]),
        (
            "queue-hold",
            vec!["queue", "hold", "--reason", "maintenance"],
        ),
        ("queue-release", vec!["queue", "release"]),
        ("reload", vec!["reload"]),
        (
            "runs",
            vec![
                "tla",
                "runs",
                "model",
                "--project",
                "p",
                "--configuration",
                "Spec.cfg",
                "--json",
            ],
        ),
        ("series", vec!["tla", "series", "run1"]),
    ] {
        let home = tempfile::tempdir_in("../../tmp").unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(home.path())
            .status()
            .unwrap()
            .success());
        let fake = DockerStub::empty();
        let mut response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        };
        if verb == "runs" {
            response.runs = Some(RunList {
                key: key.clone(),
                reference: Reference::default(),
                runs: vec![],
            });
        }
        if verb == "series" {
            response.series = Some(RunSeries {
                run: "run1".into(),
                series: vec![],
            });
        }
        let body = serde_json::to_string(&response).unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("docker");
        std::fs::write(
            &program,
            format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let exec = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(exec.status.success(), "{verb}: {}", text(&exec.stderr));
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        std::fs::create_dir(home.path().join("wrq")).unwrap();
        let config = home.path().join("wrq/config.toml");
        std::fs::write(
            &config,
            format!("url = \"http://{}\"\n", server.server_addr()),
        )
        .unwrap();
        let expected_path = format!("/api/v1/client/{verb}");
        let thread = std::thread::spawn(move || {
            let req = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(req.url().split('?').next().unwrap(), expected_path);
            req.respond(wrq_runner::test_http::Response::from_string(body))
                .unwrap();
        });
        let http = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .output()
            .unwrap();
        thread.join().unwrap();
        assert!(http.status.success(), "{verb}: {}", text(&http.stderr));
        assert_eq!(http.stdout, exec.stdout, "{verb}");
        assert_eq!(fake.calls(), Vec::<String>::new());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        std::fs::write(&config, format!("url = \"http://{address}\"\n")).unwrap();
        let fallback = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            fallback.status.success(),
            "{verb}: {}",
            text(&fallback.stderr)
        );
        assert_eq!(fallback.stdout, exec.stdout, "{verb}");
    }
}

#[test]
fn ls_http_and_exec_list_the_same_records_with_different_order() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(home.path())
        .status()
        .unwrap()
        .success());
    let fake = DockerStub::empty();
    let jobs: Vec<wrq_manager::Job> = ["older", "newer"].into_iter().enumerate().map(|(index, id)| serde_json::from_value(serde_json::json!({"id":id,"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Ended","outcome":null,"submitted_at":wrq_core::UnixMillis::from_millis(u64::try_from(index).unwrap()).to_utc_text().unwrap(),"cpu_ids":[],"attempt":null,"fault":null,"lease_until":"1970-01-01T00:00:00.000Z"})).unwrap()).collect();
    let response = |jobs| wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs,
        ..Default::default()
    };
    let exec_body = serde_json::to_string(&response(jobs.clone())).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("docker");
    std::fs::write(
        &program,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{exec_body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let exec = configured(home.path(), &fake, &["ls"])
        .current_dir(home.path())
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(exec.status.success(), "{}", text(&exec.stderr));
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let mut reversed = jobs;
    reversed.reverse();
    let http_body = serde_json::to_string(&response(reversed)).unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(
            request.url().split('?').next().unwrap(),
            "/api/v1/client/ls"
        );
        request
            .respond(wrq_runner::test_http::Response::from_string(http_body))
            .unwrap();
    });
    let http = configured(home.path(), &fake, &["ls"])
        .current_dir(home.path())
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(http.status.success(), "{}", text(&http.stderr));
    assert_ne!(http.stdout, exec.stdout);
    let mut exec_lines: Vec<_> = text(&exec.stdout).lines().map(str::to_owned).collect();
    let mut http_lines: Vec<_> = text(&http.stdout).lines().map(str::to_owned).collect();
    exec_lines.sort();
    http_lines.sort();
    assert_eq!(exec_lines, http_lines);
    assert_eq!(exec.stderr, http.stderr);
}
