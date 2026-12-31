//! A container job whose sidecars declare caps runs inside its one quota: the fixture's `test` entry,
//! 8 CPUs and 8 GiB with two sidecars capped at 2 CPUs and 3 GiB, on the fake Docker, whichever
//! number of CPU ids the ledger assigned.
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{
    fs,
    time::{Duration, Instant},
};
use wrq_core::JobFile;
use wrq_runner::{
    ContainerEngine as _, MockEngine, Outcome, Phase, RunRequest, Runner, RunnerConfig,
};

#[path = "support/scratch.rs"]
mod scratch;

const COMPOSE: &str = "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db, ch]\n    command: ['true']\n  db:\n    image: alpine:3.20\n    command: ['sleep', '300']\n  ch:\n    image: alpine:3.20\n    command: ['sleep', '300']\n";

const JOBS: &str = "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=8\nmemory='8g'\ntimeout='300s'\n[jobs.test.sidecars.db]\ncpus=2\nmemory='3g'\n[jobs.test.sidecars.ch]\ncpus=2\nmemory='3g'\n";

fn start_caps(dir: &scratch::Scratch, ids: &[u32]) -> Runner {
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(dir.path().join("tree/compose.yml"), COMPOSE).unwrap();
    let job = JobFile::parse(JOBS).unwrap().job("test").unwrap().clone();
    let config = RunnerConfig {
        host: format!("caps-{}", dir.path().file_name().unwrap().to_string_lossy()),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    runner
        .start(RunRequest {
            id: "caps",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: ids,
            tests_pool: None,
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
        })
        .unwrap();
    runner
}

/// Run the job with `ids` assigned and return the cpuset, CPUs and memory of each started container.
fn run_with(ids: &[u32]) -> Vec<(String, String, u64, u64)> {
    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    let runner = start_caps(&dir, ids);
    let mut seen = Vec::new();
    for id in runner.resources("caps").unwrap() {
        let bytes = fake
            .inspect_container(&id, Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let host = value.pointer("/HostConfig").unwrap();
        let service = value
            .pointer("/Config/Labels/com.docker.compose.service")
            .and_then(serde_json::Value::as_str);
        seen.push((
            service.unwrap_or_default().to_owned(),
            host["CpusetCpus"].as_str().unwrap_or_default().to_owned(),
            host["NanoCpus"].as_u64().unwrap_or_default() / 1_000_000_000,
            host["Memory"].as_u64().unwrap_or_default() >> 20,
        ));
    }
    seen.sort();
    let mut attempt = runner.poll("caps").unwrap();
    for _ in 0..100 {
        if attempt.phase == Phase::Ended {
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        attempt = runner.poll("caps").unwrap();
    }
    assert_eq!(attempt.outcome, Some(Outcome::Passed), "{attempt:?}");
    seen
}

#[test]
fn refused_quota_removal_retries_on_the_same_runner() {
    check_quota_removal(false);
}

#[test]
fn refused_quota_removal_survives_restart() {
    check_quota_removal(true);
}

fn serve_pod_http(
    listener: &std::os::unix::net::UnixListener,
    status: &str,
    body: &str,
) -> (String, String) {
    use std::io::{BufRead, BufReader, Read, Write};
    let (mut stream, _) = listener.accept().unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut req_line = String::new();
    reader.read_line(&mut req_line).unwrap();
    let mut content_len = 0_usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header == "\r\n" || header.is_empty() {
            break;
        }
        if let Some((name, val)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_len = val.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut req_body = vec![0_u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut req_body).unwrap();
    }
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).unwrap();
    (req_line, String::from_utf8_lossy(&req_body).into_owned())
}

fn check_quota_removal(restart: bool) {
    use std::os::unix::net::UnixListener;

    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    let socket = dir.path().join("engine.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &socket);
    let (requests, received) = std::sync::mpsc::channel();
    let cgroup = "/user.slice/libpod-pod-caps.slice";
    let helper = std::thread::spawn(move || {
        // 1. POST /v5.0.0/libpod/pods/create
        let (line, body) = serve_pod_http(&listener, "201 Created", r#"{"Id":"pod-1"}"#);
        requests.send((line, body)).unwrap();
        // 2. GET /v5.0.0/libpod/pods/<pod>/json
        let (line, body) = serve_pod_http(
            &listener,
            "200 OK",
            &format!(r#"{{"CgroupPath":"{cgroup}"}}"#),
        );
        requests.send((line, body)).unwrap();
        // 3. First DELETE fails (500 busy)
        let (line, body) = serve_pod_http(&listener, "500 Internal Server Error", "busy");
        requests.send((line, body)).unwrap();
        // 4. Second DELETE succeeds (204)
        let (line, body) = serve_pod_http(&listener, "204 No Content", "");
        requests.send((line, body)).unwrap();
    });
    let runner = start_caps(&dir, &(0..16).collect::<Vec<_>>());
    let (create_line, create_body) = received
        .recv_timeout(Duration::from_millis(500))
        .expect("pod created before start");
    assert!(create_line.starts_with("POST /v5.0.0/libpod/pods/create "));
    let create_json: serde_json::Value = serde_json::from_str(&create_body).unwrap();
    let pod = create_json["name"].as_str().unwrap().to_owned();
    assert_eq!(create_json["no_infra"], true);
    assert_eq!(create_json["share_parent"], true);
    assert_eq!(create_json["resource_limits"]["cpu"]["quota"], 800_000);
    assert_eq!(
        create_json["resource_limits"]["memory"]["limit"],
        8_589_934_592_u64
    );
    let (inspect_line, _) = received
        .recv_timeout(Duration::from_millis(500))
        .expect("pod inspected before start");
    assert!(inspect_line.starts_with(&format!("GET /v5.0.0/libpod/pods/{pod}/json ")));

    assert_eq!(runner.attempt("caps").unwrap().phase, Phase::Running);
    let ids = runner.resources("caps").unwrap();
    assert_eq!(ids.len(), 3);
    for id in ids {
        let bytes = fake
            .inspect_container(&id, Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let host = value.pointer("/HostConfig").unwrap();
        assert_eq!(host["CgroupParent"], cgroup);
        assert!((1..=8_589_934_592).contains(&host["Memory"].as_u64().unwrap()));
    }
    assert!(received.try_recv().is_err(), "quota held until cleanup");
    let ended = runner.cancel("caps").unwrap();
    assert!(
        received.try_recv().is_err(),
        "poll did not wait for pod removal"
    );
    assert_eq!(ended.phase, Phase::Ended);
    assert!(ended.cleaned);
    let docker_calls = fake.calls();
    runner.reap_cpu_quotas();
    let retry_by = Instant::now() + Duration::from_secs(1);
    let delete_prefix = format!("DELETE /v5.0.0/libpod/pods/{pod}?force=true ");
    let (del1, _) = received.recv_timeout(Duration::from_millis(500)).unwrap();
    assert!(del1.starts_with(&delete_prefix));
    let marker = runner.directory("caps").join("cpu-quota-slice");
    assert_eq!(fake.calls(), docker_calls);
    assert_eq!(
        fs::read_to_string(&marker).unwrap(),
        format!("{pod}\n{cgroup}")
    );

    let runner = if restart {
        // A restart forgets the retry delay but not the obligation to remove the pod.
        let config = runner.config().clone();
        drop(runner);
        Runner::new(dir.path().join("attempts"), config).unwrap()
    } else {
        assert!(runner.poll("caps").unwrap().cleaned);
        runner.reap_cpu_quotas();
        assert!(
            received.try_recv().is_err(),
            "removal retried before backoff elapsed"
        );
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{pod}\n{cgroup}")
        );
        assert_eq!(fake.calls(), docker_calls);
        wrq_runner::clock::sleep_blocking(retry_by.saturating_duration_since(Instant::now()));
        runner
    };
    let docker_calls = fake.calls();
    runner.reap_cpu_quotas();
    assert_eq!(fake.calls(), docker_calls);
    let (del2, _) = received.recv_timeout(Duration::from_millis(500)).unwrap();
    assert!(del2.starts_with(&delete_prefix));
    assert!(runner.attempt("caps").unwrap().cleaned);
    assert!(!marker.exists());
    helper.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn failed_pod_create_does_not_start_containers() {
    use std::os::unix::net::UnixListener;

    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    let socket = dir.path().join("engine.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &socket);
    let helper = std::thread::spawn(move || {
        serve_pod_http(&listener, "500 Internal Server Error", "cgroup error");
        serve_pod_http(&listener, "204 No Content", "");
    });
    let runner = start_caps(&dir, &(0..8).collect::<Vec<_>>());
    let attempt = runner.attempt("caps").unwrap();
    assert!(
        matches!(attempt.outcome, Some(Outcome::Error(error)) if error.contains("cgroup error"))
    );
    assert!(attempt.cleaned);
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.split_whitespace().any(|word| word == "start")));
    runner.reap_cpu_quotas();
    assert!(!runner.directory("caps").join("cpu-quota-slice").exists());
    helper.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

fn expected() -> Vec<(String, String, u64, u64)> {
    [("ch", 2, 3072), ("db", 2, 3072), ("job", 8, 8192)]
        .map(|(service, cpus, mib)| (service.to_owned(), "0-7".to_owned(), cpus, mib))
        .to_vec()
}

// r[verify jobs.cpu-quota]
// r[verify jobs.sidecar-caps]
#[test]
fn the_demo_test_entry_runs_with_8_cpus_and_its_sidecar_caps_inside_the_quota() {
    assert_eq!(run_with(&[0, 1, 2, 3, 4, 5, 6, 7]), expected());
}

#[test]
fn the_same_job_runs_when_a_coordinator_before_one_quota_per_job_assigned_12_cpus() {
    assert_eq!(run_with(&(0..12).collect::<Vec<_>>()), expected());
}
