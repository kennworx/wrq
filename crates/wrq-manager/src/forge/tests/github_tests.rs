use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::thread::JoinHandle;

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
    (config.clone(), dir, server)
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
    assert!(<Github as ForgeAdapter>::poll_credentials(&github).is_some());
    let (mut jobs, _) = <Github as ForgeAdapter>::poll(&github).unwrap();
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
