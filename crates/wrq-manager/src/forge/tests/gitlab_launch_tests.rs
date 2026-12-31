use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::net::UnixListener,
    path::Path,
    thread,
};

use wrq_core::{HostConfig, JobFile, JobId, Pool, PoolAccept, PoolHost};
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

use crate::{
    forge_adapter::{ForgeAdapter, ForgeLifecycle, ForgePolling, Forgejo, WaitingJob},
    forgejo_ci::NamedPollers,
    gitlab::{api as gitlab_api, Gitlab},
    gitlab_launch::{self, apply_conclusion, GitlabCiRequest},
    ForgeSource, Manager, SqliteStore,
};

fn write_token(dir: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("gitlab-token");
    fs::write(&path, "glpat-test-token\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn gitlab_host_toml(api_url: &str, token_file: &Path) -> String {
    format!(
        "[cpus]\ngeneral = [0, 1, 2, 3]\ntla = [4, 5, 6, 7]\n\
         [memory]\ntotal = '16GiB'\nreserve = '2GiB'\n\
         [forges.gitlab]\n\
         kind = 'gitlab'\n\
         api_url = '{api_url}'\n\
         projects = ['martynovs/wrq']\n\
         token_file = '{}'\n\
         job_label = 'wrq-ci'\n\
         image = 'registry.gitlab.com/gitlab-org/gitlab-runner:latest'\n\
         default_job_image = 'rust:1.99'\n\
         network = 'ci-net'\n\
         extra_hosts = ['gitlab.local:10.0.0.5']\n\
         ca_file = '/etc/ssl/ca.crt'\n\
         valid_volumes = ['cargo-registry']\n\
         cpu_values = [1, 2, 4]\n\
         memory_values_gib = [2, 4, 8]\n\
         default_cpus = 2\n\
         default_memory_gib = 4\n\
         ci_cap = '10m'\n\
         grace = '1m'\n\
         freeze_cap = '75s'\n\
         poll_interval = '2s'\n\
         accept_actors = ['martynovs']\n\
         accept_branches = ['main']\n",
        token_file.display()
    )
}

fn serve_http_sequence(
    listener: TcpListener,
    replies: Vec<(&'static str, String)>,
) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            let mut len = 0_usize;
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr.is_empty() {
                    break;
                }
                if let Some((n, v)) = hdr.split_once(':') {
                    if n.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut req_body = vec![0_u8; len];
            if len > 0 {
                reader.read_exact(&mut req_body).unwrap();
            }
            seen.push(format!(
                "{}{}",
                req_line,
                String::from_utf8_lossy(&req_body)
            ));
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        seen
    })
}

// r[verify ci.private-launch]
// r[verify ci.gitlab-launch]
// r[verify ci.gitlab-claim]
// r[verify ci.priority-labels]
// r[verify ci.attempt-failure]
#[test]
fn gitlab_ci_request_compose_job_file_and_conclusion_mapping() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let host =
        HostConfig::parse(&gitlab_host_toml("https://gitlab.example/api/v4", &token)).unwrap();
    let cfg = host.forges["gitlab"].as_gitlab().unwrap();

    // Missing project_id is rejected.
    assert!(GitlabCiRequest::from_waiting(
        cfg,
        "martynovs/wrq",
        0,
        100,
        20,
        vec!["wrq-ci".into()],
        2,
        4096
    )
    .is_err());

    let req = GitlabCiRequest::from_waiting(
        cfg,
        "martynovs/wrq",
        42,
        100,
        20,
        vec!["wrq-ci".into(), "priority-low".into()],
        2,
        4096,
    )
    .unwrap();
    assert_eq!(req.priority, 0);
    let high_req = GitlabCiRequest::from_waiting(
        cfg,
        "martynovs/wrq",
        42,
        101,
        20,
        vec!["wrq-ci".into(), "priority-high".into()],
        2,
        4096,
    )
    .unwrap();
    assert_eq!(high_req.priority, 200);
    assert_eq!(req.instance_url(), "https://gitlab.example");
    assert!(req.requires_settings_host());
    assert!(GitlabCiRequest::wrq_id(100).len() > 8);

    let filter = dir.path().join("filter");
    let compose = req.compose(Some(&filter));
    assert!(compose.contains("entrypoint:"));
    assert!(compose.contains("--wait-timeout 60"));
    assert!(compose.contains("WRQ_GITLAB_URL"));
    assert!(compose.contains("https://gitlab.example"));
    assert!(compose.contains("WRQ_GITLAB_JOB_IMAGE"));
    assert!(compose.contains("rust:1.99"));
    assert!(compose.contains("/run/wrq-ci:ro"));
    assert!(compose.contains("/etc/ssl/ca.crt:/etc/home-lan-ca/ca.crt:ro"));
    assert!(compose.contains("CI_SERVER_TLS_CA_FILE"));
    assert!(compose.contains("ci-net"));
    assert!(compose.contains("gitlab.local:10.0.0.5"));
    assert!(compose.contains("$$token"));
    assert!(!compose.contains("glpat-test-token"));

    let job_file = req.named_job_file("gate");
    let parsed = JobFile::parse(&job_file).unwrap();
    assert!(parsed.job("gate").is_ok());
    let demand = req.job_request(JobId::new("gl-1"));
    assert_eq!(demand.cpus, Some(2));
    assert_eq!(demand.memory_mib, Some(4096));

    // Conclusion mapping + runner ID verification.
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.outcome = Some(Outcome::Passed);
    let wrong_runner = gitlab_api::GitlabJobStatus {
        id: 100,
        status: "success".into(),
        runner: Some(gitlab_api::GitlabJobRunner { id: 999 }),
    };
    assert!(!apply_conclusion(&mut attempt, &wrong_runner, 88));

    let running = gitlab_api::GitlabJobStatus {
        id: 100,
        status: "running".into(),
        runner: Some(gitlab_api::GitlabJobRunner { id: 88 }),
    };
    assert!(!apply_conclusion(&mut attempt, &running, 88));

    let skipped = gitlab_api::GitlabJobStatus {
        id: 100,
        status: "skipped".into(),
        runner: Some(gitlab_api::GitlabJobRunner { id: 88 }),
    };
    assert!(apply_conclusion(&mut attempt, &skipped, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Passed));

    let canceled = gitlab_api::GitlabJobStatus {
        id: 100,
        status: "canceled".into(),
        runner: Some(gitlab_api::GitlabJobRunner { id: 88 }),
    };
    assert!(apply_conclusion(&mut attempt, &canceled, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Cancelled));

    let failed = gitlab_api::GitlabJobStatus {
        id: 100,
        status: "failed".into(),
        runner: Some(gitlab_api::GitlabJobRunner { id: 88 }),
    };
    attempt.outcome = Some(Outcome::Failed(42));
    assert!(apply_conclusion(&mut attempt, &failed, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Failed(42)));
    attempt.outcome = Some(Outcome::Passed);
    assert!(apply_conclusion(&mut attempt, &failed, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Failed(1)));
    // Preserve OOM and Timeout outcomes when GitLab reports failed.
    attempt.outcome = Some(Outcome::Oom);
    assert!(apply_conclusion(&mut attempt, &failed, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Oom));
    attempt.outcome = Some(Outcome::Timeout);
    assert!(apply_conclusion(&mut attempt, &failed, 88));
    assert_eq!(attempt.outcome, Some(Outcome::Timeout));
}

struct EnvGuard(&'static str);
impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
}

// r[verify ci.private-launch]
// r[verify ci.routing-label]
// r[verify ci.gitlab-launch]
// r[verify ci.gitlab-claim]
// r[verify ci.gitlab-cleanup]
#[test]
fn gitlab_launch_start_read_outcome_and_views_end_to_end() {
    let _engine = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let sock_path = dir.path().join("engine.sock");
    let engine_listener = UnixListener::bind(&sock_path).unwrap();
    let _engine_accept = thread::spawn(move || {
        while let Ok((mut stream, _)) = engine_listener.accept() {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(50)));
            let mut buf = [0_u8; 512];
            if stream.read(&mut buf).unwrap_or(0) > 0 {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });
    std::env::set_var("WRQ_CONTAINER_SOCKET", &sock_path);
    let _sock_guard = EnvGuard("WRQ_CONTAINER_SOCKET");

    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/api/v4", api_listener.local_addr().unwrap());
    let host = HostConfig::parse(&gitlab_host_toml(&api_url, &token)).unwrap();
    let opt_imgs = RunnerConfig::optional_image_references(&host);
    assert!(opt_imgs.iter().any(|img| img.contains("gitlab-runner")));
    assert!(opt_imgs.iter().any(|img| img == "rust:1.99"));
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator =
        Manager::open(store, dir.path().to_path_buf(), host.clone(), 30_000).unwrap();

    let waiting = WaitingJob {
        handle: "555".into(),
        labels: vec!["wrq-ci".into(), "cpu-2".into(), "mem-4".into()],
        repo_id: 42,
        run_id: 99,
        name: "gate".into(),
        head_sha: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
        metadata: Some(ForgeSource {
            forge: "gitlab".into(),
            forge_name: Some("gitlab".into()),
            repo_id: 42,
            run_id: 99,
            project: "martynovs/wrq".into(),
            commit: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
            run: Some(99),
            r#ref: Some("main".into()),
            branch: Some("main".into()),
            branch_checked: true,
            run_url: Some("https://gitlab.example/martynovs/wrq/-/jobs/555".into()),
            title: Some("Main gate".into()),
            workflow_id: None,
            actor: Some("martynovs".into()),
            event: Some("push".into()),
            resolved_repository: true,
        }),
    };
    let (settings, pin) = Gitlab::settings_for(&coordinator.state, Some("gitlab")).unwrap();
    assert!(pin.is_none());
    let mut skipped = waiting.clone();
    skipped.labels = vec!["other-runner".into()];
    assert!(Gitlab::provision(&settings, "martynovs/wrq", &skipped)
        .unwrap()
        .is_none());
    let mut bare = waiting.clone();
    bare.metadata = None;
    bare.name.clear();
    let bare_prov = Gitlab::provision(&settings, "martynovs/wrq", &bare)
        .unwrap()
        .unwrap();
    assert_eq!(bare_prov.name, "ci");
    assert_eq!(bare_prov.metadata.forge, "gitlab");

    coordinator
        .apply_named_ci_poll::<Gitlab>(
            Some("gitlab"),
            &[("martynovs/wrq".to_owned(), waiting)],
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let job_id = coordinator.state.jobs.keys().next().unwrap().clone();
    let job = coordinator.state.jobs.get(&job_id).unwrap().clone();
    assert!(job.is_ci());
    assert_eq!(job.ci_kind_label(), "GitLab CI job");
    let mut non_gitlab = job.clone();
    non_gitlab.gitlab_ci = None;
    assert_eq!(non_gitlab.ci_kind_label(), "Forgejo one-job");
    assert!(job.public().gitlab_ci.is_none());
    assert!(job.figures_key().is_some());
    assert_eq!(job.waiting_figures_key(), job.figures_key());

    // Exercise GitLab-specific wording in http_views (load_freeze_note) and pool_contact (loss_message).
    let mut frozen_job = job.clone();
    let mut frozen_status = crate::AttemptStatus::from(&crate::pool_service_tests::ended_attempt());
    frozen_status.overload_freeze = Some(wrq_runner::FreezeTime::default());
    frozen_job.attempt = Some(frozen_status);
    let view = crate::http_views::job(&coordinator.state, &frozen_job, "local", true).unwrap();
    let note = view["note"].as_str().unwrap_or_default();
    assert!(note.contains("GitLab's timeout keeps running"), "{note}");
    assert!(note.contains("75 s"), "{note}");
    let lost = crate::pool_contact::loss_message(
        &job,
        "box-a",
        wrq_core::JobAction::EndExpiredPlacement,
        None,
        1,
    );
    assert!(
        lost.contains("GitLab CI job may still be running"),
        "{lost}"
    );

    let server = serve_http_sequence(
        api_listener,
        vec![
            // 1. create_runner succeeds
            (
                "201 Created",
                r#"{"id":88,"token":"glrt-ephemeral"}"#.into(),
            ),
            // 2. First get_job returns running (triggers retry)
            (
                "200 OK",
                r#"{"id":555,"status":"running","runner":{"id":88}}"#.into(),
            ),
            // 3. Second get_job returns success
            (
                "200 OK",
                r#"{"id":555,"status":"success","runner":{"id":88}}"#.into(),
            ),
            // 4. delete_runner cleanup after outcome
            ("204 No Content", String::new()),
            // 5-7. Unclaimed read_outcome (3 retries with wrong runner) + delete_runner
            (
                "200 OK",
                r#"{"id":555,"status":"pending","runner":null}"#.into(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"pending","runner":null}"#.into(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"pending","runner":null}"#.into(),
            ),
            ("204 No Content", String::new()),
            // 8. create_runner fails with 500
            ("500 Internal Server Error", String::new()),
            // 9-10. create_runner succeeds, post-create start fails -> delete_runner cleanup
            ("201 Created", r#"{"id":89,"token":"glrt-cleanup"}"#.into()),
            ("204 No Content", String::new()),
        ],
    );

    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let admitted = coordinator.state.ledger.admit_next().unwrap();
    let declared = JobFile::parse_saved(&job.job_file)
        .unwrap()
        .job(&job.name)
        .unwrap()
        .clone();
    let make_req = || RunRequest {
        id: &job.id,
        tree: &job.tree,
        job: &declared,
        cpu_ids: &admitted.cpus,
        tests_pool: admitted.tests_pool.as_ref(),
        args: &[],
        project: &job.source.project,
        worktree: &job.source.worktree,
        owner: None,
    };

    // Start via ForgeLifecycle (Forgejo delegates gitlab_ci to gitlab_launch::start).
    let attempt = Forgejo
        .start(&runner, &job, make_req(), &admitted, None)
        .unwrap();
    runner.stop_container_api_proxy(&job.id);
    assert!(job.tree.join("gitlab-runner-id").exists());

    // read_outcome retries running -> success and deletes the ephemeral runner.
    let mut finished = attempt;
    finished.phase = Phase::Ended;
    finished.cleaned = true;
    finished.outcome = Some(Outcome::Passed);
    let outcome_attempt = Forgejo
        .read_outcome(&coordinator.state, &job, finished)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(outcome_attempt.outcome, Some(Outcome::Passed));
    assert!(!job.tree.join("gitlab-runner-id").exists());

    // Unclaimed job turns exit-0 Passed into Error and cleans up runner.
    fs::write(job.tree.join("gitlab-runner-id"), "88").unwrap();
    let mut unclaimed = crate::pool_service_tests::ended_attempt();
    unclaimed.phase = Phase::Ended;
    unclaimed.cleaned = true;
    unclaimed.outcome = Some(Outcome::Passed);
    let unclaimed_res = gitlab_launch::read_outcome(&job, unclaimed)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(unclaimed_res.outcome, Some(Outcome::Error(_))));
    assert!(!job.tree.join("gitlab-runner-id").exists());

    // create_runner failure cleans up proxy and returns Err.
    assert!(gitlab_launch::start(&runner, &job, make_req(), &admitted, None).is_err());

    // Post-create failure (missing tree) deletes the runner and stops proxy.
    let mut bad_tree_job = job.clone();
    bad_tree_job.tree = dir.path().join("no-such-tree");
    assert!(gitlab_launch::start(&runner, &bad_tree_job, make_req(), &admitted, None).is_err());

    // Invalid CPU limit fails set_github_ci_policy and stops proxy cleanly.
    let mut bad_cpu_job = job.clone();
    bad_cpu_job.gitlab_ci.as_mut().unwrap().cpus = 0;
    assert!(gitlab_launch::start(&runner, &bad_cpu_job, make_req(), &admitted, None).is_err());

    // Missing token turns exit-0 Passed into Error.
    fs::remove_file(&token).unwrap();
    let mut no_tok = crate::pool_service_tests::ended_attempt();
    no_tok.phase = Phase::Ended;
    no_tok.cleaned = true;
    no_tok.outcome = Some(Outcome::Passed);
    let no_tok_res = gitlab_launch::read_outcome(&job, no_tok)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(no_tok_res.outcome, Some(Outcome::Error(_))));

    // Missing gitlab_ci returns unchanged.
    let mut plain_job = job.clone();
    plain_job.gitlab_ci = None;
    let mut plain_ended = crate::pool_service_tests::ended_attempt();
    plain_ended.phase = Phase::Ended;
    plain_ended.cleaned = true;
    plain_ended.outcome = Some(Outcome::Passed);
    assert_eq!(
        gitlab_launch::read_outcome(&plain_job, plain_ended)
            .join()
            .unwrap()
            .unwrap()
            .outcome,
        Some(Outcome::Passed)
    );

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 11);
    assert!(seen[0].contains("\"project_id\":42"));
}

// r[verify ci.named-pollers]
#[test]
fn named_pollers_and_pool_mode_step_configured_gitlab_forges() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/api/v4", api_listener.local_addr().unwrap());
    let server = serve_http_sequence(
        api_listener,
        vec![
            // Single-host poll: one pending job
            (
                "200 OK",
                r#"[{"id":501,"name":"gate","status":"pending","ref":"main","tag":false,"tag_list":["wrq-ci","cpu-2","mem-4"],"commit":{"id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","title":"Main gate"},"user":{"username":"martynovs"},"pipeline":{"id":50,"project_id":42,"source":"push","web_url":"https://gitlab.example/martynovs/wrq/-/pipelines/50"}}]"#.into(),
            ),
            // Pool poll: empty pending jobs
            ("200 OK", "[]".into()),
        ],
    );

    let host = HostConfig::parse(&gitlab_host_toml(&api_url, &token)).unwrap();
    let opt_imgs = RunnerConfig::optional_image_references(&host);
    assert!(opt_imgs.iter().any(|img| img.contains("gitlab-runner")));
    assert!(opt_imgs.iter().any(|img| img == "rust:1.99"));
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator =
        Manager::open(store, dir.path().to_path_buf(), host.clone(), 30_000).unwrap();

    let mut pollers = Box::new(NamedPollers::default());
    pollers.step(&mut coordinator, 1_000);
    let start = std::time::Instant::now();
    while coordinator.state.jobs.is_empty() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        pollers.step(&mut coordinator, 1_001);
        std::thread::yield_now();
    }
    assert_eq!(coordinator.state.jobs.len(), 1);
    pollers.finish();

    // Pool mode: host_config_for, settings_for, and NamedPollers find the pool host.
    let pool = Pool::new(
        vec![PoolHost {
            name: "host1".into(),
            context: "local".into(),
            container: "wrq".into(),
            platform: "linux/amd64".into(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: Some(PoolAccept {
                events: Some(vec!["push".into()]),
                actors: Some(vec!["martynovs".into()]),
                branches: Some(vec!["main".into()]),
                ..PoolAccept::default()
            }),
            ledger: wrq_core::Ledger::new(host.clone()),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        0,
    )
    .unwrap();
    let store2 = SqliteStore::open(&dir.path().join("pool.sqlite")).unwrap();
    let mut pool_coord =
        Manager::open_pool(store2, dir.path().to_path_buf(), pool, 30_000).unwrap();
    let (_settings, pin) = Gitlab::settings_for(&pool_coord.state, Some("gitlab")).unwrap();
    assert_eq!(pin, Some(("host1".to_owned(), "linux/amd64".to_owned())));
    let mut pool_pollers = Box::new(NamedPollers::default());
    pool_pollers.step(&mut pool_coord, 1_000);
    pool_pollers.finish();

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 2);

    // Duplicate GitLab forge names across pool hosts are rejected by Pool::new.
    assert!(Pool::new(
        vec![
            PoolHost {
                name: "a".into(),
                context: "local".into(),
                container: "wrq".into(),
                platform: "linux/amd64".into(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(host.clone()),
                volumes: std::collections::BTreeSet::new(),
                available: true,
            },
            PoolHost {
                name: "b".into(),
                context: "local".into(),
                container: "wrq".into(),
                platform: "linux/amd64".into(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(host),
                volumes: std::collections::BTreeSet::new(),
                available: true,
            },
        ],
        0,
    )
    .is_err());
}
