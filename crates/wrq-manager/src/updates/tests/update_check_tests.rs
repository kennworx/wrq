use super::*;
use std::os::unix::fs::PermissionsExt;
use wrq_runner::test_http::{Response, Server, StatusCode};

pub(crate) const HEAD: &str = "0123456789012345678901234567890123456789";
pub(crate) const OLD_VERSION: &str = "0.1.0-aaaaaaa-20261216T000001Z";

#[test]
fn update_check_finds_named_context_on_page_two() {
    let (_dir, server, config) = fixture();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let next = || server.recv_timeout(std::time::Duration::from_secs(2)).unwrap().unwrap();
            next().respond(Response::from_string(format!(r#"{{"commit":{{"id":"{HEAD}"}}}}"#))).unwrap();
            for (page, context) in [(1, "other"), (2, "gate/main")] {
                let request = next();
                assert_eq!(request.url(), format!("/api/v1/repos/owner/wrq/commits/{HEAD}/status?page={page}&limit=30"));
                // Forgejo's body count describes this page, not the whole result.
                let reply = serde_json::json!({"sha": HEAD, "total_count": 1, "statuses": [{"context": context, "status": "success"}]});
                request.respond(Response::from_string(reply.to_string())).unwrap();
            }
        });
        assert_eq!(
            check(&config, OLD_VERSION),
            Check::Newer {
                commit: HEAD.into(),
                gate: Gate::Green
            }
        );
    });
}

#[test]
fn queued_main_gate_has_no_status_and_cannot_authorize_an_update() {
    let (_dir, server, config) = fixture();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let next = || {
                server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap()
            };
            let branch = next();
            assert_eq!(branch.url(), "/api/v1/repos/owner/wrq/branches/main");
            branch
                .respond(Response::from_string(format!(
                    r#"{{"commit":{{"id":"{HEAD}"}}}}"#
                )))
                .unwrap();
            let status = next();
            assert!(status.url().contains(&format!("/commits/{HEAD}/status?")));
            status
                .respond(Response::from_string(format!(
                    r#"{{"sha":"{HEAD}","total_count":0,"statuses":[]}}"#
                )))
                .unwrap();
        });
        let checked = check(&config, OLD_VERSION);
        assert_eq!(
            checked,
            Check::Newer {
                commit: HEAD.into(),
                gate: Gate::Unknown
            }
        );
        let refusal = crate::update::select_commit(None, &checked, false).unwrap_err();
        assert!(refusal.to_string().contains("gate unknown"));
    });
}

#[test]
fn update_check_reads_only_the_named_gate_context() {
    const UNRELATED_SUCCESS: &str =
        r#"{"state":"success","statuses":[{"context":"other","status":"success"}]}"#;
    for (statuses, expected) in [
        (
            r#"{"statuses":[{"context":"gate/main","status":"success"}]}"#,
            Gate::Green,
        ),
        (
            r#"{"statuses":[{"context":"gate/main","status":"failure"}]}"#,
            Gate::Red,
        ),
        (
            r#"{"statuses":[{"context":"gate/main","status":"error"}]}"#,
            Gate::Red,
        ),
        (
            r#"{"statuses":[{"context":"gate/main","status":"pending"}]}"#,
            Gate::Pending,
        ),
        (UNRELATED_SUCCESS, Gate::Unknown),
        (r#"{"total_count":0,"statuses":null}"#, Gate::Unknown),
        (
            r#"{"statuses":[{"context":"gate/main","status":"unrecognized"}]}"#,
            Gate::Unknown,
        ),
        (
            r#"{"statuses":[{"context":"gate/main","status":"success"},{"context":"gate/main","status":"failure"}]}"#,
            Gate::Unknown,
        ),
        (
            r#"{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","statuses":[{"context":"gate/main","status":"success"}]}"#,
            Gate::Unknown,
        ),
        (
            r#"{"sha":null,"statuses":[{"context":"gate/main","status":"success"}]}"#,
            Gate::Unknown,
        ),
        ("unreadable", Gate::Unknown),
    ] {
        let (dir, server, config) = fixture();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let branch = server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                assert_eq!(branch.url(), "/api/v1/repos/owner/wrq/branches/main");
                branch
                    .respond(Response::from_string(format!(
                        r#"{{"commit":{{"id":"{HEAD}"}}}}"#
                    )))
                    .unwrap();
                let status = server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    status.url(),
                    format!("/api/v1/repos/owner/wrq/commits/{HEAD}/status?page=1&limit=30")
                );
                let body = serde_json::from_str::<serde_json::Value>(statuses).map_or_else(
                    |_| statuses.to_owned(),
                    |mut reply| {
                        let count = reply["statuses"].as_array().map_or(0, Vec::len);
                        let object = reply.as_object_mut().unwrap();
                        object.entry("sha").or_insert_with(|| HEAD.into());
                        object.entry("total_count").or_insert_with(|| count.into());
                        reply.to_string()
                    },
                );
                status.respond(Response::from_string(body)).unwrap();
                if statuses == UNRELATED_SUCCESS {
                    let empty = server
                        .recv_timeout(std::time::Duration::from_secs(2))
                        .unwrap()
                        .unwrap();
                    assert_eq!(
                        empty.url(),
                        format!("/api/v1/repos/owner/wrq/commits/{HEAD}/status?page=2&limit=30")
                    );
                    empty
                        .respond(Response::from_string(
                            serde_json::json!({"sha": HEAD, "total_count": 0, "statuses": []})
                                .to_string(),
                        ))
                        .unwrap();
                }
            });
            let result = check(&config, OLD_VERSION);
            assert_eq!(
                result,
                Check::Newer {
                    commit: HEAD.into(),
                    gate: expected
                }
            );
            assert!(result
                .to_string()
                .starts_with(&format!("newer: {HEAD}, gate ")));
        });
        drop(dir);
    }
}

#[test]
fn update_check_current_head_and_forge_down() {
    for (code, expected) in [
        (200, Check::UpToDate),
        (
            503,
            Check::Failed {
                reason: "Forgejo metadata request failed".into(),
            },
        ),
    ] {
        let (_dir, server, config) = fixture();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap()
                    .respond(
                        Response::from_string(format!(r#"{{"commit":{{"id":"{HEAD}"}}}}"#))
                            .with_status_code(StatusCode(code)),
                    )
                    .unwrap();
            });
            let result = check(&config, &format!("0.1.0-{}-20261216T000001Z", &HEAD[..7]));
            assert_eq!(result, expected);
            assert_eq!(
                result.to_string(),
                if code == 200 {
                    "up to date"
                } else {
                    "check failed: Forgejo metadata request failed"
                }
            );
        });
    }
}

#[test]
fn update_check_unknown_current_commit_fails_without_contacting_forge() {
    let (_dir, server, config) = fixture();
    std::thread::scope(|scope| {
        let contacted = scope.spawn(move || {
            let Some(request) = server
                .recv_timeout(std::time::Duration::from_millis(100))
                .unwrap()
            else {
                return false;
            };
            request
                .respond(Response::from_string(format!(
                    r#"{{"commit":{{"id":"{HEAD}"}}}}"#
                )))
                .unwrap();
            true
        });
        assert_eq!(
            check(&config, "0.1.0-1796285421").to_string(),
            "check failed: current runner commit is unknown"
        );
        assert!(!contacted.join().unwrap());
    });
}

#[test]
fn update_candidate_reads_the_workspace_version_from_the_commit_tree() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let (_dir, server, config) = fixture();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let tree = server.recv_timeout(std::time::Duration::from_secs(2)).unwrap().unwrap();
            assert!(tree.url().ends_with(&format!("/git/trees/{HEAD}")));
            tree.respond(Response::from_string(serde_json::json!({"sha": HEAD, "tree": [{"path": "Cargo.toml", "type": "blob", "sha": HEAD, "size": 38}]}).to_string())).unwrap();
            let blob = server.recv_timeout(std::time::Duration::from_secs(2)).unwrap().unwrap();
            assert!(blob.url().ends_with(&format!("/git/blobs/{HEAD}")));
            blob.respond(Response::from_string(serde_json::json!({"content": STANDARD.encode("[workspace.package]\nversion = '2.3.4'\n")}).to_string())).unwrap();
        });
        assert_eq!(super::candidate_release(&config, HEAD).unwrap(), "2.3.4");
    });
}

#[test]
fn update_metadata_stops_at_byte_and_time_limits() {
    let (_dir, server, config) = fixture();
    let url = format!("{}/metadata", config.repository);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            let _result = request.respond(Response::from_string(" ".repeat(262_145)));
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            let (resp, chunks) = Response::streaming(200);
            request.respond(resp).unwrap();
            let _ = chunks.send(axum::body::Bytes::from_static(b" "));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(250));
                if chunks.send(axum::body::Bytes::from_static(b" ")).is_err() {
                    break;
                }
            }
        });
        let size = super::metadata(&url, &config.token_file).unwrap_err();
        assert!(size.to_string().contains("exceeds 256 KiB"));
        let started = std::time::Instant::now();
        let timeout = super::metadata(&url, &config.token_file).unwrap_err();
        assert!(
            timeout.downcast_ref::<std::io::Error>().is_some(),
            "{timeout}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    });
}

pub(crate) fn fixture() -> (tempfile::TempDir, Server, wrq_core::UpdateConfig) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "fixture-token").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let config = wrq_core::HostConfig::parse(&format!(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n\
         [update]\nrepository='http://{}/owner/wrq.git'\nbranch='main'\ntoken_file='{}'",
        server.server_addr(),
        token.display()
    ))
    .unwrap()
    .update
    .unwrap();
    assert_eq!(config.interval_secs.get(), 600);
    assert_eq!(config.gate_context, "gate/main");
    (dir, server, config)
}
