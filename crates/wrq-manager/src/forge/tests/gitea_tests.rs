use super::{Gitea, MAX_PAGES};
use crate::forge_adapter::ForgeAdapter;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;

fn fake_api(
    replies: impl IntoIterator<Item = (String, &'static str, String)> + Send + 'static,
) -> (tempfile::TempDir, Gitea, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/git/api/v1/", listener.local_addr().unwrap());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token_file = dir.path().join("token");
    std::fs::write(&token_file, "secret-gitea-token\n").unwrap();
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let server = std::thread::spawn(move || {
        for (route, status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let (method, route) = route.split_once(' ').unwrap_or(("GET", route.as_str()));
            assert_eq!(request, format!("{method} /git/api/v1{route} HTTP/1.1\r\n"));
            let authorized = reader
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .any(|line| line.eq_ignore_ascii_case("authorization: token secret-gitea-token"));
            assert!(authorized);
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (dir, Gitea::new(&api_url, &token_file), server)
}

fn page(number: usize, total: usize, ids: &[u64]) -> (String, &'static str, String) {
    let jobs: Vec<_> = ids
        .iter()
        .map(|id| {
            serde_json::json!({
                "id": id, "run_id": 21, "name": "lint", "labels": ["wrq-ci", "cpu-2"],
                "head_sha": "5bf524838322b151be46ff07626b9b61b1fef0ae",
                "url": format!("https://git.test/git/api/v1/repos/team/demo/actions/jobs/{id}"),
            })
        })
        .collect();
    (
        format!("/admin/actions/jobs?status=queued&page={number}&limit=50"),
        "200 OK",
        serde_json::json!({"jobs": jobs, "total_count": total}).to_string(),
    )
}

fn launch_page(status: &str, jobs: &[(u64, &[&str])]) -> (String, &'static str, String) {
    let entries: Vec<_> = jobs
        .iter()
        .map(|(id, labels)| {
            serde_json::json!({
                "id": id, "run_id": 21, "name": "lint", "labels": labels, "head_sha": "sha",
                "url": format!("https://git.test/git/api/v1/repos/team/demo/actions/jobs/{id}"),
            })
        })
        .collect();
    (
        format!("/admin/actions/jobs?status={status}&page=1&limit=50"),
        "200 OK",
        serde_json::json!({"jobs": entries, "total_count": entries.len()}).to_string(),
    )
}

include!("gitea_tests/launch_and_claim.rs");
include!("gitea_tests/polling_and_diagnostics.rs");
