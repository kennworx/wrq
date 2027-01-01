// r[verify ci.cpu-readback]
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

// r[verify ci.task-limits]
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

// r[verify ci.task-limits]
// r[verify ci.mount-policy]
// r[verify ci.gitlab-volumes]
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
fn ci_policy_survives_restart_and_create_fails_closed_without_a_valid_grant() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    runner
        .set_gitlab_ci_policy("ci", 2, 1024, &[], u64::MAX)
        .unwrap();
    drop(runner);

    let root = dir.path().join("attempts");
    let runner = Runner::open(root.clone(), Default::default()).unwrap();
    runner
        .start_container_api_proxy("ci", &dir.path().join("engine"), &[8])
        .unwrap();
    discard_startup_probe(&listener);
    let denied = create_call(&socket, r#"{"HostConfig":{"Binds":["other:/data"]}}"#);
    assert!(headers(&mut BufReader::new(denied)).starts_with("HTTP/1.1 400"));
    let allowed = create_call(
        &socket,
        r#"{"HostConfig":{"Binds":["runner-a-project-18446744073709551615-cache:/data"]}}"#,
    );
    let mut engine = accept(&listener);
    let h = headers(&mut engine);
    let body = read_create_body(&mut engine, &h);
    assert_eq!(body["HostConfig"]["NanoCpus"], 2_000_000_000_u64);
    assert_eq!(body["HostConfig"]["Memory"], 1_073_741_824_u64);
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(allowed)).starts_with("HTTP/1.1 201"));

    let path = root.join(PLACEMENTS).join("ci").join(policy_db::FILE);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM proxy_policy", [])
        .unwrap();
    let rejected = || {
        let client = create_call(&socket, "{}");
        assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 502"));
    };
    rejected();
    fs::remove_file(path).unwrap();
    rejected();
}

#[test]
fn ci_socket_defers_move_without_cutting_off_create() {
    deferred_create(true);
}

// r[verify ci.create-fence]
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

// r[verify ci.create-fence]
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
    discard_startup_probe(&listener);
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
