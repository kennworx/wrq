use crate::*;

// r[verify client.snapshot-age]
#[test]
fn ls_all_pages_over_http_without_socket() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/ls?limit=17&before=abc");
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            next: Some("def".into()),
            ..Default::default()
        };
        let mut response = serde_json::to_value(response).unwrap();
        response["snapshot_age_ms"] = serde_json::json!(27_500);
        request
            .respond(wrq_runner::test_http::Response::from_string(
                response.to_string(),
            ))
            .unwrap();
    });
    let out = configured(
        home.path(),
        &fake,
        &["ls", "--all", "--limit", "17", "--before", "abc", "--json"],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    thread.join().unwrap();
    assert!(text(&out.stderr).contains("more: wrq ls --all --json --limit 17 --before def"));
    assert!(text(&out.stderr).contains("queue snapshot: 27s old"));
    assert_eq!(text(&out.stdout).trim(), "[]");
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_following_next_visits_each_job_once() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        for (path, id, next) in [
            ("/api/v1/client/ls", "a", Some("a")),
            ("/api/v1/client/ls?before=a", "b", Some("b")),
            ("/api/v1/client/ls?before=b", "c", None),
        ] {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            let job = serde_json::from_value(serde_json::json!({"id":id,"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Queued","outcome":null,"submitted_at":"1970-01-01T00:00:00.000Z","cpu_ids":[],"attempt":null,"fault":null,"lease_until":"1970-01-01T00:00:00.000Z"})).unwrap();
            let response = wrq_manager::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs: vec![job],
                next: next.map(str::to_owned),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let mut ids = Vec::new();
    for before in [None, Some("a"), Some("b")] {
        let mut args = vec!["ls", "--all", "--json"];
        if let Some(id) = before {
            args.extend(["--before", id]);
        }
        let out = configured(home.path(), &fake, &args).output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        let jobs: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        ids.push(jobs[0]["id"].as_str().unwrap().to_owned());
        if let Some(id) = (ids.len() < 3).then(|| ids.last().unwrap()) {
            assert!(
                text(&out.stderr).ends_with(&format!("more: wrq ls --all --json --before {id}\n"))
            );
        } else {
            assert!(!text(&out.stderr).contains("more:"));
        }
    }
    thread.join().unwrap();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn status_reports_when_counts_exceed_listed_jobs() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            job_counts: Some([("ended".into(), 5000)].into_iter().collect()),
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["status", "--all"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("status is truncated: showing 0 of 5000 jobs"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_prints_one_page_and_a_working_more_command() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        for page in 0..2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(
                request.url(),
                if page == 0 {
                    "/api/v1/client/ls"
                } else {
                    "/api/v1/client/ls?before=job-0049"
                }
            );
            let jobs: Vec<wrq_manager::Job> = (page * 50..page * 50 + 50).map(|n| serde_json::from_value(serde_json::json!({"id":format!("job-{n:04}"),"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Queued","outcome":null,"submitted_at":"1970-01-01T00:00:00.000Z","cpu_ids":[],"attempt":null,"fault":null,"lease_until":"1970-01-01T00:00:00.000Z"})).unwrap()).collect();
            let response = wrq_manager::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs,
                next: Some(format!("job-{:04}", page * 50 + 49)),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(home.path(), &fake, &["ls", "--all"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let lines: Vec<_> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), 51);
    assert_eq!(lines[50], "more: wrq ls --all --before job-0049");
    let next = configured(home.path(), &fake, &["ls", "--all", "--before", "job-0049"])
        .output()
        .unwrap();
    assert!(next.status.success(), "{}", text(&next.stderr));
    assert!(text(&next.stdout).starts_with("job-0050 "));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

// r[verify client.list-cursor]
#[test]
fn ls_all_pages_collects_5050_jobs() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        for n in 0..202 {
            let page = n % 101;
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            let expected = if page == 0 {
                "/api/v1/client/ls".to_owned()
            } else {
                format!("/api/v1/client/ls?before=job-{:04}", page * 50 - 1)
            };
            assert_eq!(request.url(), expected);
            let jobs: Vec<wrq_manager::Job> = (page * 50..page * 50 + 50).map(|n| serde_json::from_value(serde_json::json!({"id":format!("job-{n:04}"),"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":if n < 50 { "Running" } else { "Ended" },"outcome":null,"submitted_at":"1970-01-01T00:00:00.000Z","cpu_ids":[],"attempt":null,"fault":null,"lease_until":"1970-01-01T00:00:00.000Z"})).unwrap()).collect();
            let response = wrq_manager::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs,
                next: (page < 100).then(|| format!("job-{:04}", page * 50 + 49)),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(
        home.path(),
        &fake,
        &["ls", "--all", "--all-pages", "--json"],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(jobs.len(), 5050);
    for (n, job) in jobs.iter().enumerate() {
        assert_eq!(job["id"], format!("job-{n:04}"));
    }
    assert!(!text(&out.stderr).contains("more:"));
    let plain = configured(home.path(), &fake, &["ls", "--all", "--all-pages"])
        .output()
        .unwrap();
    assert!(plain.status.success(), "{}", text(&plain.stderr));
    let lines: Vec<_> = std::str::from_utf8(&plain.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines.len(), 5050);
    for (n, line) in lines.iter().enumerate() {
        assert!(line.starts_with(&format!("job-{n:04} ")));
    }
    assert!(!text(&plain.stderr).contains("more:"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

// r[verify client.list-cursor]
#[test]
fn ls_all_pages_refuses_a_repeated_cursor() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        for _ in 0..2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            let response = wrq_manager::Response {
                version: wrq_core::PROTOCOL_VERSION,
                next: Some("same".into()),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(home.path(), &fake, &["ls", "--all", "--all-pages"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("job-list cursor repeated: same"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_clamps_large_limit_and_says_so() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/ls?limit=200");
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["ls", "--all", "--limit", "500"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    thread.join().unwrap();
    assert!(text(&out.stderr).contains("limit 500 capped at 200"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_paging_requires_http_when_runner_is_unreachable() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["ls", "--all", "--before", "abc"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("pagination requires an available HTTP runner"));
    assert_eq!(fake.calls(), Vec::<String>::new());
    assert!(!wrq(&["ls", "--limit", "0"]).status.success());
}
