//! Unit and integration tests for GitHub Actions JIT runner registration, launch, outcome
//! reading, and coordinator polling.
#![expect(clippy::unwrap_used, reason = "fixture failures carry their call site")]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::net::UnixListener,
    path::Path,
    thread,
};

use wrq_core::{GithubScope, HostConfig, JobId, Pool, PoolAccept, PoolHost};
use wrq_runner::{MockEngine, Outcome, Phase, RunRequest, Runner, RunnerConfig};

use crate::{
    forge_adapter::{ForgeAdapter, ForgeLifecycle, ForgePolling, Forgejo, WaitingJob},
    forgejo_ci::NamedPollers,
    github::{api as github_api, Github},
    github_launch::{
        self, apply_conclusion, resolve_docker_socket_with, scope_prefix, GithubCiRequest,
    },
    ForgeSource, Manager, SqliteStore,
};

fn write_token(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("gh-token");
    fs::write(&path, "ghp_test_token_123\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

fn github_host_toml(api_url: &str, token: &Path) -> String {
    format!(
        r#"
[cpus]
general = [0, 1, 2, 3]
tla = [4, 5]

[memory]
total = "32GiB"
reserve = "2GiB"

[forges.github]
kind = "github"
api_url = "{api_url}"
repositories = ["martynovs/wrq"]
token_file = "{}"
job_label = "wrq-ci"
image = "ghcr.io/actions/actions-runner:latest"
cpu_values = [1, 2, 4]
memory_values_gib = [2, 4, 8]
default_cpus = 4
default_memory_gib = 8
poll_interval = '2s'
accept_actors = ["martynovs"]
accept_branches = ["main"]
valid_volumes = ["cargo-registry", "sccache"]
"#,
        token.display(),
    )
}

fn serve_http_sequence(
    listener: TcpListener,
    responses: Vec<(&'static str, String)>,
) -> thread::JoinHandle<Vec<(String, String)>> {
    thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, body) in responses {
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
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            seen.push((
                req_line.trim_end().to_owned(),
                String::from_utf8_lossy(&req_body).into_owned(),
            ));
        }
        seen
    })
}

// r[verify ci.github-jit]
// r[verify ci.github-bootstrap]
// r[verify ci.github-cleanup]
#[test]
fn github_api_jitconfig_job_status_and_delete_runner() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = serve_http_sequence(
        listener,
        vec![
            (
                "201 Created",
                r#"{"runner":{"id":77,"name":"wrq-gh-1"},"encoded_jit_config":"c2VjcmV0"}"#
                    .to_owned(),
            ),
            (
                "201 Created",
                r#"{"runner":{"id":77,"name":"wrq-gh-1"},"encoded_jit_config":""}"#.to_owned(),
            ),
            ("201 Created", "not-json".to_owned()),
            ("500 Internal Server Error", "boom".to_owned()),
            (
                "200 OK",
                r#"{"id":9001,"status":"completed","conclusion":"success","runner_id":77,"runner_name":"wrq-gh-1"}"#
                    .to_owned(),
            ),
            ("200 OK", "not-json".to_owned()),
            ("404 Not Found", "missing".to_owned()),
            ("204 No Content", String::new()),
            ("422 Unprocessable Entity", "busy".to_owned()),
            ("500 Internal Server Error", "err".to_owned()),
        ],
    );

    let labels = vec!["wrq-ci".to_owned(), "cpu-4".to_owned()];
    let jit = github_api::generate_jitconfig(
        &base,
        "tok",
        "/repos/martynovs/wrq",
        "wrq-gh-1",
        7,
        &labels,
    )
    .unwrap();
    assert_eq!(jit.runner_id, 77);
    assert_eq!(jit.runner_name, "wrq-gh-1");
    assert_eq!(jit.encoded_jit_config, "c2VjcmV0");
    assert!(format!("{jit:?}").contains("<redacted>"));
    assert!(!format!("{jit:?}").contains("c2VjcmV0"));

    // Empty encoded_jit_config, bad JSON, HTTP 500.
    for _ in 0..3 {
        assert!(github_api::generate_jitconfig(
            &base,
            "tok",
            "/repos/martynovs/wrq",
            "wrq-gh-1",
            1,
            &labels,
        )
        .is_err());
    }

    let status = github_api::get_job(&base, "tok", "martynovs/wrq", 9001).unwrap();
    assert_eq!(status.id, 9001);
    assert_eq!(status.status, "completed");
    assert_eq!(status.conclusion.as_deref(), Some("success"));
    assert_eq!(status.runner_id, Some(77));
    assert_eq!(status.runner_name.as_deref(), Some("wrq-gh-1"));
    assert!(github_api::get_job(&base, "tok", "martynovs/wrq", 9002).is_err());
    assert!(github_api::get_job(&base, "tok", "martynovs/wrq", 9002).is_err());

    assert!(github_api::delete_runner(&base, "tok", "/repos/martynovs/wrq", 77).unwrap());
    assert!(!github_api::delete_runner(&base, "tok", "/repos/martynovs/wrq", 77).unwrap());
    assert!(github_api::delete_runner(&base, "tok", "/repos/martynovs/wrq", 77).is_err());

    // Transport failure against a closed port.
    let dead = "http://127.0.0.1:1";
    assert!(github_api::generate_jitconfig(dead, "tok", "/repos/a/b", "r", 1, &labels).is_err());
    assert!(github_api::get_job(dead, "tok", "a/b", 1).is_err());
    assert!(github_api::delete_runner(dead, "tok", "/repos/a/b", 1).is_err());

    let seen = server.join().unwrap();
    assert!(seen[0]
        .0
        .starts_with("POST /repos/martynovs/wrq/actions/runners/generate-jitconfig "));
    assert!(
        seen[0].1.contains("\"runner_group_id\":7"),
        "expected runner_group_id in POST body: {}",
        seen[0].1
    );
    assert!(seen[7]
        .0
        .starts_with("DELETE /repos/martynovs/wrq/actions/runners/77 "));
}

// r[verify ci.github-jit]
// r[verify ci.github-bootstrap]
// r[verify ci.github-result]
#[test]
fn github_config_fields_request_rendering_and_conclusions() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let toml = github_host_toml("https://api.github.com", &token);
    let host = HostConfig::parse(&toml).unwrap();
    let (name, cfg) = host.github_forges().next().unwrap();
    assert_eq!(name, "github");
    assert_eq!(cfg.poll_interval_secs, 2);
    assert_eq!(cfg.accept_actors, vec!["martynovs"]);
    assert_eq!(cfg.accept_branches, vec!["main"]);

    // Zero poll_interval_secs and relative ca_file are rejected; runner_group_id and freeze_cap_secs work.
    let bad = toml.replace("poll_interval = '2s'", "poll_interval = '0s'");
    assert!(HostConfig::parse(&bad).is_err());
    assert!(HostConfig::parse(&format!("{toml}ca_file = \"relative/ca.crt\"\n")).is_err());
    let custom =
        HostConfig::parse(&format!("{toml}runner_group_id = 7\nfreeze_cap = '240s'\n")).unwrap();
    assert_eq!(custom.ci_freeze_cap_secs_for(Some("github")), 240);
    assert_eq!(custom.ci_freeze_cap_secs(), 240);
    assert_eq!(
        custom.forges["github"]
            .as_github()
            .unwrap()
            .runner_group_id
            .get(),
        7
    );

    // Socket resolution precedence.
    let host_var = concat!("DOCKER", "_HOST");
    assert_eq!(
        resolve_docker_socket_with(|k| (k == "WRQ_CONTAINER_SOCKET").then(|| "/tmp/a.sock".into()))
            .unwrap(),
        Path::new("/tmp/a.sock")
    );
    assert_eq!(
        resolve_docker_socket_with(|k| (k == host_var).then(|| "unix:///tmp/b.sock".into()))
            .unwrap(),
        Path::new("/tmp/b.sock")
    );
    let runtime = dir.path().join("rt");
    let podman_dir = runtime.join("podman");
    fs::create_dir_all(&podman_dir).unwrap();
    let rt_sock = podman_dir.join(concat!("podman", ".sock"));
    fs::write(&rt_sock, b"").unwrap();
    let rt_str = runtime.to_string_lossy().into_owned();
    let _ = resolve_docker_socket_with(|k| (k == "XDG_RUNTIME_DIR").then(|| rt_str.clone()));

    // Organization & repo scope prefixes.
    assert_eq!(
        scope_prefix(&GithubScope::Organization("acme".into()), "acme/repo"),
        "/orgs/acme"
    );
    assert_eq!(
        scope_prefix(
            &GithubScope::Repositories(vec!["acme/repo".into()]),
            "acme/repo"
        ),
        "/repos/acme/repo"
    );

    // Effective accept synthesis.
    assert!(Github::effective_accept(cfg, None).is_some());
    let explicit = PoolAccept {
        events: Some(vec!["push".into()]),
        ..PoolAccept::default()
    };
    assert_eq!(
        Github::effective_accept(cfg, Some(explicit.clone())),
        Some(explicit)
    );

    // Request compose + $$ escaping + :ro filter mount + job file + demand.
    let mut cfg_extra = cfg.clone();
    cfg_extra.network = Some("ci-net".into());
    cfg_extra.extra_hosts = vec!["example.invalid:127.0.0.1".into()];
    cfg_extra.ca_file = Some("/etc/ca.crt".into());
    let req = GithubCiRequest::from_waiting(
        &cfg_extra,
        "martynovs/wrq",
        42,
        10,
        vec![
            "wrq-ci".into(),
            "cpu-4".into(),
            "mem-8".into(),
            "priority-low".into(),
        ],
        4,
        8192,
    )
    .unwrap();
    assert_eq!(req.priority, 0);
    assert!(req.requires_settings_host());
    let compose = req.compose(Some(Path::new("/tmp/filter")));
    assert!(compose.contains(concat!(
        "DOCKER",
        "_HOST: unix:///run/wrq-ci/",
        "docker",
        ".sock"
    )));
    assert!(compose.contains("/tmp/filter:/run/wrq-ci:ro"));
    assert!(compose.contains("$$cfg"));
    assert!(compose.contains("NODE_EXTRA_CA_CERTS: /etc/home-lan-ca/ca.crt"));
    assert!(compose.contains("ci-net"));
    assert!(!compose.contains("ghp_test_token_123"));
    let jf = req.named_job_file("gate");
    assert!(jf.contains("[jobs.gate]"));
    let demand = req.job_request(JobId::new(&GithubCiRequest::wrq_id(42)));
    assert_eq!(demand.cpus, Some(4));
    assert_eq!(demand.memory_mib, Some(8192));

    // Deserializing an older persisted GithubCiRequest without runner_group_id defaults to 1.
    let mut legacy_json = serde_json::to_value(&req).unwrap();
    legacy_json
        .as_object_mut()
        .unwrap()
        .remove("runner_group_id");
    let decoded: GithubCiRequest = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(decoded.runner_group_id, 1);

    // Conclusion mapping verifies runner_name before applying GitHub's conclusion.
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.outcome = Some(Outcome::Failed(2));
    assert!(!apply_conclusion(
        &mut attempt,
        &github_api::GithubJobStatus {
            id: 42,
            status: "completed".into(),
            conclusion: Some("success".into()),
            runner_id: Some(99),
            runner_name: Some("other-runner".into()),
        },
        "wrq-job-1",
    ));
    assert_eq!(attempt.outcome, Some(Outcome::Failed(2)));

    for (status, conclusion, expected_done, expected_outcome) in [
        ("in_progress", None, false, Some(Outcome::Failed(2))),
        ("completed", None, false, Some(Outcome::Failed(2))),
        (
            "completed",
            Some("unknown"),
            false,
            Some(Outcome::Failed(2)),
        ),
        ("completed", Some("success"), true, Some(Outcome::Passed)),
        ("completed", Some("skipped"), true, Some(Outcome::Passed)),
        (
            "completed",
            Some("cancelled"),
            true,
            Some(Outcome::Cancelled),
        ),
        ("completed", Some("failure"), true, Some(Outcome::Failed(1))),
        (
            "completed",
            Some("timed_out"),
            true,
            Some(Outcome::Failed(1)),
        ),
    ] {
        let done = apply_conclusion(
            &mut attempt,
            &github_api::GithubJobStatus {
                id: 42,
                status: status.into(),
                conclusion: conclusion.map(str::to_owned),
                runner_id: Some(88),
                runner_name: Some("wrq-job-1".into()),
            },
            "wrq-job-1",
        );
        assert_eq!(done, expected_done);
        assert_eq!(attempt.outcome, expected_outcome);
    }
}

// r[verify ci.github-jit]
// r[verify ci.github-result]
// r[verify ci.github-cleanup]
// r[verify ci.routing-label]
// r[verify ci.private-launch]
#[test]
fn github_start_launches_jit_runner_and_reads_conclusion_with_retry_and_cleanup() {
    let _fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let engine_sock = dir.path().join("engine.sock");
    let engine_listener = UnixListener::bind(&engine_sock).unwrap();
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
    std::env::set_var("WRQ_CONTAINER_SOCKET", &engine_sock);

    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}", api_listener.local_addr().unwrap());

    let toml = github_host_toml(&api_url, &token);
    let host = HostConfig::parse(&toml).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open(store, dir.path().to_path_buf(), host, 30_000).unwrap();

    // Verify ForgeAdapter settings_for + provision preserves ForgeSource metadata.
    let (settings, pin) = Github::settings_for(&coordinator.state, Some("github")).unwrap();
    assert!(pin.is_none());
    let waiting = WaitingJob {
        handle: "555".into(),
        labels: vec!["wrq-ci".into(), "cpu-4".into(), "mem-8".into()],
        repo_id: 1,
        run_id: 99,
        name: "gate".into(),
        head_sha: Some("a".repeat(40)),
        metadata: Some(ForgeSource {
            forge: "github".into(),
            forge_name: None,
            repo_id: 1,
            run_id: 99,
            project: "martynovs/wrq".into(),
            commit: Some("a".repeat(40)),
            run: Some(7),
            r#ref: Some("main".into()),
            branch: Some("main".into()),
            branch_checked: true,
            run_url: Some("https://github.com/martynovs/wrq/actions/runs/99".into()),
            title: Some("Main gate".into()),
            workflow_id: None,
            actor: Some("martynovs".into()),
            event: Some("push".into()),
            resolved_repository: true,
        }),
    };
    let provisioned = Github::provision(&settings, "martynovs/wrq", &waiting)
        .unwrap()
        .unwrap();
    assert_eq!(provisioned.metadata.actor.as_deref(), Some("martynovs"));
    assert_eq!(provisioned.metadata.branch.as_deref(), Some("main"));
    let mut skipped = waiting.clone();
    skipped.labels = vec!["ubuntu-latest".into()];
    assert!(Github::provision(&settings, "martynovs/wrq", &skipped)
        .unwrap()
        .is_none());
    // Fallback metadata + default name when WaitingJob has no pre-captured metadata or name.
    let mut bare = waiting.clone();
    bare.metadata = None;
    bare.name.clear();
    let bare_prov = Github::provision(&settings, "martynovs/wrq", &bare)
        .unwrap()
        .unwrap();
    assert_eq!(bare_prov.name, "ci");
    assert_eq!(bare_prov.metadata.forge, "github");

    coordinator
        .apply_named_ci_poll::<Github>(
            Some("github"),
            &[("martynovs/wrq".to_owned(), waiting)],
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let job_id = coordinator.state.jobs.keys().next().unwrap().clone();
    let job = coordinator.state.jobs.get(&job_id).unwrap().clone();
    assert!(job.is_ci());
    assert_eq!(job.ci_kind_label(), "GitHub CI job");
    assert!(job.public().github_ci.is_none());
    assert!(job.figures_key().is_some());
    assert_eq!(job.waiting_figures_key(), job.figures_key());
    let expected_runner = format!("wrq-{}", job.id);

    // Exercise GitHub-specific wording in http_views (load_freeze_note) and pool_contact (loss_message).
    let mut frozen_job = job.clone();
    let mut frozen_status = crate::AttemptStatus::from(&crate::pool_service_tests::ended_attempt());
    frozen_status.overload_freeze = Some(wrq_runner::FreezeTime::default());
    frozen_job.attempt = Some(frozen_status);
    let view = crate::http_views::job(&coordinator.state, &frozen_job, "local", true).unwrap();
    let note = view["note"].as_str().unwrap_or_default();
    assert!(note.contains("GitHub's timeout keeps running"), "{note}");
    let lost = crate::pool_contact::loss_message(
        &job,
        "box-a",
        wrq_core::JobAction::EndExpiredPlacement,
        None,
        1,
    );
    assert!(
        lost.contains("GitHub Actions job may still be running"),
        "{lost}"
    );

    let server = serve_http_sequence(
        api_listener,
        vec![
            // 1. generate-jitconfig succeeds
            (
                "201 Created",
                format!(
                    r#"{{"runner":{{"id":88,"name":"{expected_runner}"}},"encoded_jit_config":"aml0"}}"#
                ),
            ),
            // 2. First get_job returns in_progress (triggers retry)
            (
                "200 OK",
                format!(
                    r#"{{"id":555,"status":"in_progress","conclusion":null,"runner_id":88,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            // 3. Second get_job returns completed/success
            (
                "200 OK",
                format!(
                    r#"{{"id":555,"status":"completed","conclusion":"success","runner_id":88,"runner_name":"{expected_runner}"}}"#
                ),
            ),
            // 4. Unclaimed retry sequence (3x queued) + delete_runner
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"queued","conclusion":null,"runner_id":null,"runner_name":null}"#
                    .to_owned(),
            ),
            ("204 No Content", String::new()),
            // 5. generate-jitconfig fails (HTTP 500)
            ("500 Internal Server Error", "boom".to_owned()),
            // 6. generate-jitconfig succeeds, then container start fails -> delete_runner cleanup
            (
                "201 Created",
                format!(
                    r#"{{"runner":{{"id":89,"name":"{expected_runner}"}},"encoded_jit_config":"aml0"}}"#
                ),
            ),
            ("204 No Content", String::new()),
        ],
    );

    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let admitted = coordinator.state.ledger.admit_next().unwrap();
    let declared = wrq_core::JobFile::parse(&job.job_file)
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
    let attempt = Forgejo
        .start(&runner, &job, make_req(), &admitted, None)
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    runner.stop_container_api_proxy(&job.id);

    // Non-ended attempt returns unchanged without calling API.
    let mut running = crate::pool_service_tests::ended_attempt();
    running.phase = Phase::Running;
    running.cleaned = false;
    assert_eq!(
        Forgejo
            .read_outcome(&coordinator.state, &job, running)
            .join()
            .unwrap()
            .unwrap()
            .phase,
        Phase::Running
    );

    // Ended attempt retries in_progress -> completed/success.
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.phase = Phase::Ended;
    ended.cleaned = true;
    ended.outcome = Some(Outcome::Failed(1));
    let final_attempt = Forgejo
        .read_outcome(&coordinator.state, &job, ended)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(final_attempt.outcome, Some(Outcome::Passed));

    // Unclaimed attempt cleans up persisted runner ID and turns exit-0 Passed into Error.
    fs::write(job.tree.join("github-jit-runner-id"), "88").unwrap();
    let mut unclaimed = crate::pool_service_tests::ended_attempt();
    unclaimed.phase = Phase::Ended;
    unclaimed.cleaned = true;
    unclaimed.outcome = Some(Outcome::Passed);
    let unclaimed_res = github_launch::read_outcome(&job, unclaimed)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(unclaimed_res.outcome, Some(Outcome::Error(_))));
    assert!(!job.tree.join("github-jit-runner-id").exists());

    // JIT generation failure cleans up proxy and returns Err.
    assert!(github_launch::start(&runner, &job, make_req(), &admitted, None).is_err());

    // Post-JIT start failure (missing tree) deletes the JIT runner and stops proxy.
    let mut bad_tree_job = job.clone();
    bad_tree_job.tree = dir.path().join("no-such-tree");
    assert!(github_launch::start(&runner, &bad_tree_job, make_req(), &admitted, None).is_err());

    // Invalid CPU limit fails set_github_ci_policy and stops proxy cleanly.
    let mut bad_cpu_job = job.clone();
    bad_cpu_job.github_ci.as_mut().unwrap().cpus = 0;
    assert!(github_launch::start(&runner, &bad_cpu_job, make_req(), &admitted, None).is_err());

    // Missing token turns exit-0 Passed into Error.
    fs::remove_file(&token).unwrap();
    let mut no_tok = crate::pool_service_tests::ended_attempt();
    no_tok.phase = Phase::Ended;
    no_tok.cleaned = true;
    no_tok.outcome = Some(Outcome::Passed);
    let no_tok_res = github_launch::read_outcome(&job, no_tok)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(no_tok_res.outcome, Some(Outcome::Error(_))));

    // Missing github_ci returns unchanged.
    let mut plain_job = job.clone();
    plain_job.github_ci = None;
    let mut plain_ended = crate::pool_service_tests::ended_attempt();
    plain_ended.phase = Phase::Ended;
    plain_ended.cleaned = true;
    plain_ended.outcome = Some(Outcome::Passed);
    assert_eq!(
        github_launch::read_outcome(&plain_job, plain_ended)
            .join()
            .unwrap()
            .unwrap()
            .outcome,
        Some(Outcome::Passed)
    );

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 10);
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

// r[verify ci.named-pollers]
#[test]
fn named_pollers_and_pool_mode_step_configured_github_forges() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}", api_listener.local_addr().unwrap());
    let server = serve_http_sequence(
        api_listener,
        vec![
            // Single-host poll: in_progress run with one queued job, then empty queued runs.
            (
                "200 OK",
                r#"{"workflow_runs":[{"id":50,"status":"in_progress","run_attempt":1,"repository":{"id":1,"full_name":"martynovs/wrq"},"head_repository":{"id":1,"full_name":"martynovs/wrq","fork":false},"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","head_branch":"main","actor":{"login":"martynovs"},"event":"push","run_number":3,"display_title":"Main gate","html_url":"https://github.com/martynovs/wrq/actions/runs/50"}]}"#
                    .to_owned(),
            ),
            (
                "200 OK",
                r#"{"jobs":[{"id":501,"run_id":50,"status":"queued","name":"gate","labels":["wrq-ci","cpu-4","mem-8"],"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#
                    .to_owned(),
            ),
            ("200 OK", r#"{"workflow_runs":[]}"#.to_owned()),
            // Pool poll: empty in_progress and empty queued runs.
            ("200 OK", r#"{"workflow_runs":[]}"#.to_owned()),
            ("200 OK", r#"{"workflow_runs":[]}"#.to_owned()),
        ],
    );

    // 1. Single-host mode.
    let toml = github_host_toml(&api_url, &token);
    let host = HostConfig::parse(&toml).unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator =
        Manager::open(store, dir.path().to_path_buf(), host.clone(), 30_000).unwrap();

    let mut pollers = Box::new(NamedPollers::default());
    pollers.step(&mut coordinator, 1_000);
    let start = std::time::Instant::now();
    while coordinator.state.jobs.is_empty() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // Harvest the completed poll (complete = false, INCOMPLETE_POLL = None) without starting another.
        pollers.step(&mut coordinator, 1_001);
        std::thread::yield_now();
    }
    assert_eq!(coordinator.state.jobs.len(), 1);
    pollers.finish();

    // 2. Pool mode: host_config_for and configured_github_names find the pool host.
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
    let (_settings, pin) = Github::settings_for(&pool_coord.state, Some("github")).unwrap();
    assert_eq!(pin, Some(("host1".to_owned(), "linux/amd64".to_owned())));
    let mut pool_pollers = Box::new(NamedPollers::default());
    pool_pollers.step(&mut pool_coord, 1_000);
    pool_pollers.finish();

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 5);

    // Duplicate GitHub forge names across pool hosts are rejected by Pool::new.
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
