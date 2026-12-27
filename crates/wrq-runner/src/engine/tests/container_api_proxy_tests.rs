use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream as Client;
use std::thread;
use std::time::Duration;

fn dial(path: &Path) -> Client {
    let stream = Client::connect(path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
}

fn headers(reader: &mut impl BufRead) -> String {
    let mut result = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            return result;
        }
        result.push_str(&line);
    }
}

fn accept(listener: &UnixListener) -> BufReader<Client> {
    let (stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    BufReader::new(stream)
}

#[test]
fn ci_socket_keeps_jobs_separate_and_forwards_requests() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let first = runner
        .start_container_api_proxy("ci-a", &upstream, &[2, 4])
        .unwrap()
        .join("docker.sock");
    let second = runner
        .start_container_api_proxy("ci-b", &upstream, &[6, 7])
        .unwrap()
        .join("docker.sock");
    drop(accept(&listener));
    drop(accept(&listener));
    let paths = [
        "POST /exec/id/start",
        "GET /containers/id/logs?follow=1",
        "POST /containers/id/start",
        "POST /containers/id/wait",
    ];
    let daemon = thread::spawn(move || {
        for ids in ["2,4", "6,7"] {
            let mut stream = accept(&listener);
            let h = headers(&mut stream);
            assert!(
                h.starts_with("POST /v1.40/containers/create?name=task HTTP/1.1"),
                "{h}"
            );
            let length: usize = h
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut buf = vec![0; length];
            stream.read_exact(&mut buf).unwrap();
            let body: Value = serde_json::from_slice(&buf).unwrap();
            assert_eq!(body["HostConfig"]["CpusetCpus"], ids);
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        }
        for path in paths {
            let mut stream = accept(&listener);
            let h = headers(&mut stream);
            assert!(h.starts_with(path), "{h}");
            assert!(h.contains("x-sentinel: header\r\n"), "{h}");
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5242880\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.get_mut().write_all(&[1]).unwrap();
            // The caller must see the first byte before the rest of the body exists.
            let mut ready = [0];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(ready, [7]);
            stream
                .get_mut()
                .write_all(&vec![2; 5 * 1024 * 1024 - 1])
                .unwrap();
        }
    });
    for socket in [&first, &second] {
        let mut stream = dial(socket);
        let body = r#"{"Image":"task"}"#;
        write!(stream, "POST /v1.40/containers/create?name=task HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        assert!(headers(&mut BufReader::new(stream)).starts_with("HTTP/1.1 201"));
    }
    for path in paths {
        let mut stream = dial(&first);
        write!(stream, "{path} HTTP/1.1\r\nHost: engine\r\nX-Sentinel: header\r\nContent-Length: 1\r\nConnection: close\r\n\r\n").unwrap();
        let mut stream = BufReader::new(stream);
        assert!(headers(&mut stream).starts_with("HTTP/1.1 200"));
        let mut head = [0];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(head, [1]);
        stream.get_mut().write_all(&[7]).unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).unwrap();
        assert_eq!(rest.len(), 5 * 1024 * 1024 - 1);
    }
    daemon.join().unwrap();
    for (path, status) in [("POST /containers/create", "400"), ("GET /_ping", "502")] {
        let body = r#"{"HostConfig":{"CpusetCpus":"42"}}"#;
        let mut stream = dial(&first);
        write!(
            stream,
            "{path} HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        assert!(headers(&mut BufReader::new(stream)).starts_with(&format!("HTTP/1.1 {status}")));
    }
    runner.stop_container_api_proxy("ci-a");
    assert!(!first.exists());
    assert!(second.exists());
}

#[test]
fn create_uses_current_placement_and_rejects_conflicts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let placement = dir.path().join("cpuset");
    for cpuset in ["2,3", "6,7"] {
        fs::write(&placement, cpuset).unwrap();
        let value = rewrite_create(
            br#"{"Image":"example","HostConfig":{"Memory":4096}}"#,
            &placement,
            Some("owned"),
            Some("wrqquota.slice"),
        )
        .unwrap();
        assert_eq!(value["HostConfig"]["CpusetCpus"], cpuset);
        assert_eq!(value["HostConfig"]["Memory"], 4096);
        assert_eq!(value["HostConfig"]["CgroupParent"], "wrqquota.slice");
        assert_eq!(value["Labels"][TASK_OWNER_LABEL], "owned");
    }
    let legacy = br#"{"HostConfig":{"CgroupParent":"other.slice"}}"#;
    let legacy = rewrite_create(legacy, &placement, Some("owned"), None).unwrap();
    assert_eq!(legacy["HostConfig"]["CgroupParent"], "other.slice");
    for body in [
        "not JSON",
        r#"{"HostConfig":false}"#,
        r#"{"HOSTCONFIG":{},"HostConfig":{}}"#,
        r#"{"HostConfig":{"cpusetcpus":"0"}}"#,
        r#"{"HostConfig":{"cgroupparent":"other.slice"}}"#,
        r#"{"HostConfig":{"Privileged":true}}"#,
        r#"{"HostConfig":{"NetworkMode":"host"}}"#,
        r#"{"HostConfig":{"PidMode":"host"}}"#,
        r#"{"HostConfig":{"IpcMode":"host"}}"#,
        r#"{"labels":{},"Labels":null}"#,
        r#"{"Labels":false}"#,
    ] {
        rewrite_create(
            body.as_bytes(),
            &placement,
            Some("owned"),
            Some("wrqquota.slice"),
        )
        .expect_err(body);
    }
    fs::write(&placement, "").unwrap();
    rewrite_create(b"{}", &placement, None, None).unwrap_err();
    fs::remove_file(&placement).unwrap();
    rewrite_create(b"{}", &placement, None, None).unwrap_err();
}

#[test]
fn identifies_the_tools_volume_in_structured_mounts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let cpuset = dir.path().join("cpuset");
    fs::write(&cpuset, "2,3").unwrap();
    let body = rewrite_create(
        br#"{"Ho\u017ftConfig":{"mount\u017f":[{"tYPE":"volume","source":"wrq-tools","target":"/opt/wrq/tools"}]}}"#,
        &cpuset,
        None,
        None,
    )
    .unwrap();
    assert!(has_tools_volume(&body["HostConfig"]));
    assert!(!has_tools_volume(&serde_json::json!({"Mounts": [
        {"Type": "bind", "Source": "/other/tools", "Target": "/opt/wrq/tools"}
    ]})));
}

#[test]
fn create_refuses_ambiguous_tools_mount_fields_even_when_one_is_null() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let cpuset = dir.path().join("cpuset");
    fs::write(&cpuset, "2,3").unwrap();
    for (body, field) in [
        (r#"{"HOSTCONFIG":null,"HostConfig":{}}"#, "HostConfig"),
        (r#"{"HostConfig":{"Binds":null,"binds":[]}}"#, "Binds"),
        (r#"{"HostConfig":{"Mounts":[],"mounts":null}}"#, "Mounts"),
        (
            r#"{"HostConfig":{"Mounts":[{"Type":null,"type":"volume"}]}}"#,
            "Type",
        ),
        (
            r#"{"HostConfig":{"Mounts":[{"Source":"wrq-tools","\u017fource":null}]}}"#,
            "Source",
        ),
        (
            r#"{"HostConfig":{"Mounts":[{"Target":null,"target":"/opt/wrq/tools"}]}}"#,
            "Target",
        ),
    ] {
        assert_eq!(
            rewrite_create(body.as_bytes(), &cpuset, None, None).unwrap_err(),
            format!("ambiguous {field}")
        );
    }
}

fn create_call(socket: &Path, body: &str) -> Client {
    let mut stream = dial(socket);
    write!(stream, "POST /v1.40/containers/create HTTP/1.1\r\nHost: engine\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    stream
}

fn read_create_body(engine: &mut BufReader<Client>, h: &str) -> Value {
    let length = h
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut bytes = vec![0; length];
    engine.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn respond(engine: &mut BufReader<Client>, status: u16) {
    write!(
        engine.get_mut(),
        "HTTP/1.1 {status} reply\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
}

fn task(fake: &crate::MockEngine, name: &str, body: &Value) {
    let owner = body["Labels"][TASK_OWNER_LABEL].as_str().unwrap();
    let label = format!("{TASK_OWNER_LABEL}={owner}");
    assert_eq!(
        fake.docker(&["create", "--name", name, "--label", &label, "alpine"])
            .code,
        0
    );
}

#[test]
fn gitea_cpu_readback_requires_a_bounded_quota() {
    for (report, confirmed) in [
        (serde_json::json!({"NanoCpus": 1_000_000_000_u64}), true),
        (serde_json::json!({"NanoCpus": 4_000_000_000_u64}), false),
        (
            serde_json::json!({"CpuPeriod": 50_000, "CpuQuota": 50_000}),
            true,
        ),
        (
            serde_json::json!({"CpuPeriod": 50_000, "CpuQuota": 200_000}),
            false,
        ),
        (serde_json::json!({"CpuQuota": 50_000}), false),
        (
            serde_json::json!({"CpuQuota": -1, "NanoCpus": 1_000_000_000_u64}),
            false,
        ),
        (
            serde_json::json!({"CpuPeriod": 50_000, "CpuQuota": 50_000, "NanoCpus": 4_000_000_000_u64}),
            false,
        ),
        (serde_json::json!({}), false),
    ] {
        assert_eq!(
            cpu_limit_confirmed(&report, 1_000_000_000),
            confirmed,
            "{report}"
        );
    }
}

#[test]
fn gitea_shrunk_grant_limits_late_docker_creates() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    runner.set_gitea_ci_limits("ci", &[8], 1, 2048).unwrap();

    // The daemon still sends the original grant when creating a later task container.
    let client = create_call(
        &socket,
        r#"{"HostConfig":{"NanoCpus":4000000000,"Memory":8589934592}}"#,
    );
    let mut engine = accept(&listener);
    let request = headers(&mut engine);
    let body = read_create_body(&mut engine, &request);
    task(&fake, "gitea-late-task", &body);
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    assert_eq!(body["HostConfig"]["CpusetCpus"], "8");
    assert_eq!(body["HostConfig"]["NanoCpus"], 1_000_000_000_u64);
    assert_eq!(body["HostConfig"]["Memory"], 2_147_483_648_u64);
    fake.docker(&["rm", "gitea-late-task"]);
}

#[test]
fn github_ci_policy_blocks_escapes_and_enforces_allowed_volumes_and_limits() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    runner
        .set_github_ci_policy("ci", 4, 8192, &["cargo-registry".to_owned()])
        .unwrap();
    assert!(runner.set_github_ci_policy("ci", 0, 8192, &[]).is_err());
    assert!(runner.set_github_ci_policy("ci", 4, 0, &[]).is_err());

    // Disallowed requests are rejected with 400 before reaching upstream.
    for bad_body in [
        r#"{"HostConfig":{"CapAdd":["SYS_ADMIN"]}}"#,
        r#"{"HostConfig":{"SecurityOpt":["seccomp=unconfined"]}}"#,
        "{\"HostConfig\":{\"\u{017f}ecurityOpt\":[\"seccomp=unconfined\"]}}",
        r#"{"HostConfig":{"Devices":[{"PathOnHost":"/dev/kvm"}]}}"#,
        r#"{"HostConfig":{"VolumesFrom":["other-container"]}}"#,
        r#"{"HostConfig":{"NetworkMode":"container:other"}}"#,
        "{\"HostConfig\":{\"Networ\u{212a}Mode\":\"container:other\"}}",
        "{\"HostConfig\":{\"Networ\u{212a}Mode\":\"host\"}}",
        "{\"HostConfig\":{\"Cpu\u{017f}etCpus\":\"0-31\"}}",
        r#"{"HostConfig":{"PidMode":"container:other"}}"#,
        r#"{"HostConfig":{"IpcMode":"container:other"}}"#,
        r#"{"HostConfig":{"Binds":["/:/host"]}}"#,
        r#"{"HostConfig":{"Binds":["unlisted-vol:/data"]}}"#,
        r#"{"HostConfig":{"Mounts":["not-an-object"]}}"#,
        r#"{"HostConfig":{"Mounts":[{"Type":"bind","Source":"/etc","Target":"/etc"}]}}"#,
        r#"{"HostConfig":{"Mounts":[{"Type":"volume","Source":"unlisted","Target":"/data"}]}}"#,
    ] {
        let client = create_call(&socket, bad_body);
        assert!(
            headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 400"),
            "expected 400 for {bad_body}"
        );
    }

    // Allowed named volume passes through with NanoCpus + Memory injected.
    let client = create_call(
        &socket,
        r#"{"HostConfig":{"Binds":["cargo-registry:/cargo"],"Mounts":[{"Type":"volume","Source":"cargo-registry","Target":"/cargo2"}]}}"#,
    );
    let mut engine = accept(&listener);
    let h = headers(&mut engine);
    let forwarded = read_create_body(&mut engine, &h);
    assert_eq!(forwarded["HostConfig"]["NanoCpus"], 4_000_000_000_u64);
    assert_eq!(forwarded["HostConfig"]["Memory"], 8_589_934_592_u64);
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));

    // GitLab CI policy allows runner-managed volumes for the admitted project_id only.
    runner
        .set_gitlab_ci_policy("ci", 4, 8192, &["cargo-registry".to_owned()], 42)
        .unwrap();
    let bad_proj = create_call(
        &socket,
        r#"{"HostConfig":{"Binds":["runner-abc-project-99-concurrent-0-cache-1:/builds"]}}"#,
    );
    assert!(headers(&mut BufReader::new(bad_proj)).starts_with("HTTP/1.1 400"));
    let ok_proj = create_call(
        &socket,
        r#"{"HostConfig":{"Binds":["runner-abc-project-42-concurrent-0-cache-1:/builds"]}}"#,
    );
    let mut engine = accept(&listener);
    let h = headers(&mut engine);
    let _ = read_create_body(&mut engine, &h);
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(ok_proj)).starts_with("HTTP/1.1 201"));
}

#[test]
fn ci_socket_defers_move_without_cutting_off_create() {
    deferred_create(true);
}

#[test]
fn ci_socket_disconnected_create_still_defers_move() {
    deferred_create(false);
}

fn deferred_create(connected: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    let client = create_call(&socket, "{}");
    let mut engine = accept(&listener);
    let client = Some(client).filter(|_| connected);
    assert!(headers(&mut engine).starts_with("POST /v1.40/containers/create"));
    move_refused(&runner, "0", "create in progress");
    respond(&mut engine, 201);
    if let Some(client) = client {
        assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    }
}

#[test]
fn ci_socket_lost_create_reply_fences_moves() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(begin_mutation(&dir.path().join("missing")).is_err());
    let (runner, socket, listener) = fixture(dir.path());
    let client = create_call(&socket, "{}");
    drop(headers(&mut accept(&listener)));
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 502"));
    move_refused(&runner, "0", "outcome is unknown");
}

fn fixture(dir: &Path) -> (Runner, PathBuf, UnixListener) {
    let upstream = dir.join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    let runner = Runner::open(dir.join("attempts"), Default::default()).unwrap();
    let socket = runner
        .start_container_api_proxy("ci", &upstream, &[8])
        .unwrap()
        .join("docker.sock");
    drop(accept(&listener));
    (runner, socket, listener)
}

fn engine_update(fake: &crate::MockEngine, engine: &mut BufReader<Client>) -> i32 {
    let h = headers(engine);
    let id = h.split('/').nth(2).unwrap();
    assert!(
        h.starts_with(&format!("POST /containers/{id}/update HTTP/1.1")),
        "{h}"
    );
    let body = read_create_body(engine, &h);
    // Podman applies the decoded policy even on a cpuset-only update.
    let current: Value = serde_json::from_str(&fake.docker(&["inspect", id]).text()).unwrap();
    assert_eq!(
        body["RestartPolicy"],
        current[0]["HostConfig"]["RestartPolicy"]
    );
    fake.docker(&[
        "update",
        "--cpuset-cpus",
        body["CpusetCpus"].as_str().unwrap(),
        id,
    ])
    .code
}

#[test]
fn ordered_ci_reclaim_waits_for_the_create_then_moves_its_task() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let attempt = runner
        .start_forgejo_with_files(
            crate::RunRequest {
                id: "ci",
                tree: dir.path(),
                job: file.job("ci").unwrap(),
                cpu_ids: &[8],
                tests_pool: None,
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
            },
            &[],
        )
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    let client = create_call(&socket, "{}");
    let mut create = accept(&listener);
    let h = headers(&mut create);
    let body = read_create_body(&mut create, &h);
    assert_eq!(body["HostConfig"]["CpusetCpus"], "8");
    let error = runner.move_placement("ci", 2, &[0], false).unwrap_err();
    assert!(error.to_string().contains("create in progress"), "{error}");
    assert!(runner.sample_pool("ci").is_none());
    let error = runner.move_placement("ci", 1, &[8], true).unwrap_err();
    assert!(error.to_string().contains("stale"), "{error}");
    task(&fake, "racing-task", &body);
    fake.set_restart_policy("racing-task", serde_json::json!({"Name": "no"}));
    respond(&mut create, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    thread::scope(|scope| {
        // Stop accepting even if the move fails before sending both updates.
        listener.set_nonblocking(true).unwrap();
        let (finished, wait) = std::sync::mpsc::channel();
        let (engine_listener, engine_fake) = (&listener, &fake);
        let daemon = scope.spawn(move || {
            let mut count = 0;
            loop {
                match engine_listener.accept() {
                    Ok((stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut engine = BufReader::new(stream);
                        assert_eq!(engine_update(engine_fake, &mut engine), 0);
                        respond(&mut engine, 200);
                        count += 1;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if !matches!(
                            wait.recv_timeout(Duration::from_millis(10)),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        ) {
                            return count;
                        }
                    }
                    Err(error) => panic!("accept engine update: {error}"),
                }
            }
        });
        let result = runner.move_placement("ci", 2, &[0], false);
        finished.send(()).unwrap();
        assert_eq!(daemon.join().unwrap(), 2, "{result:?}");
        result.unwrap();
        listener.set_nonblocking(false).unwrap();
    });
    let value: Value =
        serde_json::from_str(&fake.docker(&["inspect", "racing-task"]).text()).unwrap();
    assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0");
    assert_create(&socket, &listener, "0");
    let reopened = crate::Runner::open(
        runner.directory("ci").parent().unwrap().to_owned(),
        runner.config().clone(),
    )
    .unwrap();
    assert!(!reopened.directory("ci").join("sample-pool").exists());
    let placement = Some(crate::sample_pool::SamplePool::Remote(false, 2));
    assert!(reopened.sample_pool("ci") == placement);
    assert_eq!(reopened.sample_pool("ci").unwrap().name(), "tests");
    reopened.move_placement("ci", 2, &[0], false).unwrap();
    assert!(reopened.move_placement("ci", 2, &[0], true).is_err());
    assert!(reopened.sample_pool("ci") == placement);
    assert_eq!(fake.docker(&["rm", "--force", "racing-task"]).code, 0);
    runner.cancel("ci").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn ci_socket_growth_moves_tasks_and_sets_placement_for_later_creates() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    for (name, request) in [("step", "{}"), ("exited", r#"{"labels":{"keep":"yes"}}"#)] {
        let client = create_call(&socket, request);
        let mut engine = accept(&listener);
        let h = headers(&mut engine);
        let body = read_create_body(&mut engine, &h);
        if name == "exited" {
            assert_eq!(body["Labels"]["keep"], "yes");
        }
        task(&fake, name, &body);
        respond(&mut engine, 201);
        assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    }
    fake.set_restart_policy(
        "step",
        serde_json::json!({"Name": "on-failure", "MaximumRetryCount": 4}),
    );
    fake.set_restart_policy(
        "exited",
        serde_json::json!({"Name": "no", "MaximumRetryCount": 0}),
    );
    fake.mark_exited("exited");
    thread::scope(|scope| {
        let updates = scope.spawn(|| {
            let mut codes = [0; 2];
            for code in &mut codes {
                let mut engine = accept(&listener);
                *code = engine_update(&fake, &mut engine);
                respond(&mut engine, if *code == 0 { 200 } else { 409 });
            }
            codes.sort_unstable();
            assert_eq!(codes, [0, 1]);
        });
        runner.set_ci_cpuset("ci", "8,9,10,11").unwrap();
        updates.join().unwrap();
    });
    let current: Value = serde_json::from_str(&fake.docker(&["inspect", "step"]).text()).unwrap();
    assert_eq!(current[0]["HostConfig"]["CpusetCpus"], "8,9,10,11");
    assert_create(&socket, &listener, "8,9,10,11");
    assert_eq!(fake.docker(&["rm", "exited"]).code, 0);
    thread::scope(|scope| {
        let (late, wait) = std::sync::mpsc::channel();
        let (listener, fake) = (&listener, &fake);
        let update = scope.spawn(move || {
            let mut engine = accept(listener);
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(engine_update(fake, &mut engine), 0);
        });
        move_refused(&runner, "8,9,10,11,12", "outcome is unknown");
        move_refused(&runner, "0", "outcome is unknown");
        late.send(()).unwrap();
        update.join().unwrap();
    });
    let current: Value = serde_json::from_str(&fake.docker(&["inspect", "step"]).text()).unwrap();
    assert_eq!(current[0]["HostConfig"]["CpusetCpus"], "8,9,10,11,12");
    let root = dir.path().join("attempts");
    drop(runner);
    let runner = Runner::open(root.clone(), Default::default()).unwrap();
    let placement = root.join(PLACEMENTS).join("ci");
    runner
        .container_api_proxies
        .open(
            "ci",
            &placement,
            &dir.path().join("engine"),
            dir.path().join("attempt"),
            || Ok(()),
        )
        .unwrap();
    drop(accept(&listener));
    assert_create(&socket, &listener, "8,9,10,11,12");
    move_refused(&runner, "0", "outcome is unknown");
    assert_eq!(fake.docker(&["rm", "step"]).code, 0);
}

fn assert_create(socket: &Path, listener: &UnixListener, cpuset: &str) {
    let client = create_call(socket, r#"{"Labels":null}"#);
    let mut engine = accept(listener);
    let h = headers(&mut engine);
    assert_eq!(
        read_create_body(&mut engine, &h)["HostConfig"]["CpusetCpus"],
        cpuset
    );
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
}

fn move_refused(runner: &Runner, cpuset: &str, reason: &str) {
    let error = runner.set_ci_cpuset("ci", cpuset).unwrap_err();
    assert!(error.to_string().contains(reason), "{error}");
}

#[test]
fn ci_socket_streams_upgraded_exec_both_ways() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    runner
        .start_container_api_proxy("ci-missing", &upstream.with_extension("missing"), &[2])
        .unwrap_err();
    let socket = runner
        .start_container_api_proxy("ci-upgrade", &upstream, &[2])
        .unwrap()
        .join("docker.sock");
    drop(accept(&listener));
    let daemon = thread::spawn(move || {
        let mut stream = accept(&listener);
        assert!(headers(&mut stream).contains("upgrade: tcp\r\n"));
        let mut body = [0; 2];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"{}");
        stream.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\nout").unwrap();
        let mut input = [0; 2];
        stream.read_exact(&mut input).unwrap();
        assert_eq!(&input, b"in");
    });
    let mut stream = dial(&socket);
    stream.write_all(b"POST /exec/id/start HTTP/1.1\r\nHost: engine\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: 2\r\n\r\n{}").unwrap();
    let mut stream = BufReader::new(stream);
    assert!(headers(&mut stream).starts_with("HTTP/1.1 101"));
    let mut output = [0; 3];
    stream.read_exact(&mut output).unwrap();
    assert_eq!(&output, b"out");
    let refusal = std::process::Command::new("bash")
        .args(["just/tests/runner-restart-test.sh", "mid-exec"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .unwrap();
    assert!(
        refusal.status.success(),
        "{}{}",
        String::from_utf8_lossy(&refusal.stdout),
        String::from_utf8_lossy(&refusal.stderr)
    );
    stream.get_mut().write_all(b"in").unwrap();
    daemon.join().unwrap();
}

#[tokio::test]
async fn ci_socket_finishes_with_or_without_an_upgrade() {
    const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: tcp\r\n";
    const CLOSE: &str = "Connection: close\r\n";
    for (request, response, payload) in [
        (
            UPGRADE,
            format!("101 Switching Protocols\r\n{UPGRADE}"),
            "out",
        ),
        // A 101 from the engine cannot upgrade a client that didn't ask for it.
        (CLOSE, format!("101 Switching Protocols\r\n{UPGRADE}"), ""),
        (
            CLOSE,
            format!("200 OK\r\n{CLOSE}Content-Length: 3\r\n"),
            "out",
        ),
    ] {
        finish_connection(request, &response, payload).await;
    }
}

async fn finish_connection(request: &str, response: &str, payload: &str) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = tokio::net::UnixListener::bind(&upstream).unwrap();
    let (client, proxy) = UnixStream::pair().unwrap();
    let placement = Arc::new(Placement {
        upstream,
        dir: dir.path().to_owned(),
        owner: None,
        quota_dir: dir.path().join("attempt"),
        tools_source: tokio::sync::OnceCell::new(),
        gate: tokio::sync::Mutex::new(()),
        runtime: tokio::runtime::Handle::current(),
    });
    let engine = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        let stream = stream.get_mut();
        stream
            .write_all(format!("HTTP/1.1 {response}\r\nout").as_bytes())
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
    };
    let client = async {
        let mut client = client;
        client
            .write_all(format!("POST /exec/id/start HTTP/1.1\r\nHost: engine\r\n{request}Content-Length: 0\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut client = tokio::io::BufReader::new(client);
        let mut status = String::new();
        client.read_line(&mut status).await.unwrap();
        assert_eq!(
            status.trim_end(),
            format!("HTTP/1.1 {}", response.lines().next().unwrap())
        );
        client.get_mut().shutdown().await.unwrap();
        let mut rest = String::new();
        client.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest.split_once("\r\n\r\n").unwrap().1, payload);
    };
    // Await the relay itself: seeing upgraded bytes alone doesn't prove it finished.
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(connection(proxy, placement), engine, client);
    })
    .await
    .unwrap_or_else(|_| panic!("connection did not finish after EOF: {request:?}, {response:?}"));
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    unsafe_code,
    reason = "set a valid listener's backlog to zero to fill it deterministically"
)]
fn ci_socket_start_fails_promptly_when_upstream_backlog_is_full() {
    use std::os::fd::AsRawFd;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    // SAFETY: listener keeps this socket descriptor open throughout the call.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let queued = Client::connect(&upstream).unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let start = thread::spawn(move || {
        let _sent = send.send(runner.start_container_api_proxy("ci-blocked", &upstream, &[2]));
    });
    let result = receive.recv_timeout(Duration::from_secs(2));
    drop((queued, listener));
    start.join().unwrap();
    let error = result
        .expect("upstream backlog stalled socket startup")
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot start Forgejo filtering socket"));
}

#[test]
fn translates_paths_between_the_runner_and_engine() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "mount-test",
            "-v",
            "/engine/state:/runner",
            "alpine"
        ])
        .code,
        0
    );
    std::env::set_var("WRQ_RUNNER_CONTAINER", "mount-test");
    assert_eq!(
        translate(
            &runner_mounts().unwrap(),
            Path::new("/runner/ci"),
            "Destination",
            "Source"
        ),
        Path::new("/engine/state/ci")
    );
    assert_eq!(
        engine_bind_source(Path::new("/runner/attempt/tools-bin")).unwrap(),
        Path::new("/engine/state/attempt/tools-bin")
    );
    assert!(engine_bind_source(Path::new("/missing/tools-bin")).is_err());
    std::env::remove_var("WRQ_RUNNER_CONTAINER");
    assert_eq!(fake.docker(&["rm", "mount-test"]).code, 0);
    let mounts = vec![
        serde_json::json!({"Source":"/engine/data","Destination":"/runner"}),
        serde_json::json!({"Source":"/engine/nested","Destination":"/runner/state"}),
        serde_json::json!({"Source":"/engine/api","Destination":"/api"}),
        Value::Null,
    ];
    assert_eq!(
        translate(
            &mounts,
            Path::new("/runner/state/ci"),
            "Destination",
            "Source"
        ),
        Path::new("/engine/nested/ci")
    );
    assert_eq!(
        translate(&mounts, Path::new("/engine/api"), "Source", "Destination"),
        Path::new("/api")
    );
}

#[test]
fn enforce_github_policy_rejects_case_folded_binds_and_mounts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let policy = GithubProxyPolicy {
        valid_volumes: vec!["allowed-vol".into()],
        gitlab_project_id: None,
    };
    fs::write(
        dir.path().join(GITHUB_POLICY),
        serde_json::to_vec(&policy).unwrap(),
    )
    .unwrap();

    // Case-folded Binds bypasses must be rejected.
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"binds": ["/:/host"]})).is_err());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"bInDs": "not-array"})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"binds": ["allowed-vol:/data"]})
    )
    .is_ok());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"binds": null})).is_ok());

    // Case-folded Mounts, Type, Source, and duplicate keys must be rejected.
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "bind", "source": "/", "target": "/host"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"MoUnTs": [{"TYPE": "volume", "source": "other-vol"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"Type": "volume", "type": "bind"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"Type": null, "type": "volume"}]})
    )
    .is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "image", "source": "alpine"}]})
    )
    .is_err());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": [{}]})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "tmpfs"}]})
    )
    .is_ok());
    assert!(
        enforce_github_policy(dir.path(), &serde_json::json!({"mounts": [{"type": 123}]})).is_err()
    );
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": "bad"})).is_err());
    assert!(enforce_github_policy(
        dir.path(),
        &serde_json::json!({"mounts": [{"type": "volume", "source": "allowed-vol"}]})
    )
    .is_ok());
    assert!(enforce_github_policy(dir.path(), &serde_json::json!({"mounts": null})).is_ok());
}

// r[verify ci.container-proxy]
#[test]
fn write_ci_ca_cert_writes_readable_pem_and_rejects_invalid_id() {
    use std::os::unix::fs::PermissionsExt as _;
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let pem = b"-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n";
    let path = runner.write_ci_ca_cert("ci-1234", pem).unwrap();
    assert_eq!(fs::read(&path).unwrap(), pem);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(runner.write_ci_ca_cert("../bad", pem).is_err());
}
