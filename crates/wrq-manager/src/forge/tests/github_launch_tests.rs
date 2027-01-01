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
    forge::bootstrap,
    forge_adapter::{ForgeAdapter, ForgeLifecycle, ForgePolling, Forgejo, WaitingJob},
    forgejo_ci::NamedPollers,
    github::{api as github_api, Github},
    github_launch::{
        self, apply_conclusion, resolve_docker_socket_with, scope_prefix, GithubCiRequest,
    },
    ForgeSource, Manager, SqliteStore,
};

pub(super) fn write_token(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("gh-token");
    fs::write(&path, "ghp_test_token_123\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    path
}

pub(super) fn github_host_toml(api_url: &str, token: &Path) -> String {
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

pub(super) fn serve_http_sequence(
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
                r#"{"runner":{"id":78,"name":"wrq-gh-1"},"encoded_jit_config":""}"#.to_owned(),
            ),
            ("204 No Content", String::new()),
            (
                "201 Created",
                r#"{"runner":{"id":79,"name":"another"},"encoded_jit_config":"YWJj"}"#.to_owned(),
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

    // Empty configuration, wrong identity, bad JSON, HTTP 500.
    for _ in 0..4 {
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
    assert!(seen[2]
        .0
        .starts_with("DELETE /repos/martynovs/wrq/actions/runners/78 "));
    assert!(seen[9]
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
        crate::forgejo_job::CiProfile {
            cpus: 4,
            memory_mib: 8192,
        },
        crate::github::RunnerImage::Ordinary(&cfg_extra.image),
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
    let fields = legacy_json.as_object_mut().unwrap();
    fields.remove("runner_group_id");
    fields.remove("reuse_registration");
    let decoded: GithubCiRequest = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(decoded.runner_group_id, 1);
    assert!(!decoded.reuse_registration);
    assert!(decoded.compose(None).contains("--jitconfig"));

    // Conclusion mapping verifies runner_name before applying GitHub's conclusion.
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.outcome = Some(Outcome::Failed(2));
    assert!(!apply_conclusion(
        &mut attempt,
        &github_api::GithubJobStatus {
            id: 42,
            status: "completed".into(),
            conclusion: Some("success".into()),
            runner_id: Some(88),
            runner_name: Some("other-runner".into()),
        },
        42,
        88,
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
            42,
            88,
            "wrq-job-1",
        );
        assert_eq!(done, expected_done);
        assert_eq!(attempt.outcome, expected_outcome);
    }
}

include!("github_launch_tests/jit_lifecycle.rs");

fn queue_kvm(manager: &mut Manager<SqliteStore>) {
    let mut jobs = crate::forge::forgejo_ci_tests::waiting(&["502"]);
    jobs[0].0 = "martynovs/wrq".into();
    jobs[0].1.labels = vec!["wrq-ci-kvm".into(), "cpu-4".into()];
    assert!(manager
        .apply_named_ci_poll::<Github>(
            Some("github"),
            &jobs,
            false,
            wrq_core::UnixMillis::from_millis(1_001),
            std::time::Duration::from_secs(60),
        )
        .unwrap()
        .is_none());
}

#[test]
fn github_reload_withdraws_only_revoked_kvm_requests_and_allows_a_fresh_poll() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let toml = github_host_toml("https://api.github.com", &token);
    let enabled = format!("{toml}kvm_image = 'fixture/kvm:1'\n");
    let path = dir.path().join("host.toml");
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut manager = Manager::open(
        store,
        dir.path().into(),
        HostConfig::parse(&enabled).unwrap(),
        30_000,
    )
    .unwrap();
    manager.config_path = Some(path.clone());
    queue_kvm(&mut manager);
    let ids = manager.state.waiting_ids();
    assert_eq!(ids.len(), 1);
    fs::write(&path, &enabled).unwrap();
    manager.reload_config().unwrap();
    assert_eq!(manager.state.waiting_ids(), ids);
    for changed in [
        enabled.replace(
            "accept_actors = [\"martynovs\"]",
            "accept_actors = [\"other\"]",
        ),
        enabled.replace("cpu_values = [1, 2, 4]", "cpu_values = [1, 2]"),
        format!("{enabled}reuse_registration = true\n"),
    ] {
        fs::write(&path, changed).unwrap();
        manager.reload_config().unwrap();
        assert!(manager.state.waiting_ids().is_empty());
        fs::write(&path, &enabled).unwrap();
        manager.reload_config().unwrap();
        queue_kvm(&mut manager);
    }
    fs::write(&path, toml).unwrap();
    manager.reload_config().unwrap();
    assert!(manager.state.waiting_ids().is_empty());
    assert_eq!(
        manager.state.jobs[&ids[0].to_string()].outcome,
        Some(Outcome::Cancelled)
    );
    fs::write(&path, enabled).unwrap();
    manager.reload_config().unwrap();
    queue_kvm(&mut manager);
    assert_eq!(manager.state.waiting_ids(), ids);
}

#[test]
fn github_kvm_rejects_a_capped_grant_before_registration() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let toml = github_host_toml(
        "https://api.github.com",
        &dir.path().join("unreadable-token"),
    );
    let config = HostConfig::parse(&format!(
        "{toml}kvm_image = 'fixture/kvm:1'\n[container]\nmemory_cap = '4GiB'\n"
    ))
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut manager = Manager::open(store, dir.path().into(), config, 30_000).unwrap();
    queue_kvm(&mut manager);
    let grant = manager.state.ledger.admit_next().unwrap();
    let mut job = manager.state.jobs[&grant.id.to_string()].clone();
    job.record_admission(&grant, None, None);
    let error = github_launch::prepare(&mut job).unwrap_err();
    assert_eq!(
        error.to_string(),
        "KVM requires 8192 MiB but the host granted 4096 MiB"
    );
    assert!(!bootstrap::path(&job).exists());
}

// r[verify ci.github-kvm]
#[test]
fn github_kvm_uses_only_the_settings_host_and_rechecks_it_on_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let toml = github_host_toml("https://api.github.com", &write_token(dir.path()));
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"; 2]);
    for name in ["0", "1"] {
        let config = if name == "1" {
            HostConfig::parse(&format!("{toml}kvm_image = 'fixture/kvm:1'\n")).unwrap()
        } else {
            HostConfig::parse(toml.split_once("[forges.github]").unwrap().0).unwrap()
        };
        pool.hosts.get_mut(name).unwrap().ledger.reload(config);
    }
    let open = |pool| {
        let store = SqliteStore::open(&dir.path().join("pool.sqlite")).unwrap();
        Manager::open_pool(store, dir.path().into(), pool, 30_000).unwrap()
    };
    let mut manager = open(pool.clone());
    queue_kvm(&mut manager);
    let queued = &manager.state.pool.as_ref().unwrap().waiting_jobs()[0];
    assert_eq!(queued.pinned.as_deref(), Some("1"));
    let job = &manager.state.jobs[&queued.request.id.to_string()];
    let mut start = crate::runner_transport::RunnerRequest::new("runner-start", &job.attempt_id());
    crate::pool_service::bind_expected_host(&mut start, job);
    assert_eq!(start.expected_host.as_deref(), Some("1"));
    start.job = Some(job.clone());
    let other = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    for host in [Some("1".into()), None] {
        start.expected_host = host;
        let reply = crate::runner_service_tests::respond_to(dir.path(), &other, &start);
        assert!(reply.error.unwrap().contains("runner host mismatch"));
    }
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let keys = &file.job(&job.name).unwrap().volumes;
    assert_eq!(
        queued.volumes,
        keys.iter()
            .map(|key| crate::pool_config::volume_id(&job.source, key))
            .collect()
    );
    drop(manager);
    assert_eq!(open(pool.clone()).state.waiting_ids().len(), 1);
    let mut restricted = pool.clone();
    restricted.hosts.get_mut("1").unwrap().accept = Some(PoolAccept {
        actors: Some(vec!["other".into()]),
        ..Default::default()
    });
    assert!(open(restricted).state.waiting_ids().is_empty());
    let mut manager = open(pool.clone());
    queue_kvm(&mut manager);
    drop(manager);
    pool.hosts
        .get_mut("1")
        .unwrap()
        .ledger
        .reload(HostConfig::parse(&toml).unwrap());
    assert!(open(pool).state.waiting_ids().is_empty());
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
