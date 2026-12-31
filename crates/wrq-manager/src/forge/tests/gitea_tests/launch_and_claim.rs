// r[verify ci.gitea-head]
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

// r[verify ci.gitea-grant]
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

// r[verify ci.gitea-withdrawal]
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

// r[verify ci.gitea-grant]
// r[verify ci.gitea-offer]
// r[verify ci.gitea-registration]
// r[verify ci.gitea-withdrawal]
// r[verify ci.gitea-idle-exit]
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
    let executable = image_root.join("bin/gitea-runner");
    std::fs::write(&executable, r#"#!/bin/sh
set -eu
test "$1" = --config
test -f "$2"
test "$DOCKER_HOST" = unix:///run/wrq-ci/docker.sock
test -S ../run/wrq-ci/docker.sock
test "$3" = daemon
test "$#" -eq 3
test ! -e wrq-registration-token
grep -q -- '--cpus 4 --memory 8192m' "$2"
grep -q '"token":"runner-secret"' .runner
grep -q '"ephemeral":true' .runner
grep -q '"id":55' .runner
grep -q '/git"' .runner
grep -q 'wrq-ci:docker://' .runner
grep -q 'cpu-1:docker://' .runner
grep -q 'mem-2:docker://' .runner
if grep -q 'registration-secret\|secret-gitea-token\|cpu-2:' .runner; then exit 2; fi
while test ! -e withdrawn; do sleep 0.01; done
echo 'time="2026-12-07T06:11:22Z" level=error msg="server rejected the runner as unregistered, stopping poller" error="unknown: rpc error: code = Unauthenticated desc = unregistered runner"' >&2
exit 1
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    fake.image(image, &image_root);
    let upstream = root.join("upstream");
    let _listener = UnixListener::bind(&upstream).unwrap();
    let runners = |ephemeral, busy| {
        (
            "/repos/team/demo/actions/runners/55".into(),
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
            "POST /repos/team/demo/actions/runners/registration-token".into(),
            "200 OK",
            r#"{"token":"registration-secret"}"#.into(),
        ),
        (
            "POST /actions/runner.v1.RunnerService/Register".into(),
            "200 OK",
            serde_json::json!({"runner": {
                "id": "55", "uuid": "instance-55", "name": name, "token": "runner-secret",
                "ephemeral": true, "labels": ["wrq-ci", "cpu-1", "mem-2"],
            }}).to_string(),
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
        status("in_progress", 88),
        runners(true, true),
        (
            "/repos/team/demo/actions/jobs/7".into(),
            "404 Not Found",
            String::new(),
        ),
        runners(true, false),
        (
            "DELETE /repos/team/demo/actions/runners/55".into(),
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
    assert!(!compose.contains("registration-secret") && !compose.contains("runner-secret"));
    assert!(!compose.contains("secret-gitea-token") && !compose.contains("register"));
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

// r[verify ci.gitea-claim]
// r[verify ci.gitea-conflict]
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

// r[verify ci.gitea-conflict]
// r[verify ci.gitea-reconcile]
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
