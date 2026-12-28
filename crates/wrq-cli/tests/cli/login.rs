#[test]
fn cli_login_and_logout_save_verify_and_clear_token() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();

    // Missing WRQ_URL -> error
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("WRQ_URL")
        .output()
        .unwrap();
    assert!(!out.status.success());

    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let handle = std::thread::spawn(move || {
        // 1. Valid token -> 200
        let req = server.recv().unwrap();
        assert_eq!(req.url(), "/auth/me");
        req.respond(
            wrq_runner::test_http::Response::from_string(r#"{"email":"dev@example.com"}"#)
                .with_status_code(200),
        )
        .unwrap();
        // 2. Rejected token -> 401
        let req = server.recv().unwrap();
        req.respond(
            wrq_runner::test_http::Response::from_string("unauthorized").with_status_code(401),
        )
        .unwrap();
        // 3. Server error -> 500
        let req = server.recv().unwrap();
        req.respond(wrq_runner::test_http::Response::from_string("boom").with_status_code(500))
            .unwrap();
    });

    // Configure URL via `wrq config set url`
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "set", "url", &base])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));

    // Empty token on stdin -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login", "--provider", "github"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"   \n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    // Valid token -> saves auth token
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login", "--provider", "github"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"tok-good\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("signed in as dev@example.com"));

    // 401 token -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"tok-bad\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    // 500 error -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"tok-500\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    handle.join().unwrap();

    // Logout removes saved token, then reports already signed out.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("signed out"));

    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("already signed out"));

    // Logout without XDG_CONFIG_HOME or HOME returns already signed out.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert!(out.status.success());
}

#[test]
fn wrqd_binary_reports_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_wrqd"))
        .args(["version"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("wrq "));
}
