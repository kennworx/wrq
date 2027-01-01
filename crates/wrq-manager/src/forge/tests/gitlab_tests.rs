use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use wrq_core::{GitlabConfig, GitlabScope, HostConfig, PoolAccept};

use crate::{
    forge_adapter::ForgeAdapter,
    gitlab::{api as gitlab_api, Gitlab},
};

fn serve_replies(
    listener: TcpListener,
    replies: Vec<(&'static str, Vec<(&'static str, String)>, String)>,
) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let mut requests = Vec::new();
        for (status, headers, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            requests.push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let mut response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
            for (k, v) in headers {
                response.push_str(&format!("{k}: {v}\r\n"));
            }
            response.push_str("Connection: close\r\n\r\n");
            response.push_str(&body);
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    })
}

fn gitlab_config(api_url: &str, token_file: &std::path::Path, scope: GitlabScope) -> GitlabConfig {
    let scope_toml = match scope {
        GitlabScope::Projects(ref list) => {
            let quoted: Vec<_> = list.iter().map(|p| format!("'{p}'")).collect();
            format!("projects = [{}]", quoted.join(", "))
        }
        GitlabScope::Group(ref group) => format!("group = '{group}'"),
    };
    let toml = format!(
        "[cpus]\ngeneral=[0,1,2,3]\ntla=[4,5,6,7]\n\
         [memory]\ntotal='16GiB'\nreserve='2GiB'\n\
         [forges.gitlab]\n\
         kind = 'gitlab'\n\
         api_url = '{api_url}'\n\
         {scope_toml}\n\
         token_file = '{}'\n\
         job_label = 'wrq-ci'\n\
         image = 'registry.gitlab.com/gitlab-org/gitlab-runner:latest'\n\
         accept_actors = ['alice']\n\
         accept_branches = ['main']\n",
        token_file.display()
    );
    HostConfig::parse(&toml).unwrap().forges["gitlab"]
        .as_gitlab()
        .unwrap()
        .clone()
}

#[test]
fn gitlab_polls_keep_alive_across_304_and_token_rotation() {
    crate::forge::poll_http_tests::check_keep_alive(
        "private-token: ",
        "[]",
        1,
        true,
        |base, token| {
            let gitlab = Gitlab::new(gitlab_config(
                &format!("{base}/api/v4"),
                token,
                GitlabScope::Projects(vec!["a/b".into()]),
            ));
            move || assert!(gitlab.pending_jobs().unwrap().is_empty())
        },
    );
}

#[test]
fn gitlab_api_pagination_etag_rate_limit_and_crud() {
    assert_eq!(
        gitlab_api::encode_path("group/sub/repo"),
        "group%2Fsub%2Frepo"
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/api/v4");
    let page2_url = format!("{base}/projects/a%2Fb/jobs?scope[]=pending&page=2");

    let server = serve_replies(
        listener,
        vec![
            // 1. Page 1 with ETag + Link next
            (
                "200 OK",
                vec![
                    ("ETag", "\"etag-1\"".into()),
                    ("Link", format!("<{page2_url}>; rel=\"next\"")),
                ],
                r#"[{"id":1,"name":"build","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci"],"commit":{"id":"aaaa","title":"Init"},"user":{"username":"alice"},"pipeline":{"id":10,"project_id":42,"source":"push","web_url":"https://gitlab.invalid/p/10"}}]"#.into(),
            ),
            // 2. Page 2 (non-pending job filtered out)
            (
                "200 OK",
                vec![],
                r#"[{"id":2,"name":"done","status":"success","ref":"main","tag_list":["wrq-ci"],"pipeline":{"id":10,"project_id":42,"source":"push"}}]"#.into(),
            ),
            // 3. Second poll: page 1 returns 304 Not Modified, page 2 returns 200
            ("304 Not Modified", vec![], String::new()),
            ("200 OK", vec![], "[]".into()),
            // 4. Rate-limit 429 with Retry-After
            ("429 Too Many Requests", vec![("Retry-After", "60".into())], String::new()),
            // 5. Rate-limit 429 with RateLimit-Reset
            ("429 Too Many Requests", vec![("RateLimit-Reset", "4102444800".into())], String::new()),
            // 6. Rate-limit 429 with no headers (fallback)
            ("429 Too Many Requests", vec![], String::new()),
            // 7. create_runner 201
            ("201 Created", vec![], r#"{"id":77,"token":"glrt-secret"}"#.into()),
            // 6. get_job 200
            ("200 OK", vec![], r#"{"id":1,"status":"success","runner":{"id":77}}"#.into()),
            // 7. delete_runner 204, 409, 500
            ("204 No Content", vec![], String::new()),
            ("409 Conflict", vec![], String::new()),
            ("500 Internal Server Error", vec![], String::new()),
        ],
    );

    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token_file = dir.path().join("tok");
    std::fs::write(&token_file, "glpat-test-token\n").unwrap();
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let cfg = gitlab_config(
        &base,
        &token_file,
        GitlabScope::Projects(vec!["a/b".into()]),
    );
    let poller = Gitlab::with_accept(cfg.clone(), Gitlab::effective_accept(&cfg, None));
    assert_eq!(
        Gitlab::poll_interval(&poller),
        std::time::Duration::from_secs(5)
    );
    assert_eq!(
        Gitlab::poll_credentials(&poller).unwrap(),
        "glpat-test-token"
    );

    // First poll: 2 pages, 1 pending job.
    let (waiting, complete) = Gitlab::poll(&poller).unwrap();
    assert!(!complete);
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].0, "a/b");
    assert_eq!(waiting[0].1.handle, "1");
    assert_eq!(waiting[0].1.repo_id, 42);

    // Second poll hits 304 ETag cache on page 1.
    let (waiting2, _) = Gitlab::poll(&poller).unwrap();
    assert_eq!(waiting2.len(), 1);

    // Third poll hits 429 (Retry-After) and sets backoff; fourth poll fails immediately from backoff.
    assert!(Gitlab::poll(&poller).is_err());
    assert!(Gitlab::poll(&poller)
        .unwrap_err()
        .to_string()
        .contains("rate limited"));

    // Fresh pollers exercise RateLimit-Reset and fallback 429 delay paths.
    let poller_reset = Gitlab::new(cfg.clone());
    assert!(Gitlab::poll(&poller_reset).is_err());
    let poller_fallback = Gitlab::new(cfg);
    assert!(Gitlab::poll(&poller_fallback).is_err());

    // CRUD endpoints + redacted Debug.
    let created = gitlab_api::create_runner(
        &base,
        "glpat-test-token",
        42,
        "wrq-job-1",
        &["wrq-ci".into()],
        std::time::Duration::from_secs(1800),
    )
    .unwrap();
    assert_eq!(created.runner_id, 77);
    let dbg = format!("{created:?}");
    assert!(dbg.contains("<redacted>"));
    assert!(!dbg.contains("glrt-secret"));

    let status = gitlab_api::get_job(&base, "glpat-test-token", "a/b", 1).unwrap();
    assert_eq!(status.status, "success");
    assert_eq!(status.runner.unwrap().id, 77);

    assert!(gitlab_api::delete_runner(&base, "glpat-test-token", 77).unwrap());
    assert!(!gitlab_api::delete_runner(&base, "glpat-test-token", 77).unwrap());
    assert!(gitlab_api::delete_runner(&base, "glpat-test-token", 77).is_err());

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 12);
    assert!(seen[0].contains("PRIVATE-TOKEN: glpat-test-token"));
    assert!(seen[2].contains("If-None-Match: \"etag-1\""));
}

// r[verify ci.gitlab-policy]
#[test]
fn gitlab_group_poll_eligibility_and_ssrf_guard() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/api/v4");
    let server = serve_replies(
        listener,
        vec![
            // Group projects listing
            (
                "200 OK",
                vec![],
                r#"[{"id":99,"path_with_namespace":"org/team/app"}]"#.into(),
            ),
            // Project pending jobs: one eligible, one wrong actor
            (
                "200 OK",
                vec![],
                r#"[
                    {"id":10,"name":"test","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci","cpu-2"],"commit":{"id":"bbbb"},"user":{"username":"alice"},"pipeline":{"id":5,"project_id":99,"source":"push"}},
                    {"id":11,"name":"evil","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci"],"commit":{"id":"cccc"},"user":{"username":"mallory"},"pipeline":{"id":6,"project_id":99,"source":"push"}},
                    {"id":12,"name":"spoof-tag","status":"pending","ref":"main","tag":true,"tag_list":["wrq-ci"],"commit":{"id":"dddd"},"user":{"username":"alice"},"pipeline":{"id":7,"project_id":99,"source":"push"}},
                    {"id":13,"name":"mr-job","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci"],"commit":{"id":"eeee"},"user":{"username":"alice"},"pipeline":{"id":8,"project_id":99,"source":"merge_request_event"}},
                    {"id":14,"name":"wrong-proj","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci"],"commit":{"id":"ffff"},"user":{"username":"alice"},"pipeline":{"id":9,"project_id":123,"source":"push"}}
                ]"#.into(),
            ),
            // Cross-origin Link header must be rejected
            (
                "200 OK",
                vec![("Link", "<http://evil.invalid/api/v4/jobs?page=2>; rel=\"next\"".into())],
                "[]".into(),
            ),
        ],
    );

    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token_file = dir.path().join("tok");
    std::fs::write(&token_file, "glpat-group\n").unwrap();
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let cfg = gitlab_config(&base, &token_file, GitlabScope::Group("org/team".into()));
    let poller = Gitlab::new(cfg.clone());
    let pending = poller.pending_jobs().unwrap();
    // id=14 had mismatched project_id (123 != 99) and is dropped.
    assert_eq!(pending.len(), 4);

    // No accept policy refuses launch.
    assert!(pending[0].launch_eligibility(None).is_err());
    let push_only = PoolAccept {
        events: Some(vec!["push".into()]),
        actors: Some(vec!["alice".into()]),
        branches: Some(vec!["main".into()]),
        ..PoolAccept::default()
    };
    assert!(pending[0].launch_eligibility(Some(&push_only)).is_ok());
    assert!(pending[1].launch_eligibility(Some(&push_only)).is_err());
    // Tag spoofing (`tag: true` with `ref: "main"`) is refused.
    assert!(pending[2].launch_eligibility(Some(&push_only)).is_err());
    // Unlisted event (`merge_request_event`) is refused when only `push` is accepted.
    assert!(pending[3].launch_eligibility(Some(&push_only)).is_err());

    // Explicit `merge_request_event` + wildcard branch/actor patterns are accepted; tags stay refused.
    let expanded = PoolAccept {
        events: Some(vec!["push".into(), "merge_request_event".into()]),
        actors: Some(vec!["AL*".into()]),
        branches: Some(vec!["m*".into(), "feat/*".into()]),
        ..PoolAccept::default()
    };
    assert!(pending[0].launch_eligibility(Some(&expanded)).is_ok());
    assert!(pending[2].launch_eligibility(Some(&expanded)).is_err());
    assert!(pending[3].launch_eligibility(Some(&expanded)).is_ok());
    let mut cfg_with_events = cfg.clone();
    cfg_with_events.accept_events = vec!["push".into(), "merge_request_event".into()];
    let synthesized = Gitlab::effective_accept(&cfg_with_events, None).unwrap();
    assert_eq!(
        synthesized.events,
        Some(vec!["push".into(), "merge_request_event".into()])
    );
    let mut empty_cfg = cfg.clone();
    empty_cfg.accept_actors.clear();
    empty_cfg.accept_branches.clear();
    empty_cfg.accept_events.clear();
    assert!(Gitlab::effective_accept(&empty_cfg, None).is_none());

    // Cross-origin Link header fails poll.
    assert!(poller
        .pending_jobs()
        .unwrap_err()
        .to_string()
        .contains("leaves the configured API"));

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 3);
}
