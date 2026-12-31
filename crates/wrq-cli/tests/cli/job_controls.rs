use crate::*;

// r[verify jobs.worktree-scope]
#[test]
fn job_controls_send_the_callers_worktree_and_report_refusals() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let trees: Vec<_> = ["one", "two"]
        .iter()
        .map(|name| {
            let path = home.path().join(name);
            std::fs::create_dir(&path).unwrap();
            assert!(Command::new("git")
                .args(["init", "-q"])
                .current_dir(&path)
                .status()
                .unwrap()
                .success());
            std::fs::canonicalize(path).unwrap()
        })
        .collect();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    for args in [
        vec!["cancel", "other"],
        vec!["priority", "other", "7"],
        vec!["tla", "pause", "other"],
        vec!["tla", "resume", "other"],
    ] {
        for own in [true, false] {
            let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
            std::fs::write(
                home.path().join("wrq/config.toml"),
                format!("url = \"http://{}\"\n", server.server_addr()),
            )
            .unwrap();
            let caller = trees[usize::from(!own)].clone();
            let expected = trees[0].clone();
            let thread = std::thread::spawn(move || {
                let mut req = server
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body).unwrap();
                let input: serde_json::Value = serde_json::from_str(&body).unwrap();
                let allowed = input["worktree"] == expected.to_str().unwrap();
                let mut response = wrq_manager::Response {
                    version: wrq_core::PROTOCOL_VERSION,
                    ..Default::default()
                };
                if !allowed {
                    response.code = 64;
                    response.error = Some(format!(
                        "job other belongs to worktree {}",
                        expected.display()
                    ));
                }
                let status = if allowed { 200 } else { 400 };
                req.respond(
                    wrq_runner::test_http::Response::from_string(
                        serde_json::to_string(&response).unwrap(),
                    )
                    .with_status_code(status),
                )
                .unwrap();
            });
            let out = configured(home.path(), &fake, &args)
                .current_dir(caller)
                .output()
                .unwrap();
            thread.join().unwrap();
            if own {
                assert!(out.status.success(), "{:?}: {}", args, text(&out.stderr));
            } else {
                assert_eq!(
                    out.status.code(),
                    Some(64),
                    "{:?}: {}",
                    args,
                    text(&out.stderr)
                );
                assert!(text(&out.stderr).contains(&format!(
                    "job other belongs to worktree {}",
                    trees[0].display()
                )));
            }
        }
    }
    let out = configured(home.path(), &fake, &["cancel", "--all"])
        .current_dir(&trees[0])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(text(&out.stderr).contains("cancel --all requires a Manager credential"));
}

// r[verify client.bulk-reply]
#[test]
fn bulk_cancel_does_not_retry_a_lost_reply() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let credential = home.path().join("credential");
    std::fs::write(&credential, uuid::Uuid::new_v4().to_string()).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let shim = home.path().join("docker");
    std::fs::write(&shim, "#!/bin/sh\nIFS= read -r request\ncase \"$request\" in *'\"verb\":\"cancel-all\"'*) ;; *) exit 2;; esac\nif [ ! -e committed ]; then\n  touch committed new-job\n  exit 1\nfi\nrm new-job\nprintf '%s\\n' '{\"version\":5,\"jobs\":[],\"logs\":[],\"cursor\":0,\"progress\":\"\",\"code\":0}'\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = configured(
        home.path(),
        &fake,
        &["cancel", "--all", "--project", "test"],
    )
    .current_dir(home.path())
    .env(
        "PATH",
        format!(
            "{}:{}",
            home.path().display(),
            fake.path().to_string_lossy()
        ),
    )
    .env("WRQ_MANAGER_CREDENTIAL_FILE", &credential)
    .env("WRQ_RECONNECT_SECS", "1")
    .env("WRQ_POLL_MS", "10")
    .output()
    .unwrap();
    assert!(home.path().join("committed").exists());
    assert!(
        home.path().join("new-job").exists(),
        "a retry cancelled the new arrival"
    );
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("bulk cancellation outcome unknown"));
}
