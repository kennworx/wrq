//! Read-only GitHub diagnostics against a loopback API.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

fn check(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["github", "check"])
        .args(args)
        .output()
        .expect("run the wrq test binary")
}

// r[verify ci.github-check]
#[test]
fn github_check_prints_queued_jobs_and_sizes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, body) in [
            ("runs?status=in_progress", r#"{"workflow_runs":[]}"#),
            (
                "runs?status=queued",
                r#"{"workflow_runs":[{"id":17,"status":"queued","repository":{"id":42,"full_name":"team/project"},"head_repository":{"id":42,"full_name":"team/project","fork":false},"run_attempt":1,"head_sha":"abcdef","head_branch":"main","actor":{"login":"octocat"},"event":"push","run_number":12,"display_title":"Check","html_url":"https://github.invalid/team/project/actions/runs/17","workflow_id":9}]}"#,
            ),
            (
                "runs/17/attempts/1/jobs",
                r#"{"jobs":[
                    {"id":31,"run_id":17,"status":"queued","name":"lint","labels":["wrq-ci","cpu-1","mem-2"],"head_sha":"abcdef"},
                    {"id":32,"run_id":17,"status":"queued","name":"wrong size","labels":["wrq-ci","cpu-999"],"head_sha":"abcdef"},
                    {"id":33,"run_id":17,"status":"queued","name":"external","labels":["ubuntu-latest"],"head_sha":"abcdef"},
                    {"id":34,"run_id":17,"status":"queued","name":"e2e","labels":["wrq-ci-kvm","cpu-8","mem-8","priority-high"],"head_sha":"abcdef"},
                    {"id":35,"run_id":17,"status":"queued","name":"mixed","labels":["wrq-ci","wrq-ci-kvm"],"head_sha":"abcdef"}
                ]}"#,
            ),
        ]
        .into_iter()
        .cycle()
        .take(9)
        {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert_eq!(
                request,
                format!("GET /api/v3/repos/team/project/actions/{path} HTTP/1.1\r\n")
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = dir.path().canonicalize().unwrap().join("token");
    std::fs::write(&token, "fixture-only\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    let config = dir.path().join("host.toml");
    std::fs::write(
        &config,
        format!(
            r#"
[cpus]
tla = [0]
general = [1]
[memory]
total = "8GiB"
reserve = "1GiB"
[forges.test]
kind = "github"
api_url = "{api}"
token_file = {token:?}
repositories = ["team/project"]
job_label = "wrq-ci"
image = "fixture"
kvm_image = "fixture-kvm"
cpu_values = [1, 8]
memory_values_gib = [2, 8]
"#
        ),
    )
    .unwrap();
    let config = config.to_str().unwrap();
    let missing = check(&["--config", config, "--forge", "wrong"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("no matching GitHub table"));
    let no_policy = check(&["--config", config]);
    assert!(no_policy.status.success());
    let stdout = String::from_utf8(no_policy.stdout).unwrap();
    assert!(stdout.contains("refused: no accept list"), "{stdout}");

    let pool = dir.path().join("pool.toml");
    std::fs::write(
        &pool,
        r#"
[[hosts]]
name = "local"
context = "local"
platform = "linux/amd64"
kinds = ["container"]
config = "host.toml"
[hosts.accept]
actors = ["octocat"]
branches = ["main"]
events = ["push"]
"#,
    )
    .unwrap();
    let output = check(&["--pool", pool.to_str().unwrap(), "--host", "local"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("team/project job 31 run 17 lint [wrq-ci, cpu-1, mem-2] 1 CPU, 2 GiB"),
        "{stdout}"
    );
    assert!(
        stdout.contains("unsupported size label: cpu-999"),
        "{stdout}"
    );
    assert!(stdout.contains("missing label wrq-ci"), "{stdout}");
    assert!(
        stdout.contains(
            "mixed [wrq-ci, wrq-ci-kvm] skipped: request exactly one GitHub runner route"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("e2e [wrq-ci-kvm, cpu-8, mem-8, priority-high] 8 CPU, 8 GiB"),
        "{stdout}"
    );
    assert!(!stdout.contains("fixture-only"));

    let policy = std::fs::read_to_string(&pool)
        .unwrap()
        .replace("octocat", "maintainer");
    std::fs::write(&pool, &policy).unwrap();
    let pool_path = pool.to_str().unwrap();
    let refused = check(&["--pool", pool_path, "--host", "local"]);
    assert!(refused.status.success());
    let stdout = String::from_utf8(refused.stdout).unwrap();
    assert!(
        stdout.contains("refused: actor \"octocat\" not accepted"),
        "{stdout}"
    );
    assert!(!stdout.contains("1 CPU, 2 GiB"), "{stdout}");
    server.join().unwrap();

    let unknown = check(&["--pool", pool_path, "--host", "wrong"]);
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("unknown pool host"));
    std::fs::write(&pool, format!("{policy}\n{policy}")).unwrap();
    let duplicate = check(&["--pool", pool_path, "--host", "local"]);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("duplicate pool host"));
}
