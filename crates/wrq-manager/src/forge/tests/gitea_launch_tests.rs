use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    thread,
};

use wrq_core::{HostConfig, JobFile, JobId, Pool, PoolHost};
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

use crate::{
    forge::{bootstrap, registration},
    forge_adapter::{ForgeAdapter, ForgeLifecycle, ForgePolling, Forgejo, WaitingJob},
    forgejo_ci::NamedPollers,
    gitea::{
        launch::{self as gitea_launch, apply_status, GiteaCiRequest},
        Gitea,
    },
    runner_transport::RunnerRequest,
    Manager, SqliteStore, Store,
};

struct EnvGuard(&'static str);
impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(self.0);
    }
}

fn write_token(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("gitea-token");
    fs::write(&path, "gitea-admin-token\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn gitea_host_toml(api_url: &str, token_file: &Path) -> String {
    format!(
        "[cpus]\ngeneral = [0, 1, 2, 3]\ntla = [4, 5, 6, 7]\n\
         [memory]\ntotal = '16GiB'\nreserve = '2GiB'\n\
         [forges.gitea]\n\
         kind = 'gitea'\n\
         api_url = '{api_url}'\n\
         token_file = '{}'\n\
         job_label = 'wrq-ci'\n\
         image = 'gitea/act_runner:latest'\n\
         job_image = 'wrq-job:current'\n\
         cpu_values = [1, 2, 4]\n\
         memory_values_gib = [2, 4, 8]\n\
         default_cpus = 2\n\
         default_memory_gib = 4\n\
         ci_cap = '10m'\n\
         grace = '1m'\n\
         freeze_cap = '65s'\n\
         poll_interval = '2s'\n\
         network = 'gitea-net'\n\
         extra_hosts = ['gitea.local:10.0.0.5']\n\
         ca_file = '/etc/ssl/gitea-ca.crt'\n",
        token_file.display()
    )
}

fn serve_http_sequence(
    listener: TcpListener,
    replies: Vec<(&'static str, String)>,
) -> thread::JoinHandle<Vec<String>> {
    thread::spawn(move || {
        let mut seen = Vec::new();
        let mut runner_name = String::new();
        for (status, body) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            let mut len = 0_usize;
            let mut authorized = false;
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
                    if n.eq_ignore_ascii_case("authorization") {
                        assert_eq!(v.trim(), "token gitea-admin-token");
                        authorized = true;
                    }
                }
            }
            assert_eq!(authorized, !req_line.contains("RunnerService/Register"));
            let mut req_body = vec![0_u8; len];
            if len > 0 {
                reader.read_exact(&mut req_body).unwrap();
            }
            if req_line.contains("RunnerService/Register") {
                let request: serde_json::Value = serde_json::from_slice(&req_body).unwrap();
                request["name"]
                    .as_str()
                    .unwrap()
                    .clone_into(&mut runner_name);
                assert!(!runner_name.is_empty());
            }
            let body = body.replace("$runner_name", &runner_name);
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

// r[verify ci.attempt-failure]
#[test]
fn gitea_ci_request_and_status_mapping() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let host = HostConfig::parse(&gitea_host_toml("https://gitea.example/api/v1", &token)).unwrap();
    let cfg = host.forges["gitea"].as_gitea().unwrap();

    let opt_imgs = RunnerConfig::optional_image_references(&host);
    assert!(opt_imgs.iter().any(|img| img == "gitea/act_runner:latest"));
    assert!(opt_imgs.iter().any(|img| img == "wrq-job:current"));

    let mut req = GiteaCiRequest::from_waiting(
        cfg,
        "org/repo",
        100,
        20,
        vec!["wrq-ci".into(), "priority-low".into()],
        2,
        4096,
    );
    assert_eq!(req.priority, 0);
    assert!(req.requires_settings_host());
    req.config.ca_file = None;
    assert!(!req.requires_settings_host());
    assert!(req.compose().contains("gitea/act_runner:latest"));
    let job_file = req.named_job_file("gate");
    assert!(JobFile::parse(&job_file).unwrap().job("gate").is_ok());
    let demand = req.job_request(JobId::new(&GiteaCiRequest::wrq_id(100)));
    assert_eq!(demand.cpus, Some(2));
    assert_eq!(demand.memory_mib, Some(4096));

    // Status mapping + OOM/Timeout preservation.
    let mut attempt = crate::pool_service_tests::ended_attempt();
    assert!(!apply_status(&mut attempt, "running"));
    assert!(apply_status(&mut attempt, "success"));
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert!(apply_status(&mut attempt, "skipped"));
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert!(apply_status(&mut attempt, "cancelled"));
    assert_eq!(attempt.outcome, Some(Outcome::Cancelled));
    attempt.outcome = Some(Outcome::Failed(42));
    assert!(apply_status(&mut attempt, "failure"));
    assert_eq!(attempt.outcome, Some(Outcome::Failed(42)));
    attempt.outcome = Some(Outcome::Passed);
    assert!(apply_status(&mut attempt, "failure"));
    assert_eq!(attempt.outcome, Some(Outcome::Failed(1)));
    attempt.outcome = Some(Outcome::Oom);
    assert!(apply_status(&mut attempt, "failure"));
    assert_eq!(attempt.outcome, Some(Outcome::Oom));
    attempt.outcome = Some(Outcome::Timeout);
    assert!(apply_status(&mut attempt, "failure"));
    assert_eq!(attempt.outcome, Some(Outcome::Timeout));
}

// r[verify ci.gitea-result]
// r[verify ci.private-launch]
#[test]
fn gitea_launch_start_read_outcome_and_views_end_to_end() {
    let engine = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let image = dir.path().join("image");
    fs::create_dir_all(image.join("bin")).unwrap();
    let executable = image.join("bin/gitea-runner");
    fs::write(
        &executable,
        r#"#!/bin/sh
set -eu
test "$3" = daemon
test "$4" = --once
grep -q '"token":"one-job-token"' .runner
grep -q '"ephemeral":false' .runner
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    engine.image("gitea/act_runner:latest", &fs::canonicalize(image).unwrap());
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
    let api_url = format!("http://{}/api/v1", api_listener.local_addr().unwrap());
    let host = HostConfig::parse(&gitea_host_toml(&api_url, &token)).unwrap();
    let db_path = dir.path().join("state.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coordinator =
        Manager::open(store, dir.path().to_path_buf(), host.clone(), 30_000).unwrap();

    let (settings, pin) = Gitea::settings_for(&coordinator.state, Some("gitea")).unwrap();
    assert!(pin.is_none());
    assert_eq!(
        Gitea::poll_interval(&settings),
        std::time::Duration::from_secs(2)
    );
    assert_eq!(
        Gitea::poll_credentials(&settings).unwrap(),
        "gitea-admin-token"
    );

    let waiting = WaitingJob {
        handle: "555".into(),
        labels: vec!["wrq-ci".into(), "cpu-2".into(), "mem-4".into()],
        repo_id: 42,
        run_id: 99,
        name: "gate".into(),
        head_sha: Some("a".repeat(40)),
        metadata: None,
    };
    let mut skipped = waiting.clone();
    skipped.labels = vec!["other".into()];
    assert!(Gitea::provision(&settings, "org/repo", &skipped)
        .unwrap()
        .is_none());
    let mut unnamed = waiting.clone();
    unnamed.name.clear();
    assert_eq!(
        Gitea::provision(&settings, "org/repo", &unnamed)
            .unwrap()
            .unwrap()
            .name,
        "ci"
    );
    // Uppercase and smaller-than-default sizing labels fold and clamp to defaults.
    let mut upper_small = waiting.clone();
    upper_small.labels = vec!["WRQ-CI".into(), "CPU-1".into(), "MEM-2".into()];
    let prov = Gitea::provision(&settings, "org/repo", &upper_small)
        .unwrap()
        .unwrap();
    assert_eq!(prov.demand.cpus, Some(2));
    assert_eq!(prov.demand.memory_mib, Some(4096));

    coordinator
        .apply_named_ci_poll::<Gitea>(
            Some("gitea"),
            &[("org/repo".to_owned(), waiting)],
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    let job_id = coordinator.state.jobs.keys().next().unwrap().clone();
    let job = coordinator.state.jobs.get(&job_id).unwrap().clone();
    assert!(job.is_ci());
    assert_eq!(job.ci_kind_label(), "Gitea CI job");
    assert!(job.public().gitea_ci.is_none());
    assert!(job.figures_key().is_some());
    assert_eq!(job.waiting_figures_key(), job.figures_key());

    let db = rusqlite::Connection::open(db_path).unwrap();
    let seconds: (i64, i64, i64, i64) = db
        .query_row(
            "SELECT value__gitea_ci__config__ci_cap_secs, value__gitea_ci__config__grace_secs,
                    value__gitea_ci__config__freeze_cap_secs,
                    value__gitea_ci__config__poll_interval_secs
             FROM ledger_job WHERE record_id = ?1",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(seconds, (600, 60, 65, 2));
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(saved.jobs.get(&job_id).unwrap().gitea_ci, job.gitea_ci);

    let mut start = RunnerRequest::new("runner-start", &job.id);
    start.job = Some(job);
    let wire = serde_json::to_value(&start).unwrap();
    let config = &wire["job"]["gitea_ci"]["config"];
    assert_eq!(config["ci_cap"], "10m");
    assert_eq!(config["grace"], "1m");
    assert_eq!(config["freeze_cap"], "65s");
    assert_eq!(config["poll_interval"], "2s");
    for field in [
        "ci_cap_secs",
        "grace_secs",
        "freeze_cap_secs",
        "poll_interval_secs",
    ] {
        assert!(config.get(field).is_none());
    }
    let received: RunnerRequest = serde_json::from_value(wire).unwrap();
    let job = received.job.unwrap();
    assert_eq!(job.gitea_ci, start.job.unwrap().gitea_ci);

    // Exercise Gitea wording in http_views and pool_contact.
    let mut frozen_job = job.clone();
    let mut frozen_status = crate::AttemptStatus::from(&crate::pool_service_tests::ended_attempt());
    frozen_status.overload_freeze = Some(wrq_runner::FreezeTime::default());
    frozen_job.attempt = Some(frozen_status);
    let view = crate::http_views::job(&coordinator.state, &frozen_job, "local", true).unwrap();
    let note = view["note"].as_str().unwrap_or_default();
    assert!(note.contains("Gitea's timeout keeps running"), "{note}");
    assert!(note.contains("65 s"), "{note}");
    let lost = crate::pool_contact::loss_message(
        &job,
        "box-a",
        wrq_core::JobAction::EndExpiredPlacement,
        None,
        1,
    );
    assert!(
        lost.contains("Gitea Actions job may still be running"),
        "{lost}"
    );

    let queued_page = format!(
        r#"{{"total_count":1,"jobs":[{{"id":555,"run_id":99,"name":"gate","labels":["wrq-ci","cpu-2","mem-4"],"head_sha":"{}","url":"{api_url}/repos/org/repo/actions/jobs/555"}}]}}"#,
        "a".repeat(40)
    );
    let server = serve_http_sequence(
        api_listener,
        vec![
            // 1-2. plan_launch: queued + pending pages
            ("200 OK", queued_page.clone()),
            ("200 OK", r#"{"total_count":0,"jobs":[]}"#.into()),
            // The manager rechecks the head, then exchanges the repository token.
            ("200 OK", queued_page),
            ("200 OK", r#"{"token":"gitea-reg-tok"}"#.into()),
            (
                "200 OK",
                serde_json::json!({"runner": {
                    "id": "1", "uuid": "uuid-1", "token": "one-job-token",
                    "name": "$runner_name",
                    "labels": ["wrq-ci", "cpu-2", "mem-4"],
                }})
                .to_string(),
            ),
            (
                "200 OK",
                r#"{"id":555,"run_id":99,"status":"running","runner_id":1,"runner_name":"$runner_name"}"#.into(),
            ),
            (
                "200 OK",
                r#"{"id":555,"run_id":99,"status":"completed","conclusion":"success","runner_id":1,"runner_name":"$runner_name"}"#.into(),
            ),
            // A different runner's ID fails immediately without another lookup.
            (
                "200 OK",
                r#"{"id":555,"status":"success","runner_id":99}"#.into(),
            ),
            // Even a terminal success cannot settle without a matching runner ID.
            (
                "200 OK",
                r#"{"id":555,"status":"success","runner_id":null}"#.into(),
            ),
            (
                "200 OK",
                r#"{"id":555,"status":"success","runner_id":0}"#.into(),
            ),
            ("200 OK", r#"{"id":555,"status":"success"}"#.into()),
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

    let missing = Forgejo
        .start(&runner, &job, make_req(), &admitted, None)
        .unwrap_err();
    assert!(missing.to_string().contains("missing manager-provisioned"));
    let mut execution = job.clone();
    bootstrap::prepare(&mut execution).unwrap();
    let receipt = registration::receipt(&job).unwrap();
    assert_eq!(receipt.runner_id, 1);
    let ci = execution.gitea_ci.as_mut().unwrap();
    let file = std::str::from_utf8(&ci.bootstrap.as_ref().unwrap().0).unwrap();
    assert!(!file.contains("gitea-admin-token") && !file.contains("gitea-reg-tok"));
    let registration: serde_json::Value = serde_json::from_str(file).unwrap();
    assert_eq!(registration["id"], 1);
    assert_eq!(registration["name"], receipt.name);
    assert_eq!(registration["ephemeral"], false);
    assert_eq!(registration["token"], "one-job-token");
    assert_eq!(registration["uuid"], "uuid-1");
    assert_eq!(
        registration["address"],
        api_url.strip_suffix("/api/v1").unwrap()
    );
    assert_eq!(
        registration["labels"],
        serde_json::json!([
            "wrq-ci:docker://wrq-job:current",
            "cpu-2:docker://wrq-job:current",
            "mem-4:docker://wrq-job:current",
        ])
    );
    assert!(!format!("{ci:?}").contains("one-job-token"));
    assert_eq!(
        serde_json::to_value(&execution).unwrap(),
        serde_json::to_value(&job).unwrap()
    );

    // The executing host has neither the API token nor a usable path to it.
    fs::remove_file(&token).unwrap();
    let ci = execution.gitea_ci.as_mut().unwrap();
    ci.token_file.clear();
    ci.config.token_file.clear();
    let attempt = Forgejo
        .start(&runner, &execution, make_req(), &admitted, None)
        .unwrap();
    write_token(dir.path());
    runner.stop_container_api_proxy(&job.id);
    let compose_text = fs::read_to_string(job.tree.join(&declared.compose)).unwrap();
    let compose: serde_json::Value = serde_norway::from_str(&compose_text).unwrap();
    assert_eq!(
        compose["services"]["job"]["networks"],
        serde_json::json!(["default", "gitea-net"])
    );
    assert!(
        compose_text.contains("gitea.local:10.0.0.5"),
        "{compose_text}"
    );
    assert!(
        compose_text.contains("/etc/ssl/gitea-ca.crt"),
        "{compose_text}"
    );
    assert!(compose_text.contains("SSL_CERT_DIR"), "{compose_text}");
    assert_eq!(
        compose["services"]["job"]["command"],
        serde_json::json!([
            "gitea-runner",
            "--config",
            "wrq-gitea.yaml",
            "daemon",
            "--once"
        ])
    );
    assert!(!compose_text.contains("register"));
    for secret in ["gitea-admin-token", "gitea-reg-tok", "one-job-token"] {
        assert!(!compose_text.contains(secret));
    }

    let mut finished = attempt;
    finished.phase = Phase::Ended;
    finished.cleaned = true;
    finished.outcome = Some(Outcome::Passed);
    let confirmed = Forgejo
        .read_outcome(&coordinator.state, &job, finished)
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(confirmed.outcome, Some(Outcome::Passed));

    // Job claimed by a different runner must not be confirmed as Passed.
    let mut other_runner = crate::pool_service_tests::ended_attempt();
    other_runner.phase = Phase::Ended;
    other_runner.cleaned = true;
    other_runner.outcome = Some(Outcome::Passed);
    let other_res = gitea_launch::read_outcome(&job, other_runner)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(other_res.outcome, Some(Outcome::Error(_))));

    let mut unconfirmed = crate::pool_service_tests::ended_attempt();
    unconfirmed.phase = Phase::Ended;
    unconfirmed.cleaned = true;
    unconfirmed.outcome = Some(Outcome::Passed);
    let res = gitea_launch::read_outcome(&job, unconfirmed)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(res.outcome, Some(Outcome::Error(_))));

    // Missing token turns exit-0 Passed into Error.
    fs::remove_file(&token).unwrap();
    let mut no_tok = crate::pool_service_tests::ended_attempt();
    no_tok.phase = Phase::Ended;
    no_tok.cleaned = true;
    no_tok.outcome = Some(Outcome::Passed);
    let no_tok_res = gitea_launch::read_outcome(&job, no_tok)
        .join()
        .unwrap()
        .unwrap();
    assert!(matches!(no_tok_res.outcome, Some(Outcome::Error(_))));

    // Missing gitea_ci returns unchanged.
    let mut plain = job.clone();
    plain.gitea_ci = None;
    let mut plain_ended = crate::pool_service_tests::ended_attempt();
    plain_ended.phase = Phase::Ended;
    plain_ended.cleaned = true;
    plain_ended.outcome = Some(Outcome::Passed);
    assert_eq!(
        gitea_launch::read_outcome(&plain, plain_ended)
            .join()
            .unwrap()
            .unwrap()
            .outcome,
        Some(Outcome::Passed)
    );

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 11);
    assert!(seen[3].starts_with("POST /api/v1/repos/org/repo/actions/runners/registration-token "));
    assert!(seen[4].starts_with("POST /api/actions/runner.v1.RunnerService/Register "));
    let (_, body) = seen[4].split_once("\r\n").unwrap();
    let payload: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(payload["token"], "gitea-reg-tok");
    assert_eq!(payload["ephemeral"], false);
    assert_eq!(
        payload["labels"],
        serde_json::json!(["wrq-ci", "cpu-2", "mem-4"])
    );
    assert_eq!(payload["name"], registration["name"]);
}

// r[verify ci.gitea-head]
// r[verify ci.gitea-registration]
// r[verify ci.gitea-result]
#[test]
fn gitea_prepare_fails_closed_and_only_removes_an_idle_owned_registration() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let host = HostConfig::parse(&format!(
        "{}reuse_registration = false\n",
        gitea_host_toml(&api_url, &token)
    ))
    .unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut manager = Manager::open(store, dir.path().to_path_buf(), host, 30_000).unwrap();
    let waiting = WaitingJob {
        handle: "12".into(),
        labels: vec!["wrq-ci".into()],
        repo_id: 1,
        run_id: 7,
        name: "gate".into(),
        head_sha: Some("a".repeat(40)),
        metadata: None,
    };
    manager
        .apply_named_ci_poll::<Gitea>(
            Some("gitea"),
            &[("org/repo".to_owned(), waiting)],
            false,
            wrq_core::UnixMillis::from_millis(1_000),
            crate::forge_adapter::FORGET_AFTER,
        )
        .unwrap();
    manager.state.ledger.admit_next().unwrap();
    let mut job = manager.state.jobs.values().next().unwrap().clone();
    let queued = serde_json::json!({"total_count":1,"jobs":[{
        "id":12,"run_id":7,"name":"gate","head_sha":"a".repeat(40),"labels":["wrq-ci"],
        "url":format!("{api_url}/repos/org/repo/actions/jobs/12"),
    }]})
    .to_string();
    let pending = r#"{"total_count":0,"jobs":[]}"#;
    let name = format!("wrq-2-{}", job.id);
    let registration = |attempt, ephemeral| {
        serde_json::json!({"runner":{
            "id":"65","uuid":"uuid-65","token":"private-runner-token","ephemeral":ephemeral,
            "name":format!("wrq-{attempt}-{}", job.id),"labels":["wrq-ci"],
        }})
        .to_string()
    };
    let server = serve_http_sequence(
        listener,
        vec![
            // A changed queue head must stop before any credential exchange.
            ("200 OK", queued.clone()),
            ("200 OK", pending.into()),
            ("200 OK", queued.replace("org/repo", "org/changed")),
            // Never hand the host a registration if the server ignored --ephemeral.
            ("200 OK", queued.clone()),
            ("200 OK", pending.into()),
            ("200 OK", queued.clone()),
            ("200 OK", r#"{"token":"register-only"}"#.into()),
            ("200 OK", registration(1, false)),
            ("200 OK", queued.clone()),
            ("200 OK", pending.into()),
            ("200 OK", queued),
            ("200 OK", r#"{"token":"register-only"}"#.into()),
            ("200 OK", registration(2, true)),
            (
                "200 OK",
                serde_json::json!({"id":65,"name":name,"busy":true,"ephemeral":true}).to_string(),
            ),
            (
                "200 OK",
                serde_json::json!({"id":65,"name":name,"busy":false,"ephemeral":true}).to_string(),
            ),
            ("204 No Content", String::new()),
        ],
    );
    let error = gitea_launch::prepare(&mut job).unwrap_err();
    assert!(error.to_string().contains("changed since admission"));
    job.attempt_number = 1;
    let error = gitea_launch::prepare(&mut job).unwrap_err();
    assert!(error
        .to_string()
        .contains("invalid Gitea runner registration"));
    assert!(!format!("{error:#}").contains("private-runner-token"));
    assert!(job.gitea_ci.as_ref().unwrap().bootstrap.is_none());
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    let result = gitea_launch::read_outcome(&job, attempt)
        .join()
        .unwrap()
        .unwrap();
    assert!(
        matches!(result.outcome, Some(Outcome::Error(error)) if error.contains("missing Gitea runner ID"))
    );
    job.attempt_number = 2;
    gitea_launch::prepare(&mut job).unwrap();
    assert_eq!(bootstrap::recorded(&job), Some(65));
    bootstrap::failed_start(&job);
    bootstrap::failed_start(&job);
    let requests = server.join().unwrap();
    assert!(requests[..3].iter().all(|r| r.starts_with("GET ")));
    let (_, body) = requests[12].split_once("\r\n").unwrap();
    let payload: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(payload["ephemeral"], true);
    assert_eq!(payload["name"], name);
    assert!(requests[13].starts_with("GET /api/v1/repos/org/repo/actions/runners/65 "));
    assert_eq!(requests[13], requests[14]);
    assert!(requests[15].starts_with("DELETE /api/v1/repos/org/repo/actions/runners/65 "));
}

#[path = "gitea_reuse_tests.rs"]
mod reuse;

// r[verify ci.named-pollers]
#[test]
fn named_pollers_and_pool_mode_step_configured_gitea_forges() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let token = write_token(dir.path());
    let api_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let api_url = format!("http://{}/api/v1", api_listener.local_addr().unwrap());
    let queued_page = format!(
        r#"{{"total_count":1,"jobs":[{{"id":501,"run_id":50,"name":"gate","labels":["wrq-ci","cpu-2","mem-4"],"head_sha":"{}","url":"{api_url}/repos/org/repo/actions/jobs/501"}}]}}"#,
        "a".repeat(40)
    );
    let server = serve_http_sequence(
        api_listener,
        vec![
            ("200 OK", queued_page),
            ("200 OK", r#"{"total_count":0,"jobs":[]}"#.into()),
        ],
    );

    let host = HostConfig::parse(&gitea_host_toml(&api_url, &token)).unwrap();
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
            accept: None,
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
    let (_settings, pin) = Gitea::settings_for(&pool_coord.state, Some("gitea")).unwrap();
    assert_eq!(pin, Some(("host1".to_owned(), "linux/amd64".to_owned())));
    let mut pool_pollers = Box::new(NamedPollers::default());
    pool_pollers.step(&mut pool_coord, 1_000);
    pool_pollers.finish();

    let seen = server.join().unwrap();
    assert_eq!(seen.len(), 2);

    // Duplicate Gitea forge names across pool hosts are rejected by Pool::new.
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
