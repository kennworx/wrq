use super::*;

// r[verify ci.github-cache]
#[test]
fn github_cache_reuses_decoded_pages_until_replaced_or_unvalidated() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "ETag: first\r\n", RUN),
        (RUNS, "first", 200, "ETag: bad\r\n".into(), "{}".into()),
        (RUNS, "first", 304, String::new(), String::new()),
        (
            RUNS,
            "first",
            200,
            "ETag: second\r\n".into(),
            EMPTY_RUNS.into(),
        ),
        (RUNS, "second", 200, String::new(), RUN.into()),
        reply(RUNS, 304, "", ""),
    ]);
    let mut api = api::Api::default();
    let route = RUNS.strip_prefix("/api/v3").unwrap();
    let mut read = || {
        api.poll(&config.api_url, "fixture-only")?
            .pages::<Runs>(route, None)
    };
    let first = Arc::downgrade(&read().unwrap()[0]);
    assert_eq!(read().err().unwrap().to_string(), "invalid GitHub response");
    let cached = read().unwrap();
    assert!(Arc::ptr_eq(&first.upgrade().unwrap(), &cached[0]));
    drop(cached);
    let second = read().unwrap();
    assert!(first.upgrade().is_none());
    assert!(second[0].workflow_runs.is_empty());
    let previous = Arc::downgrade(&second[0]);
    drop(second);
    assert_eq!(read().unwrap()[0].workflow_runs[0].id, 17);
    assert!(previous.upgrade().is_none());
    assert_eq!(
        read().err().unwrap().to_string(),
        "GitHub returned 304 without a cached page"
    );
    server.join().unwrap();
}

// r[verify ci.github-cache]
// r[verify ci.github-origin]
#[test]
fn github_cache_does_not_use_a_job_validator_for_a_run_page() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "", RUN),
        reply(JOBS, 200, "ETag: jobs\r\n", QUEUED),
        reply(
            RUNS,
            200,
            format!("Link: <{JOBS}>; rel=next\r\n"),
            EMPTY_RUNS,
        ),
        reply(JOBS, 304, "", ""),
    ]);
    let github = Github::new(config);
    assert_eq!(github.queued_jobs().unwrap()[0].waiting.handle, "31");
    assert_eq!(
        github.queued_jobs().unwrap_err().to_string(),
        "GitHub returned 304 without a cached page"
    );
    server.join().unwrap();
}

// r[verify ci.github-cache]
// r[verify ci.github-attempt]
#[test]
fn github_cache_rechecks_jobs_against_the_current_run() {
    let (config, _dir, server) = fixture(vec![
        reply(RUNS, 200, "", push()),
        reply(JOBS, 200, "ETag: jobs\r\n", QUEUED),
        reply(RUNS, 200, "", push().replace("abcdef", "fedcba")),
        (JOBS, "jobs", 304, String::new(), String::new()),
    ]);
    let github = Github::with_accept(config, Some(accept_push()));
    assert_eq!(Github::poll(&github).unwrap().0.len(), 1);
    assert_eq!(
        Github::poll(&github).unwrap_err().to_string(),
        "GitHub job does not match its run"
    );
    server.join().unwrap();
}

// r[verify ci.github-cache]
// r[verify ci.github-scope]
#[test]
fn github_cached_repositories_follow_updated_links_on_304() {
    const REPOS: &str = "/api/v3/orgs/team/repos?type=all&per_page=100";
    const MORE: &str = "/api/v3/orgs/team/repos?type=all&per_page=100&page=2";
    let (mut config, _dir, server) = fixture(vec![
        reply(
            REPOS,
            200,
            format!("ETag: org\r\nLink: <{MORE}>; rel=next\r\n"),
            r#"[{"full_name":"team/old","archived":true}]"#,
        ),
        reply(MORE, 200, "", r#"[{"full_name":"team/project"}]"#),
        reply(RUNS, 200, "", RUN),
        reply(JOBS, 200, "", QUEUED),
        (
            REPOS,
            "org",
            304,
            format!("Link: <{REPOS}>; rel=last\r\n"),
            String::new(),
        ),
        (REPOS, "org", 304, String::new(), String::new()),
    ]);
    config.scope = GithubScope::Organization("team".into());
    let github = Github::new(config);
    assert_eq!(
        github.queued_jobs().unwrap()[0].source.project,
        "team/project"
    );
    assert!(github.queued_jobs().unwrap().is_empty());
    assert!(github.queued_jobs().unwrap().is_empty());
    server.join().unwrap();
}
