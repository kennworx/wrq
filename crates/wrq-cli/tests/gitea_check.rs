//! Read-only Gitea diagnostics against a fake instance.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn gitea_check_prints_queued_jobs() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        assert!(request.starts_with("GET /api/v1/admin/actions/jobs?status=queued&"));
        let body = r#"{"total_count":1,"jobs":[{"id":31,"run_id":17,"name":"lint","labels":["wrq-ci","cpu-1"],"head_sha":"abcdef0123","url":"https://git.test/api/v1/repos/team/project/actions/jobs/31"}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "secret-gitea-token\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["gitea", "check", "--api-url", &api, "--token-file"])
        .arg(&token)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("team/project job 31 run 17 lint [wrq-ci, cpu-1] abcdef0123"));
    assert!(stdout.contains("poll incomplete"));
    assert!(!stdout.contains("secret-gitea-token"));
}
