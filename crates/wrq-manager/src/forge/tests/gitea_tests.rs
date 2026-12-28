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

#[test]
fn gitea_launch_refuses_to_skip_an_older_eligible_job() {
    let (_dir, gitea, server) = fake_api([launch_page(
        "queued",
        &[
            (6, &["WRQ-CI", "Kſ"]),
            (7, &["wrq-ci", "ks", "cpu-1", "mem-2"]),
        ],
    )]);
    let config = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let error = gitea.plan_launch(7, &config).unwrap_err();
    assert!(error.to_string().contains("older eligible Gitea job 6"));
    server.join().unwrap();
}

#[test]
fn gitea_launch_reserves_for_subsets_outside_the_visible_queue() {
    let (_dir, gitea, server) = fake_api([
        launch_page("queued", &[(7, &["wrq-ci", "CPU-8", "mem-2"])]),
        launch_page("pending", &[]),
    ]);
    let config = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let plan = gitea.plan_launch(7, &config).unwrap();
    assert_eq!((plan.profile().cpus, plan.profile().memory_mib), (8, 8192));
    assert!(plan
        .waiting_for()
        .contains("possible subset with default sizing"));
    server.join().unwrap();
}

#[test]
fn gitea_withdrawal_keeps_a_runner_with_an_unreported_claim() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let name = format!(
        "wrq-{}-{}",
        runner.instance(),
        crate::forgejo_job::ci_job_id("gitea:7")
    );
    let (_dir, gitea, server) = fake_api([
        launch_page("queued", &[(7, &["wrq-ci"])]),
        launch_page("pending", &[]),
        (
            "/repos/team/demo/actions/jobs/6".into(),
            "200 OK",
            r#"{"id":6,"status":"in_progress","runner_id":55}"#.into(),
        ),
        (
            "/admin/actions/runners/55".into(),
            "200 OK",
            serde_json::json!({"id": 55, "name": name, "busy": false, "ephemeral": true})
                .to_string(),
        ),
    ]);
    let config = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let plan = gitea.plan_launch(7, &config).unwrap();
    let agent = super::agent();
    let token = gitea.token().unwrap();
    let claim: serde_json::Value = gitea
        .get(&agent, &token, "/repos/team/demo/actions/jobs/6")
        .unwrap();
    let heartbeat: serde_json::Value = gitea
        .get(&agent, &token, "/admin/actions/runners/55")
        .unwrap();
    assert_eq!(claim["runner_id"], heartbeat["id"]);
    assert_eq!(heartbeat["busy"], false);
    assert_eq!(
        plan.withdraw_idle(&gitea, &runner, true, None).unwrap(),
        super::Withdrawal::Retained("Gitea runner retained, claim unknown")
    );
    server.join().unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercise one launch and withdrawal against both services"
)]
fn gitea_launch_and_withdraw_use_the_admitted_grant_and_filtered_socket() {
    use std::os::unix::net::UnixListener;
    use wrq_core::{Admission, JobFile, JobId};
    use wrq_runner::MockEngine;
    use wrq_runner::{RunRequest, Runner, RunnerConfig};

    let fake = MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let root = std::fs::canonicalize(root.path()).unwrap();
    let runner = Runner::new(root.join("attempts"), RunnerConfig::default()).unwrap();
    let tree = root.join("tree");
    std::fs::create_dir(&tree).unwrap();
    let id = crate::forgejo_job::ci_job_id("gitea:7");
    let name = format!("wrq-{}-{id}", runner.instance());
    let image = "gitea/runner:6.2.0";
    let image_root = root.join("image");
    std::fs::create_dir_all(image_root.join("bin")).unwrap();
    std::fs::copy("/bin/sh", image_root.join("bin/sh")).unwrap();
    let executable = image_root.join("bin/gitea-runner");
    std::fs::write(&executable, r#"#!/bin/sh
set -eu
test "$1" = --config
test -f "$2"
test "$DOCKER_HOST" = unix:///run/wrq-ci/docker.sock
test -S ../run/wrq-ci/docker.sock
case "$3" in
register)
    test "$4" = --no-interactive && test "$5" = --ephemeral
    test "$(cat "$7")" = registration-secret
    grep -q -- '--cpus 4 --memory 8192m' "$2"
    test "$#" -eq 13
    printf 'registered: %s\n' "${13}"
    ;;
daemon)
    test ! -e wrq-registration-token
    while test ! -e withdrawn; do sleep 0.01; done
    echo 'time="2026-12-07T06:11:22Z" level=error msg="server rejected the runner as unregistered, stopping poller" error="unknown: rpc error: code = Unauthenticated desc = unregistered runner"' >&2
    exit 1
    ;;
*) exit 2 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake.image(image, &image_root);
    let upstream = root.join("upstream");
    let _listener = UnixListener::bind(&upstream).unwrap();
    let runners = |ephemeral, busy| {
        (
            "/admin/actions/runners/55".into(),
            "200 OK",
            serde_json::json!({"id": 55, "name": name, "ephemeral": ephemeral, "busy": busy})
                .to_string(),
        )
    };
    let status = |state, runner| {
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "200 OK",
            serde_json::json!({"id": 7, "status": state, "runner_id": runner}).to_string(),
        )
    };
    let queued = launch_page(
        "queued",
        &[
            (5, &["wrq-ci", "cpu-2"]),
            (7, &["wrq-ci", "cpu-1", "mem-2"]),
        ],
    );
    let (_dir, gitea, server) = fake_api([
        queued.clone(),
        launch_page("pending", &[(6, &["wrq-ci"])]),
        queued,
        (
            "POST /admin/actions/runners/registration-token".into(),
            "200 OK",
            r#"{"token":"registration-secret"}"#.into(),
        ),
        status("queued", 0),
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "404 Not Found",
            String::new(),
        ),
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "403 Forbidden",
            String::new(),
        ),
        status("in_progress", 88),
        runners(false, false),
        status("in_progress", 55),
        runners(true, false),
        status("in_progress", 88),
        runners(true, true),
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "404 Not Found",
            String::new(),
        ),
        runners(true, false),
        (
            "DELETE /admin/actions/runners/55".into(),
            "204 No Content",
            String::new(),
        ),
    ]);
    let mut config = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    config.image = image.into();
    config.docker_socket = upstream.to_str().unwrap().into();
    let plan = gitea.plan_launch(7, &config).unwrap();
    assert_eq!((plan.profile().cpus, plan.profile().memory_mib), (4, 8192));
    let job_file = JobFile::parse(&plan.job_file(&config)).unwrap();
    let job = job_file.job("ci").unwrap();
    let request = RunRequest {
        id: id.as_str(),
        tree: &tree,
        job,
        cpu_ids: &[3, 4, 5, 6],
        tests_pool: None,
        args: &[],
        project: "team/demo",
        worktree: "gitea:team/demo",
        owner: None,
    };
    let mut admission = Admission {
        id: JobId::new(&id),
        cpus: vec![3],
        borrowed: Vec::new(),
        cpu_rounded_from: None,
        memory_mib: 2048,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        tests_pool: None,
    };
    let before = fake.calls();
    let error = plan
        .start(&gitea, &config, &runner, request, &admission, None)
        .unwrap_err();
    assert!(error.to_string().contains("subset Gitea job 6"));
    assert_eq!(fake.calls(), before, "undersized grant contacted Docker");
    admission.cpus = vec![3, 4, 5, 6];
    admission.memory_mib = 8192;
    let attempt = plan
        .start(&gitea, &config, &runner, request, &admission, None)
        .unwrap();
    let compose = std::fs::read_to_string(tree.join("compose.yml")).unwrap();
    assert!(compose.contains("wrq-ci:docker://"));
    assert!(compose.contains("cpu-1:docker://"));
    assert!(compose.contains("mem-2:docker://"));
    assert!(!compose.contains("cpu-2:docker://") && !compose.contains("registration-secret"));
    assert!(compose.contains("/run/wrq-ci") && !compose.contains(upstream.to_str().unwrap()));
    let keep_unknown = super::Withdrawal::Retained("Gitea runner retained, claim unknown");
    let before = fake.calls();
    assert_eq!(
        plan.withdraw_idle(&gitea, &runner, true, None).unwrap(),
        keep_unknown
    );
    assert_eq!(
        fake.calls(),
        before,
        "unknown claim must not alter the container"
    );
    let retained = runner.attempt(&attempt.id).unwrap();
    assert_eq!(retained.phase, wrq_runner::Phase::Running);
    assert_eq!(retained.cpu_ids, admission.cpus);
    assert_eq!(retained.memory_limit, admission.memory_mib * 1024 * 1024);

    let withdraw = || plan.withdraw_idle(&gitea, &runner, false, Some(super::FencedUnclaimed(55)));
    for _ in 0..2 {
        let super::Withdrawal::Retained(reason) = withdraw().unwrap() else {
            panic!("must retain before the deadline")
        };
        assert!(reason.contains("admission deadline"));
    }
    assert!(withdraw().unwrap_err().to_string().contains("HTTP 403"));
    assert!(withdraw()
        .unwrap_err()
        .to_string()
        .contains("does not match the fenced runner"));
    assert_eq!(withdraw().unwrap(), keep_unknown);
    assert_eq!(withdraw().unwrap(), keep_unknown);
    assert_eq!(
        plan.withdraw_idle(&gitea, &runner, true, Some(super::FencedUnclaimed(55)))
            .unwrap(),
        super::Withdrawal::Deleted
    );
    let containers = runner.resources(&attempt.id).unwrap();
    fake.docker(&["exec", &containers[0], "touch", "/data/withdrawn"]);
    let start = std::time::Instant::now();
    let ended = loop {
        let current = runner.poll(&attempt.id).unwrap();
        if current.phase == wrq_runner::Phase::Ended {
            break current;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
    };
    let logs = runner.logs(&attempt.id).unwrap();
    let job_image = &config.job_image;
    let registration = format!("registered: wrq-ci:docker://{job_image},cpu-1:docker://{job_image},mem-2:docker://{job_image}");
    assert!(
        logs.iter().any(|line| line.text == registration),
        "{logs:?}"
    );
    let outcome = ended.outcome.unwrap();
    assert!(super::idle_withdrawal(&outcome, &logs), "{logs:?}");
    let mut logs = logs;
    let mut claim = logs.first().unwrap().clone();
    claim.stream = wrq_runner::Stream::Stderr;
    claim.text =
        r#"time="2026-12-07T06:11:21Z" level=info msg="task started" job_id=6 task_id=5"#.into();
    logs.push(claim);
    assert!(!super::idle_withdrawal(&outcome, &logs));
    logs.last_mut().unwrap().stream = wrq_runner::Stream::Marker;
    assert!(!super::idle_withdrawal(&outcome, &logs));
    fake.docker(&["image", "rm", image]);
    fake.docker(&["volume", "rm", wrq_core::tools_volume::NAME]);
    server.join().unwrap();
}

#[test]
fn gitea_claim_resolves_the_task_that_started_not_the_launch_target() {
    use wrq_runner::{LogLine, Stream};

    let (_dir, gitea, server) = fake_api([
        launch_page("queued", &[(7, &["wrq-ci", "cpu-1", "mem-2"])]),
        launch_page("pending", &[]),
        (
            "/repos/other/demo/actions/jobs/6".into(),
            "200 OK",
            r#"{"id":6,"run_id":21,"name":"lint","labels":["wrq-ci"],"head_sha":"sha","url":"https://git.test/git/api/v1/repos/other/demo/actions/jobs/6"}"#.into(),
        ),
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "200 OK",
            r#"{"id":7,"run_id":22,"name":"check","labels":["wrq-ci","cpu-1","mem-2"],"head_sha":"sha","url":"https://git.test/git/api/v1/repos/team/demo/actions/jobs/7"}"#.into(),
        ),
    ]);
    let host = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg");
    let config = host.only_forgejo().unwrap().clone();
    let plan = gitea.plan_launch(7, &config).unwrap();
    let line = |job_id, task_id, repository: &str| {
        LogLine {
        sequence: 1,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stderr,
        text: format!(
            "time=\"2026-12-07T06:07:36Z\" level=info msg=\"task started\" job=target job_id={job_id} repository={repository} run_id=21 task_id={task_id}"
        ),
    }
    };
    let subset = line(6, 5, "other/demo");
    let intended = line(7, 9, "team/demo");
    assert!(plan.verify_claim(&gitea, &config, &[]).unwrap().is_none());
    for text in [
        subset.text.replace("task_id=5", "task_id=0"),
        subset.text.replace("task_id=5", "task_id=5 task_id=8"),
        subset
            .text
            .replace("repository=other/demo", "repository=../demo"),
        subset.text.replace("job=target", "job=\"unterminated"),
    ] {
        let invalid = LogLine {
            text,
            ..subset.clone()
        };
        plan.verify_claim(&gitea, &config, &[invalid]).unwrap_err();
    }
    let mut stdout = subset.clone();
    stdout.stream = Stream::Stdout;
    assert!(plan
        .verify_claim(&gitea, &config, &[stdout])
        .unwrap()
        .is_none());
    assert!(plan
        .verify_claim(&gitea, &config, &[subset.clone(), intended.clone()])
        .unwrap_err()
        .to_string()
        .contains("conflicting Gitea claims"));
    let mut subset = subset;
    subset.text = subset
        .text
        .replace("job=target", r#"job="lint \"special\" task_id=99""#);
    let claim = plan
        .verify_claim(&gitea, &config, &[subset])
        .unwrap()
        .unwrap();
    assert_eq!((claim.job_id, claim.task_id), (6, 5));
    assert_eq!(claim.repository, "other/demo");
    assert_eq!((claim.profile.cpus, claim.profile.memory_mib), (4, 8192));
    let claim = plan
        .verify_claim(&gitea, &config, &[intended])
        .unwrap()
        .unwrap();
    assert_eq!((claim.job_id, claim.task_id), (7, 9));
    assert_eq!(claim.repository, "team/demo");
    assert_eq!((claim.profile.cpus, claim.profile.memory_mib), (1, 2048));
    server.join().unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "keep one end-to-end claim and the Docker replies in one fixture"
)]
fn gitea_reconciliation_requires_applied_cpu_limit_before_releasing_capacity() {
    use std::io::Read;
    use std::os::unix::net::UnixListener;
    use wrq_core::{JobFile, JobId, JobKind, JobRequest, Ledger};
    use wrq_runner::MockEngine;
    use wrq_runner::{RunRequest, Runner, RunnerConfig};

    let fake = std::sync::Arc::new(MockEngine::install());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let api_job: (String, _, String) = (
        "/repos/team/demo/actions/jobs/6".into(),
        "200 OK",
        r#"{"id":6,"run_id":21,"name":"lint","labels":["wrq-ci","cpu-1","mem-2"],"head_sha":"sha","url":"https://git.test/git/api/v1/repos/team/demo/actions/jobs/6"}"#.into(),
    );
    let (_api, gitea, server) = fake_api([
        launch_page("queued", &[(7, &["wrq-ci", "cpu-1", "mem-2"])]),
        launch_page("pending", &[]),
        api_job.clone(),
        api_job.clone(),
        api_job,
    ]);
    let host = crate::forgejo_ci_tests::host("http://unused", "/token", "/cfg");
    let config = host.only_forgejo().unwrap().clone();
    let plan = gitea.plan_launch(7, &config).unwrap();
    let id = plan.id();
    let mut ledger = Ledger::new(host);
    ledger
        .submit(JobRequest {
            id: JobId::new(&id),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(4),
            memory_mib: Some(8192),
            size: None,
        })
        .unwrap();
    let grant = ledger.admit_next().unwrap();

    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let upstream = dir.path().join("engine");
    let engine = UnixListener::bind(&upstream).unwrap();
    let pins = grant
        .tests_pool
        .as_ref()
        .map_or(grant.cpus.as_slice(), |share| &share.ids);
    runner
        .start_container_api_proxy(&id, &upstream, pins)
        .unwrap();
    // Socket startup probes the upstream before serving requests.
    drop(engine.accept().unwrap());
    let tree = dir.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    let message = r#"time="2026-12-07T06:07:36Z" level=info msg="task started" job_id=6 repository=team/demo task_id=5"#;
    std::fs::write(tree.join("compose.yml"), serde_json::json!({"services":{"job":{
        "image":"alpine:3.20", "command":["sh", "-c", format!("echo '{message}' >&2; sleep 300")]
    }}}).to_string()).unwrap();
    let file = JobFile::parse(&plan.job_file(&config)).unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: &id,
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &grant.cpus,
                tests_pool: grant.tests_pool.as_ref(),
                args: &[],
                project: "team/demo",
                worktree: "gitea:team/demo",
                owner: None,
            },
            &[],
        )
        .unwrap();
    // Before the poll captures daemon stderr, the launch grant must not move.
    assert!(plan
        .reconcile_claim(&gitea, &config, &runner, &mut ledger)
        .unwrap()
        .is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        runner.poll(&id).unwrap();
        if !runner.logs(&id).unwrap().is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "daemon stderr did not arrive"
        );
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
    }
    let engine_docker = fake.clone();
    let daemon = std::thread::spawn(move || {
        for (status, apply) in [(500, false), (200, false), (200, true)] {
            let (stream, _) = engine.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).unwrap();
            assert!(
                request.starts_with("POST /containers/") && request.contains("/update HTTP/1.1")
            );
            let mut size = 0;
            for line in stream
                .by_ref()
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
            {
                if let Some(value) = line.strip_prefix("content-length: ") {
                    size = value.parse().unwrap();
                }
            }
            let mut bytes = vec![0; size];
            stream.read_exact(&mut bytes).unwrap();
            let limits: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(limits["NanoCpus"], 1_000_000_000_u64);
            assert_eq!(limits["Memory"], 2_147_483_648_u64);
            if apply {
                let container = request.split('/').nth(2).unwrap();
                let cpuset = limits["CpusetCpus"].as_str().unwrap();
                assert_eq!(
                    engine_docker
                        .docker(&["update", "--cpuset-cpus", cpuset, "--cpus", "1", container])
                        .code,
                    0
                );
            }
            write!(
                stream.get_mut(),
                "HTTP/1.1 {status} fake\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        }
    });
    assert!(plan
        .reconcile_claim(&gitea, &config, &runner, &mut ledger)
        .unwrap_err()
        .to_string()
        .contains("CI container update"));
    assert_eq!(ledger.running(), std::slice::from_ref(&grant));
    assert!(plan
        .reconcile_claim(&gitea, &config, &runner, &mut ledger)
        .unwrap_err()
        .to_string()
        .contains("CI container CPU limit not confirmed"));
    assert_eq!(ledger.running(), std::slice::from_ref(&grant));
    let claim = plan
        .reconcile_claim(&gitea, &config, &runner, &mut ledger)
        .unwrap()
        .unwrap();
    assert_eq!((claim.job_id, claim.task_id), (6, 5));
    let grant = &ledger.running()[0];
    assert_eq!(
        grant.id,
        JobId::new(crate::forgejo_job::ci_job_id("gitea:6"))
    );
    assert_eq!((grant.cpu_count(), grant.memory_mib), (1, 2048));
    runner.cancel(&id).unwrap();
    fake.docker(&["volume", "rm", wrq_core::tools_volume::NAME]);
    daemon.join().unwrap();
    server.join().unwrap();
}

#[test]
fn gitea_poll_projects_pages_to_waiting_jobs_even_when_the_server_clamps_the_limit() {
    let (dir, settings, server) = fake_api([page(1, 3, &[10, 11]), page(2, 3, &[12])]);
    let (jobs, complete) = <Gitea as ForgeAdapter>::poll(&settings).unwrap();
    assert!(!complete, "offset pages are not a snapshot");
    assert_eq!(jobs.len(), 3);
    for ((repository, job), id) in jobs.iter().zip(["10", "11", "12"]) {
        assert_eq!(repository, "team/demo");
        assert_eq!(job.handle, id);
        assert_eq!(job.labels, ["wrq-ci", "cpu-2"]);
        assert_eq!(job.repo_id, 0);
        assert_eq!(job.run_id, 21);
        assert_eq!(job.name, "lint");
        assert_eq!(
            job.head_sha.as_deref(),
            Some("5bf524838322b151be46ff07626b9b61b1fef0ae")
        );
    }
    assert_eq!(
        Gitea::poll_credentials(&settings).as_deref(),
        Some("secret-gitea-token")
    );
    assert_eq!(Gitea::poll_interval_ms(&settings), 2_000);
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    assert!(Gitea::settings(&coordinator.state).is_none());
    let (repository, job) = &jobs[0];
    assert!(Gitea::provision(&settings, repository, job).is_err());
    server.join().unwrap();
}

#[test]
fn gitea_same_total_churn_is_not_authoritative_for_absence() {
    // Before page 2, 10 leaves and 13 joins: offset 2 in [11, 12, 13] skips 12.
    let (_dir, settings, server) = fake_api([page(1, 3, &[10, 11]), page(2, 3, &[13])]);
    let (jobs, complete) = <Gitea as ForgeAdapter>::poll(&settings).unwrap();
    let handles: Vec<_> = jobs.iter().map(|(_, job)| job.handle.as_str()).collect();
    assert_eq!(handles, ["10", "11", "13"]);
    assert!(!complete, "offset pages omitted continuously queued job 12");
    server.join().unwrap();
}

#[test]
fn gitea_clamped_first_page_matching_total_is_not_authoritative() {
    // The server clamps limit=50 to 2. Rows see [10, 11, 12]; Count sees [11, 12].
    let (_dir, settings, server) = fake_api([page(1, 2, &[10, 11])]);
    let mut out = Vec::new();
    let complete = super::check(&settings.api_url, &settings.token_file, &mut out).unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(
        out.contains("team/demo job 10") && out.contains("team/demo job 11"),
        "{out}"
    );
    assert!(
        !complete,
        "separate rows and count queries omitted queued job 12: {out}"
    );
    assert!(out.contains("poll incomplete"), "{out}");
    server.join().unwrap();
}

#[test]
fn gitea_poll_distinguishes_empty_and_incomplete_polls() {
    for (replies, count, complete) in [
        (vec![page(1, 0, &[])], 0, true),
        (vec![page(1, 1, &[])], 0, false),
        (vec![page(1, 2, &[10]), page(2, 2, &[])], 1, false),
        (vec![page(1, 2, &[10]), page(2, 2, &[10])], 1, false),
        (vec![page(1, 2, &[10]), page(2, 1, &[])], 1, false),
    ] {
        let (_dir, settings, server) = fake_api(replies);
        let (jobs, full) = Gitea::queued_jobs(&settings).unwrap();
        assert_eq!(jobs.len(), count);
        assert_eq!(full, complete);
        server.join().unwrap();
    }
    let (_dir, settings, server) =
        fake_api((1..=MAX_PAGES).map(|n| page(n, MAX_PAGES + 1, &[u64::try_from(n).unwrap()])));
    let (jobs, complete) = Gitea::queued_jobs(&settings).unwrap();
    assert_eq!(jobs.len(), MAX_PAGES);
    assert!(!complete);
    server.join().unwrap();
}

#[test]
fn gitea_run_metadata_uses_numeric_run_id_and_configured_origin() {
    const RUN: &str = r#"{"id":21,"actor":{"login":"author"},"event":"workflow_dispatch","head_sha":"abcdef0123","run_number":7,"display_title":"Run the gate","html_url":"https://git.test/git/team/demo/actions/runs/7"}"#;
    let (_dir, settings, server) = fake_api([
        page(1, 1, &[10]),
        (
            "/repos/team/demo/actions/runs/21".into(),
            "200 OK",
            RUN.into(),
        ),
        (
            "/repos/team/demo/actions/runs/21".into(),
            "200 OK",
            RUN.replace("\"id\":21", "\"id\":7"),
        ),
    ]);
    let (jobs, _) = Gitea::queued_jobs(&settings).unwrap();
    let run = jobs[0].run_metadata(&settings).unwrap();
    assert_eq!(run.actor.unwrap().login, "author");
    assert_eq!(run.event, "workflow_dispatch");
    assert_eq!(run.head_sha, "abcdef0123");
    assert_eq!(run.run_number, 7);
    assert_eq!(run.display_title, "Run the gate");
    assert_eq!(
        run.html_url,
        "https://git.test/git/team/demo/actions/runs/7"
    );
    assert!(jobs[0]
        .run_metadata(&settings)
        .unwrap_err()
        .to_string()
        .contains("id mismatch"));
    server.join().unwrap();
}

#[test]
fn gitea_check_reports_failures_and_partial_output_without_the_token() {
    let (route, ok, _) = page(1, 0, &[]);
    let cases = [
        (
            vec![(route.clone(), "403 Forbidden", "secret-gitea-token".into())],
            "HTTP 403",
            None,
        ),
        (
            vec![(route.clone(), "302 Found", String::new())],
            "HTTP 302",
            None,
        ),
        (
            vec![(route, ok, "not JSON".into())],
            "invalid Gitea response",
            None,
        ),
        (
            vec![page(1, 2, &[10]), page(2, 2, &[])],
            "poll incomplete",
            Some(false),
        ),
        (
            vec![page(1, 1, &[10])],
            "team/demo job 10 run 21",
            Some(false),
        ),
        (vec![page(1, 0, &[])], "0 queued Gitea jobs", Some(true)),
    ];
    for (replies, message, complete) in cases {
        let (_dir, settings, server) = fake_api(replies);
        let mut out = Vec::new();
        let result = super::check(&settings.api_url, &settings.token_file, &mut out);
        assert_eq!(result.as_ref().ok().copied(), complete, "{result:?}");
        let display = result.as_ref().err().map_or_else(
            || String::from_utf8(out).unwrap(),
            |error| format!("{error:#}"),
        );
        assert!(display.contains(message), "{display}");
        assert!(!display.contains("secret-gitea-token"), "{display}");
        server.join().unwrap();
    }
}

#[test]
fn gitea_check_reports_a_failed_output_write() {
    // A queued job fails while printing the row; an empty queue fails on the summary.
    for ids in [[10].as_slice(), &[]] {
        let (dir, settings, server) = fake_api([page(1, ids.len(), ids)]);
        let mut read_only = std::fs::File::open(dir.path().join("token")).unwrap();
        let error =
            super::check(&settings.api_url, &settings.token_file, &mut read_only).unwrap_err();
        assert!(error.is::<std::io::Error>(), "{error:#}");
        server.join().unwrap();
    }
}

#[test]
fn gitea_rejects_invalid_job_urls_and_tokens() {
    let (route, ok, body) = page(1, 1, &[10]);
    let replies = [
        (
            route.clone(),
            ok,
            body.replace("actions/jobs/10", "actions/jobs/11"),
        ),
        (
            route,
            ok,
            body.replace("api/v1/repos/team/demo", "elsewhere/team/demo"),
        ),
    ];
    let (_dir, settings, server) = fake_api(replies);
    for _ in 0..2 {
        assert_eq!(
            settings.queued_jobs().err().unwrap().to_string(),
            "invalid Gitea job URL"
        );
    }
    server.join().unwrap();
    let error = settings.queued_jobs().err().unwrap();
    assert_eq!(error.to_string(), "Gitea API request failed");
    std::fs::write(&settings.token_file, "secret\nheader").unwrap();
    assert_eq!(
        settings.queued_jobs().err().unwrap().to_string(),
        "invalid Gitea token"
    );
}
