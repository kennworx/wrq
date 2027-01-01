use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::thread::JoinHandle;

#[path = "github_tests/page_cache.rs"]
mod page_cache;

const RUNS: &str = "/api/v3/repos/team/project/actions/runs?status=queued";
const RUNS_2: &str = "/api/v3/repositories/42/actions/runs?status=queued&page=2";
const JOBS: &str = "/api/v3/repos/team/project/actions/runs/17/attempts/1/jobs";
const JOBS_2: &str = "/api/v3/repositories/42/actions/runs/17/attempts/1/jobs?page=2";
const RERUN_JOBS: &str = "/api/v3/repos/team/project/actions/runs/17/attempts/2/jobs";
const RUN: &str = r#"{"workflow_runs":[{"id":17,"status":"queued","run_attempt":1,"repository":{"id":42,"full_name":"team/project"},"head_sha":"abcdef","head_branch":"feature/ci","actor":{"login":"outside"},"event":"pull_request","run_number":12,"display_title":"Run the checks","html_url":"https://github.invalid/team/project/actions/runs/17","workflow_id":9}]}"#;
const EMPTY_RUNS: &str = r#"{"workflow_runs":[]}"#;
const QUEUED: &str = r#"{"jobs":[{"id":31,"run_id":17,"status":"queued","name":"lint","labels":["wrq-ci","cpu-1"],"head_sha":"abcdef"}]}"#;
const ACTIVE: &str = r#"{"jobs":[{"id":32,"run_id":17,"status":"in_progress","name":"lint","labels":["wrq-ci"],"head_sha":"abcdef"}]}"#;

type Reply = (&'static str, &'static str, u16, String, String);

fn reply(
    path: &'static str,
    status: u16,
    headers: impl Into<String>,
    body: impl Into<String>,
) -> Reply {
    (path, "", status, headers.into(), body.into())
}

fn fixture(replies: Vec<Reply>) -> (GithubConfig, tempfile::TempDir, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for (path, etag, status, headers, body) in replies {
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = BufReader::new(&stream).lines();
                let req_line = request.next().unwrap().unwrap();
                let headers_in: Vec<_> = request
                    .map(std::result::Result::unwrap)
                    .take_while(|line| !line.is_empty())
                    .map(|line| line.to_ascii_lowercase())
                    .collect();
                if req_line.contains("?status=in_progress ") && !path.contains("status=in_progress")
                {
                    write!(
                        stream,
                        "HTTP/1.1 200 Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{EMPTY_RUNS}",
                        EMPTY_RUNS.len()
                    )
                    .unwrap();
                    continue;
                }
                assert_eq!(req_line, format!("GET {path} HTTP/1.1"));
                assert_eq!(
                    headers_in
                        .iter()
                        .find_map(|line| line.strip_prefix("if-none-match: "))
                        .unwrap_or_default(),
                    etag
                );
                assert!(headers_in
                    .iter()
                    .any(|line| line.starts_with("authorization: bearer fixture-")));
                write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                break;
            }
        }
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = dir.path().canonicalize().unwrap().join("token");
    std::fs::write(&token, "fixture-only\n").unwrap();
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
    (github_config(&api_url, &token), dir, server)
}

fn github_config(api_url: &str, token: &std::path::Path) -> GithubConfig {
    let host = wrq_core::HostConfig::parse(&format!(
        r#"
[cpus]
tla = [0]
general = [1]
[memory]
total = "8GiB"
reserve = "1GiB"
[forges.test]
kind = "github"
api_url = "{api_url}"
token_file = {token:?}
repositories = ["team/project"]
job_label = "wrq-ci"
image = "fixture"
"#
    ))
    .unwrap();
    let wrq_core::ForgeConfig::Github(config) = &host.forges["test"] else {
        panic!("GitHub fixture")
    };
    config.clone()
}

#[test]
fn github_polls_keep_alive_across_304_and_token_rotation() {
    crate::forge::poll_http_tests::check_keep_alive(
        "authorization: bearer ",
        EMPTY_RUNS,
        2,
        true,
        |base, token| {
            let github = Github::new(github_config(&format!("{base}/api/v3"), token));
            move || assert!(github.queued_jobs().unwrap().is_empty())
        },
    );
}

// r[verify ci.github-auth]
// r[verify ci.github-cache]
#[test]
fn github_poll_reuses_socket_after_chunked_401_and_retries_with_rotated_token() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};

    let listener = wrq_runner::block_on_io(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let base = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let token = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    let path = token.path().canonicalize().unwrap();
    std::fs::write(&path, "first").unwrap();
    let github = Github::new(github_config(&base, &path));
    let server = wrq_runner::io_runtime().spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(3), async move {
            let mut socket = AsyncBufReader::new(listener.accept().await.unwrap().0);
            drop(listener);
            let fresh = format!(
                "HTTP/1.1 200 OK\r\nETag: \"runs\"\r\nContent-Length: {}\r\n\r\n{EMPTY_RUNS}",
                EMPTY_RUNS.len()
            );
            // A chunked body must be read to EOF even if it fits in the header buffer.
            let denied = concat!(
                "HTTP/1.1 401 Unauthorized\r\nTransfer-Encoding: chunked\r\n\r\n",
                "6\r\ndenied\r\n0\r\n\r\n"
            );
            let fresh = fresh.as_str();
            for (token, cached, response) in [
                ("first", false, fresh),
                ("first", false, fresh),
                ("first", true, denied),
                ("second", false, fresh),
                ("second", false, fresh),
            ] {
                let mut request = String::new();
                while !request.ends_with("\r\n\r\n") {
                    assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
                }
                request.make_ascii_lowercase();
                assert!(request.contains(&format!("\r\nauthorization: bearer {token}\r\n")));
                assert_eq!(request.contains("\r\nif-none-match: \"runs\"\r\n"), cached);
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        })
        .await
        .expect("GitHub polls did not finish on the original socket");
    });
    assert!(github.queued_jobs().unwrap().is_empty());
    for _ in 0..2 {
        assert_eq!(
            github.queued_jobs().unwrap_err().to_string(),
            "GitHub API HTTP 401"
        );
    }
    std::fs::write(&path, "second").unwrap();
    assert!(github.queued_jobs().unwrap().is_empty());
    wrq_runner::block_on_io(server).unwrap();
}

// r[verify ci.github-backoff]
#[tokio::test(start_paused = true)]
async fn github_poll_retries_rejected_credentials_after_backoff() {
    for (headers, seconds) in [("", 60), ("Retry-After: 90\r\n", 90)] {
        let (config, _dir, server) = fixture(vec![
            reply(RUNS, 401, headers, "denied"),
            reply(RUNS, 200, "", EMPTY_RUNS),
        ]);
        let github = Github::new(config);
        let poll_error = || github.queued_jobs().unwrap_err().to_string();
        assert_eq!(poll_error(), "GitHub API HTTP 401");
        tokio::time::advance(std::time::Duration::from_secs(seconds - 1)).await;
        assert_eq!(poll_error(), "GitHub API HTTP 401");
        tokio::time::advance(std::time::Duration::from_secs(1)).await;
        assert!(github.queued_jobs().unwrap().is_empty());
        server.join().unwrap();
    }
}

#[test]
fn github_overlapping_named_polls_keep_alive_on_one_origin() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};

    let listener = wrq_runner::block_on_io(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let base = format!("http://{}/api/v3", listener.local_addr().unwrap());
    let token = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    let path = token.path().canonicalize().unwrap();
    std::fs::write(&path, "fixture-only").unwrap();
    let [first, second] = ["first", "second"]
        .map(|name| Github::with_cached_api(name, github_config(&base, &path), None));

    let server = wrq_runner::io_runtime().spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(3), async move {
            let mut sockets = [
                AsyncBufReader::new(listener.accept().await.unwrap().0),
                AsyncBufReader::new(listener.accept().await.unwrap().0),
            ];
            drop(listener); // Neither poller may open a third connection.
            let fresh = format!(
                "HTTP/1.1 200 OK\r\nETag: \"runs\"\r\nContent-Length: {}\r\n\r\n{EMPTY_RUNS}",
                EMPTY_RUNS.len()
            );
            let mut request = String::new();
            for cached in [false, true, true] {
                let response = if cached {
                    "HTTP/1.1 304 Not Modified\r\n\r\n"
                } else {
                    &fresh
                };
                for status in ["in_progress", "queued"] {
                    // Withhold both responses until both polls are in flight.
                    for socket in &mut sockets {
                        request.clear();
                        while !request.ends_with("\r\n\r\n") {
                            assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
                        }
                        request.make_ascii_lowercase();
                        assert!(request.contains(&format!("?status={status} ")));
                        assert_eq!(request.contains("\r\nif-none-match: \"runs\"\r\n"), cached);
                    }
                    for socket in &mut sockets {
                        socket
                            .get_mut()
                            .write_all(response.as_bytes())
                            .await
                            .unwrap();
                    }
                }
            }
        })
        .await
        .expect("overlapping GitHub polls did not finish on the original sockets");
    });
    for _ in 0..3 {
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(first.queued_jobs().unwrap().is_empty()));
            assert!(second.queued_jobs().unwrap().is_empty());
        });
    }
    wrq_runner::block_on_io(server).unwrap();
}

// r[verify ci.github-cache]
// r[verify ci.github-advisory]
#[test]
fn github_poll_follows_links_and_keeps_metadata_on_304() {
    let (config, _dir, server) = fixture(vec![
        reply(
            RUNS,
            200,
            format!(
                "ETag: \"runs\"\r\nLink: <{RUNS_2}>; rel=\"next\", </ignored>; rel=\"last\"\r\n"
            ),
            RUN,
        ),
        reply(RUNS_2, 200, "", RUN.replace("\"queued\"", "\"completed\"")),
        reply(
            JOBS,
            200,
            format!("ETag: \"jobs\"\r\nLink: <{JOBS_2}>; rel=next\r\n"),
            ACTIVE,
        ),
        reply(JOBS_2, 200, "ETag: \"page-2\"\r\n", QUEUED),
        (RUNS, "\"runs\"", 304, String::new(), String::new()),
        reply(RUNS_2, 200, "", EMPTY_RUNS),
        (
            JOBS,
            "\"jobs\"",
            304,
            format!("Link: <{JOBS_2}>; rel=\"next\"\r\n"),
            String::new(),
        ),
        (JOBS_2, "\"page-2\"", 304, String::new(), String::new()),
    ]);
    let github = Github::new(config);
    let mut jobs = github.queued_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    let job = jobs.pop().unwrap();
    assert_eq!(job.waiting.handle, "31");
    assert_eq!(job.waiting.name, "lint");
    assert_eq!(job.waiting.labels, ["wrq-ci", "cpu-1"]);
    assert_eq!(job.waiting.head_sha.as_deref(), Some("abcdef"));
    assert_eq!(job.source.project, "team/project");
    assert!(job.source.resolved_repository && job.source.branch_checked);
    assert_eq!(job.source.repo_id, 42);
    assert_eq!(job.source.run_id, 17);
    assert_eq!(job.source.commit.as_deref(), Some("abcdef"));
    assert_eq!(job.source.branch.as_deref(), Some("feature/ci"));
    assert_eq!(job.source.r#ref.as_deref(), Some("feature/ci"));
    assert_eq!(job.source.actor.as_deref(), Some("outside"));
    assert_eq!(job.source.event.as_deref(), Some("pull_request"));
    assert_eq!(job.source.run, Some(12));
    assert_eq!(job.source.title.as_deref(), Some("Run the checks"));
    assert_eq!(
        job.source.run_url.as_deref(),
        Some("https://github.invalid/team/project/actions/runs/17")
    );
    let (waiting, complete) = <Github as ForgeAdapter>::poll(&github).unwrap();
    assert!(!complete);
    assert!(waiting.is_empty());
    server.join().unwrap();
}

// r[verify ci.github-backoff]
// r[verify ci.github-cache]
#[test]
fn github_poll_stops_on_primary_limit_and_discards_cache_on_credential_change() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "ETag: \"runs\"\r\n", EMPTY_RUNS),
        (
            RUNS,
            "\"runs\"",
            200,
            "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 4102444800\r\n".into(),
            RUN.into(),
        ),
        reply(RUNS, 200, "", EMPTY_RUNS),
    ]);
    let github = Github::new(config.clone());
    assert!(github.queued_jobs().unwrap().is_empty());
    for _ in 0..2 {
        assert!(github
            .queued_jobs()
            .unwrap_err()
            .to_string()
            .contains("rate limited"));
    }
    let GithubAuth::TokenFile(path) = config.auth else {
        panic!("expected fixture token file")
    };
    std::fs::write(path, "fixture-rotated").unwrap();
    assert!(github.queued_jobs().unwrap().is_empty());
    server.join().unwrap();
}

// r[verify ci.github-backoff]
#[test]
fn github_poll_honors_retry_after_and_does_not_repeat_request() {
    for (status, headers) in [(403, "Retry-After: 60\r\n"), (429, "")] {
        let (config, _dir, server) = fixture(vec![reply(RUNS, status, headers, "fixture-only")]);
        let github = Github::new(config);
        assert_eq!(
            github.queued_jobs().unwrap_err().to_string(),
            format!("GitHub API HTTP {status}")
        );
        assert!(github
            .queued_jobs()
            .unwrap_err()
            .to_string()
            .contains("rate limited"));
        server.join().unwrap();
    }
}

// r[verify ci.github-backoff]
#[test]
fn github_poll_distinguishes_secondary_limits_from_permission_errors() {
    let (config, _dir, server) = fixture(vec![
        reply(
            RUNS,
            403,
            "X-RateLimit-Remaining: 5\r\n",
            r#"{"message":"Resource not accessible by integration"}"#,
        ),
        reply(
            RUNS,
            403,
            "X-RateLimit-Remaining: 5\r\n",
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
        ),
    ]);
    let github = Github::new(config);
    for _ in 0..2 {
        assert_eq!(
            github.queued_jobs().unwrap_err().to_string(),
            "GitHub API HTTP 403"
        );
    }
    server.join().unwrap();
    assert!(github
        .queued_jobs()
        .unwrap_err()
        .to_string()
        .contains("rate limited"));
}

#[test]
fn github_poll_keeps_page_validator_after_a_later_request_fails() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "ETag: \"runs\"\r\n", RUN),
        reply(JOBS, 429, "Retry-After: 0\r\n", ""),
        (RUNS, "\"runs\"", 304, String::new(), String::new()),
        reply(JOBS, 200, "", QUEUED),
    ]);
    let github = Github::new(config);
    assert_eq!(
        github.queued_jobs().unwrap_err().to_string(),
        "GitHub API HTTP 429"
    );
    let jobs = github.queued_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs.first().unwrap().waiting.handle, "31");
    server.join().unwrap();
}

// r[verify ci.github-origin]
// r[verify ci.github-cache]
#[test]
fn github_poll_rejects_untrusted_or_unmatched_responses() {
    for (replies, error) in [
        (
            vec![reply(
                RUNS,
                200,
                "Link: <https://another.invalid/api/v3/runs>; rel=\"next\"\r\n",
                EMPTY_RUNS,
            )],
            "pagination link leaves",
        ),
        (
            vec![reply(RUNS, 200, "Link: invalid\r\n", EMPTY_RUNS)],
            "invalid GitHub pagination link",
        ),
        (vec![reply(RUNS, 304, "", "")], "without a cached page"),
        (
            vec![reply(RUNS, 200, "", "fixture-only")],
            "invalid GitHub response",
        ),
        (
            vec![reply(
                RUNS,
                200,
                "",
                RUN.replace("team/project", "other/project"),
            )],
            "run repository mismatch",
        ),
        (
            vec![
                reply(RUNS, 200, "", RUN),
                reply(JOBS, 200, "", QUEUED.replace("abcdef", "other")),
            ],
            "does not match its run",
        ),
    ] {
        let (config, _dir, server) = fixture(replies);
        let result = Github::new(config).queued_jobs().unwrap_err().to_string();
        assert!(result.contains(error), "{result}");
        assert!(!result.contains("fixture-only"));
        server.join().unwrap();
    }
}

// r[verify ci.github-auth]
#[test]
fn github_poll_refuses_unsupported_config_and_malformed_auth_before_http() {
    let (mut config, _dir, server) = fixture(vec![]);
    let GithubAuth::TokenFile(path) = config.auth.clone() else {
        panic!("expected fixture token file")
    };
    std::fs::write(&path, "fixture only").unwrap();
    let error = |config: &GithubConfig| {
        Github::new(config.clone())
            .queued_jobs()
            .unwrap_err()
            .to_string()
    };
    assert!(error(&config).contains("invalid GitHub token"));
    std::fs::write(&path, "fixture-only").unwrap();
    server.join().unwrap();
    assert!(error(&config).contains("GitHub API request failed"));
    config.auth = GithubAuth::App {
        app_id: 1_u64.try_into().unwrap(),
        installation_id: 1_u64.try_into().unwrap(),
        app_key_file: path,
    };
    assert!(error(&config).contains("App authentication is not supported"));
}

fn push() -> String {
    RUN.replace(
        "\"head_sha\"",
        r#""head_repository":{"id":42,"full_name":"team/project","fork":false},"head_sha""#,
    )
    .replace("pull_request", "push")
    .replace("outside", "octocat")
    .replace("feature/ci", "main")
}

fn accept_push() -> PoolAccept {
    PoolAccept {
        actors: Some(vec!["octocat".into()]),
        branches: Some(vec!["main".into()]),
        events: Some(vec![
            "push".into(),
            "pull_request".into(),
            "pull_request_target".into(),
        ]),
        ..PoolAccept::default()
    }
}

fn rerun(initiator: &str) -> String {
    push().replace(
        "\"run_attempt\":1",
        &format!(r#""run_attempt":2,"triggering_actor":{initiator}"#),
    )
}

// r[verify ci.github-attempt]
#[test]
fn github_poll_never_offers_jobs_from_a_different_attempt() {
    let other_attempt = QUEUED.replace(r#""run_id":17"#, r#""run_id":17,"run_attempt":2"#);
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "", other_attempt),
    ]);
    let github = Github::with_accept(config, Some(accept_push()));
    let result = <Github as ForgeAdapter>::poll(&github);
    assert!(
        matches!(&result, Err(error) if error.to_string().contains("job attempt mismatch")),
        "{result:?}"
    );
    server.join().unwrap();
}

// r[verify ci.github-attempt]
#[test]
fn github_poll_refuses_to_guess_the_attempt() {
    for run in [
        push().replace("\"run_attempt\":1,", ""),
        push().replace("\"run_attempt\":1", "\"run_attempt\":0"),
    ] {
        let (config, _dir, server) = fixture(vec![reply(RUNS, 200, "", run)]);
        let error = Github::new(config).queued_jobs().unwrap_err();
        assert_eq!(
            error.to_string(),
            "GitHub run 17: missing or invalid run attempt"
        );
        server.join().unwrap();
    }
}

// r[verify ci.github-attempt]
#[test]
fn github_poll_refuses_a_next_link_to_another_attempt() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "ETag: \"runs\"\r\n", push()),
        reply(JOBS, 200, "ETag: \"jobs\"\r\n", ACTIVE),
        (RUNS, "\"runs\"", 304, String::new(), String::new()),
        (
            JOBS,
            "\"jobs\"",
            304,
            format!("Link: <{RERUN_JOBS}?page=2>; rel=next\r\n"),
            String::new(),
        ),
    ]);
    let github = Github::with_accept(config, Some(accept_push()));
    assert!(github.queued_jobs().unwrap().is_empty());
    let error = <Github as ForgeAdapter>::poll(&github).unwrap_err();
    assert_eq!(
        error.to_string(),
        "GitHub job pagination link leaves the observed attempt"
    );
    server.join().unwrap();
}

// r[verify ci.github-rerun]
#[test]
fn github_policy_checks_both_actors_on_rerun() {
    for (run, jobs, reason) in [
        (
            rerun(r#"{"login":"outside"}"#),
            RERUN_JOBS,
            r#"rerun actor "outside" not accepted"#,
        ),
        (rerun("null"), RERUN_JOBS, "missing rerun actor"),
        (
            rerun(r#"{"login":"octocat"}"#).replace(
                r#""actor":{"login":"octocat"}"#,
                r#""actor":{"login":"outside"}"#,
            ),
            RERUN_JOBS,
            r#"actor "outside" not accepted"#,
        ),
        (
            rerun(r#"{"login":"outside"}"#).replace("\"run_attempt\":2", "\"run_attempt\":1"),
            JOBS,
            "first run actor and triggering actor differ",
        ),
    ] {
        let (config, _dir, server) = fixture(vec![
            reply(RUNS, 200, "ETag: \"run\"\r\n", run),
            reply(jobs, 200, "ETag: \"jobs\"\r\n", QUEUED),
            (RUNS, "\"run\"", 304, String::new(), String::new()),
            (jobs, "\"jobs\"", 304, String::new(), String::new()),
        ]);
        let accept = accept_push();
        let github = Github::with_accept(config, Some(accept.clone()));
        assert_eq!(
            github.queued_jobs().unwrap()[0].launch_eligibility(Some(&accept)),
            Err(reason.into())
        );
        assert!(<Github as ForgeAdapter>::poll(&github)
            .unwrap()
            .0
            .is_empty());
        server.join().unwrap();
    }
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "", rerun(r#"{"login":"maintainer"}"#)),
        reply(
            RERUN_JOBS,
            200,
            "",
            QUEUED.replace(r#""run_id":17"#, r#""run_id":17,"run_attempt":2"#),
        ),
    ]);
    let accept = PoolAccept {
        actors: Some(vec!["octocat".into(), "maintainer".into()]),
        ..accept_push()
    };
    let github = Github::with_accept(config, Some(accept));
    assert_eq!(<Github as ForgeAdapter>::poll(&github).unwrap().0.len(), 1);
    server.join().unwrap();
}

// r[verify ci.github-policy]
// r[verify ci.github-cache]
#[test]
fn github_policy_refuses_runs_before_they_reach_intake() {
    for (run, reason) in [
        (
            push().replace("octocat", "outside"),
            "actor \"outside\" not accepted",
        ),
        (
            push().replace("main", "feature/ci"),
            "branch \"feature/ci\" not accepted",
        ),
        (
            push().replace("push", "pull_request_target"),
            "event \"pull_request_target\" not accepted",
        ),
        (
            push().replace("push", "pull_request"),
            "event \"pull_request\" not accepted",
        ),
        (
            push()
                .replace("push", "pull_request")
                .replace("false", "true")
                .replace("team/project\",\"fork", "contributor/project\",\"fork"),
            "head repository \"contributor/project\" is a fork",
        ),
        (
            push().replace("team/project\",\"fork", "other/project\",\"fork"),
            "head repository \"other/project\" differs from \"team/project\"",
        ),
        (
            push().replace(",\"fork\":false", ""),
            "head repository \"team/project\" has no fork flag",
        ),
        (RUN.into(), "missing head repository"),
        (
            push().replace(r#"{"login":"octocat"}"#, "null"),
            "missing actor",
        ),
    ] {
        let updated_title = run.replace("Run the checks", "Updated title");
        let (config, _dir, server) = fixture(vec![
            reply(RUNS, 200, "ETag: \"runs\"\r\n", run),
            reply(JOBS, 200, "ETag: \"jobs\"\r\n", QUEUED),
            (RUNS, "\"runs\"", 304, String::new(), String::new()),
            (JOBS, "\"jobs\"", 304, String::new(), String::new()),
            (
                RUNS,
                "\"runs\"",
                200,
                "ETag: \"changed\"\r\n".into(),
                updated_title,
            ),
            (JOBS, "\"jobs\"", 304, String::new(), String::new()),
            (RUNS, "\"changed\"", 304, String::new(), String::new()),
            (JOBS, "\"jobs\"", 304, String::new(), String::new()),
        ]);
        let accept = accept_push();
        let github = Github::with_accept(config, Some(accept.clone()));
        let first = github.queued_jobs().unwrap();
        assert_eq!(
            first[0].launch_eligibility(Some(&accept)),
            Err(reason.into())
        );
        let cached = github.queued_jobs().unwrap();
        assert_eq!(
            cached[0].launch_eligibility(Some(&accept)),
            Err(reason.into())
        );
        let changed = github.queued_jobs().unwrap();
        assert_eq!(changed[0].source.title.as_deref(), Some("Updated title"));
        assert_eq!(
            changed[0].launch_eligibility(Some(&accept)),
            Err(reason.into())
        );
        // Neutral intake cannot see a refused job even if it could otherwise admit it.
        assert!(<Github as ForgeAdapter>::poll(&github)
            .unwrap()
            .0
            .is_empty());
        server.join().unwrap();
    }
}

// r[verify ci.github-policy]
#[test]
fn github_adapter_has_no_launch_or_startup_binding() {
    let (config, dir, server) = fixture(vec![
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "", QUEUED),
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "", QUEUED),
    ]);
    let accept = accept_push();
    let github = Github::with_accept(config, Some(accept.clone()));
    let listed = github.queued_jobs().unwrap();
    assert_eq!(listed[0].launch_eligibility(Some(&accept)), Ok(()));
    let restricted = PoolAccept {
        repositories: Some(vec!["other/project".into()]),
        ..accept
    };
    assert_eq!(
        listed[0].launch_eligibility(Some(&restricted)),
        Err("accept.repositories does not match".into())
    );
    let copy = github.clone();
    assert!(github == copy);
    assert!(Github::new((*github.config).clone()) != copy);
    assert_eq!(
        <Github as ForgeAdapter>::poll_interval(&github),
        std::time::Duration::from_secs(5)
    );
    let token = Github::poll_credentials(&github).unwrap();
    std::fs::write(dir.path().join("token"), "invalid token").unwrap();
    assert!(Github::poll_credentials(&github).is_err());
    let (mut jobs, _) = Github::poll_with_credentials(&github, &token).unwrap();
    let (repo, job) = jobs.pop().unwrap();
    let provisioned = <Github as ForgeAdapter>::provision(&github, &repo, &job)
        .unwrap()
        .expect("GitHub job with job_label provisions");
    assert!(provisioned.launch.is_none());
    assert!(provisioned.github_launch.is_some());
    assert_eq!(provisioned.metadata.forge, "github");
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    assert!(Github::settings(&coordinator.state).is_none());
    server.join().unwrap();
}

// r[verify ci.github-kvm]
#[test]
fn github_kvm_requires_a_distinct_route_and_an_operator_image() {
    let (mut config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "", QUEUED),
    ]);
    config.cpu_values = vec![8_u32.try_into().unwrap()];
    let ordinary = Github::with_accept(config.clone(), Some(accept_push()));
    let (mut jobs, _) = Github::poll(&ordinary).unwrap();
    let (repo, mut job) = jobs.pop().unwrap();
    server.join().unwrap();
    job.labels = ["wrq-ci-kvm", "cpu-8", "mem-8", "priority-high"]
        .map(String::from)
        .into();
    assert!(Github::provision(&ordinary, &repo, &job).unwrap().is_none());
    assert_eq!(
        runner_image(&config, &job.labels).err().unwrap(),
        "kvm_image is not configured"
    );

    config.kvm_image = Some("fixture/kvm:1".into());
    let enabled = Github::with_accept(config, Some(accept_push()));
    let vm = Github::provision(&enabled, &repo, &job).unwrap().unwrap();
    assert_eq!(vm.demand.cpus, Some(8));
    assert_eq!(vm.demand.memory_mib, Some(8192));
    assert_eq!(vm.demand.priority, Some(200));
    let launch = vm.github_launch.unwrap();
    assert_eq!(launch.labels, job.labels);
    assert_eq!(launch.image, "fixture/kvm:1");
    let file = wrq_core::JobFile::parse(&vm.job_file).unwrap();
    let declared = file.job(&vm.name).unwrap();
    assert!(declared.tools);
    assert!(launch.requires_settings_host());
    let direct = wrq_core::JobFile::parse(include_str!("../../../../../.wrq.toml")).unwrap();
    let caches = &direct.job("e2e").unwrap().volumes;
    let compose: serde_json::Value =
        serde_norway::from_str(include_str!("../../../../../docker.compose/e2e.yml")).unwrap();
    let workspace = compose["services"]["software"]["volumes"]
        .as_array()
        .unwrap();
    assert_eq!(declared.volumes.len(), caches.len());
    let mut other = launch.clone();
    other.repository = "a/b-c".into();
    let keys: Vec<_> = other.cache_mounts().collect();
    other.repository = "a-b/c".into();
    assert!(other.cache_mounts().all(|mount| !keys.contains(&mount)));
    for compose in [
        vm.compose,
        launch.compose(Some(std::path::Path::new("/filter"))),
    ] {
        let doc: serde_json::Value = serde_norway::from_str(&compose).unwrap();
        let service = &doc["services"]["job"];
        assert_eq!(service["devices"][0], "/dev/kvm:/dev/kvm");
        let mounts = service["volumes"].as_array().unwrap();
        for volume in workspace {
            let (key, path) = volume.as_str().unwrap().split_once(':').unwrap();
            let name = if caches.iter().any(|cache| cache == key) {
                declared
                    .volumes
                    .iter()
                    .find(|name| name.starts_with(&format!("{key}-")))
                    .unwrap()
                    .as_str()
            } else {
                key
            };
            assert!(doc["volumes"][name].is_object());
            assert!(mounts.contains(&serde_json::json!(format!("{name}:{path}"))));
        }
    }

    for extra in [
        "wrq-ci",
        "WRQ-CI",
        "wrq-ci-kvm",
        "ubuntu-latest",
        "freeze-ready",
    ] {
        job.labels.push(extra.into());
        assert!(Github::provision(&enabled, &repo, &job).unwrap().is_none());
        job.labels.pop();
    }
    let mut custom = (*enabled.config).clone();
    custom.scope = GithubScope::Organization("team".into());
    assert_eq!(
        runner_image(&custom, &job.labels).err().unwrap(),
        "KVM requires repository-scoped registration"
    );
    for label in ["freeze-ready", "cpu", "mem"] {
        let mut custom = (*enabled.config).clone();
        custom.job_label = label.into();
        job.labels[0] = format!("{label}-kvm");
        let settings = Github::with_accept(custom, Some(accept_push()));
        let vm = Github::provision(&settings, &repo, &job).unwrap().unwrap();
        assert!(!vm.freeze_ready);
        assert_eq!(vm.demand.cpus, Some(8));
        assert_eq!(vm.demand.memory_mib, Some(8192));
    }
    let mut sized = (*enabled.config).clone();
    sized.job_label = "cpu-8".into();
    let sized = Github::with_accept(sized, Some(accept_push()));
    let mut ordinary = job.clone();
    for labels in [
        vec!["CPU-8"],
        vec!["CPU-8", "cpu-1"],
        vec!["cpu-8", "Mem-8"],
    ] {
        ordinary.labels = labels.into_iter().map(String::from).collect();
        assert!(Github::provision(&sized, &repo, &ordinary)
            .unwrap()
            .is_none());
    }
    ordinary.labels = vec!["cpu-8".into()];
    assert_eq!(
        Github::provision(&sized, &repo, &ordinary)
            .unwrap()
            .unwrap()
            .demand
            .cpus,
        Some(8)
    );
    ordinary.labels.push("cpu-1".into());
    assert!(Github::provision(&sized, &repo, &ordinary)
        .err()
        .unwrap()
        .to_string()
        .contains("duplicate size label"));
    let mut overlapping = (*enabled.config).clone();
    overlapping.job_label = "priority-high".into();
    job.labels[0] = "priority-high-kvm".into();
    assert!(runner_image(&overlapping, &job.labels).is_err());
    job.labels[0] = "wrq-ci".into();
    let gate = Github::provision(&enabled, &repo, &job).unwrap().unwrap();
    assert_eq!(gate.github_launch.unwrap().image, "fixture");
    assert!(!gate.compose.contains("devices"));
    let file = wrq_core::JobFile::parse(&gate.job_file).unwrap();
    let declared = file.job(&gate.name).unwrap();
    assert!(!declared.tools);
    assert!(declared.volumes.is_empty());
}

// r[verify ci.github-scope]
#[test]
fn github_organization_scope_discovers_non_archived_repos() {
    let (mut config, _dir, server) = fixture(vec![
        reply(
            "/api/v3/orgs/team/repos?type=all&per_page=100",
            200,
            "Link: </api/v3/orgs/team/repos?type=all&per_page=100&page=2>; rel=\"next\"\r\n",
            r#"[{"full_name":"team/old","archived":true},{"full_name":"team/off","disabled":true},{"full_name":"../bad/repo"}]"#,
        ),
        reply(
            "/api/v3/orgs/team/repos?type=all&per_page=100&page=2",
            200,
            "",
            r#"[{"full_name":"team/project","archived":false,"disabled":false}]"#,
        ),
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "", QUEUED),
    ]);
    config.scope = wrq_core::GithubScope::Organization("team".into());
    let accept = PoolAccept {
        actors: Some(vec!["OctoCat".into()]),
        ..accept_push()
    };
    let github = Github::with_accept(config, Some(accept.clone()));
    let listed = github.queued_jobs().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].source.project, "team/project");
    assert_eq!(listed[0].launch_eligibility(Some(&accept)), Ok(()));
    assert!(!super::is_valid_org_repo("no-slash"));
    server.join().unwrap();
}
