//! The `e2e` set of the runner's unit tests: what the real `docker compose config` prints for
//! wrq's own CI file and a multi-file project. On the fake Docker they would check the fake against
//! itself, so only `just e2e` runs them, against a local Docker.

/// The final cgroup write count must be within 10% of the 100 MiB payload.
/// This test may take over 5 s to write and sync 100 MiB on the owner's Docker host.
#[cfg(target_os = "linux")]
#[test]
fn real_container_write_is_recorded() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };
    use wrq_core::JobFile;

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("compose.yml"), "services:\n  job:\n    image: busybox:1.36\n    command: [sh, -c, 'mkdir -p /work && dd if=/dev/zero of=/work/x bs=1M count=100 conv=fsync && echo WRITE_DONE; sleep 30']\n").unwrap();
    let file = JobFile::parse("[jobs.write]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='128m'\ntimeout='2m'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    runner
        .start(RunRequest {
            id: "real-write",
            tree: &tree,
            job: file.job("write").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    let mut completed = false;
    while Instant::now() < end {
        runner.sample_stats();
        runner.poll("real-write").unwrap();
        if runner
            .logs("real-write")
            .unwrap()
            .iter()
            .any(|line| line.text.contains("WRITE_DONE"))
        {
            completed = true;
            break;
        }
        crate::clock::sleep_blocking(Duration::from_millis(100));
    }
    runner.sample_stats();
    let final_bytes = runner.cancel("real-write").unwrap().written_bytes;
    assert!(completed, "the write and fsync did not finish");
    assert!(
        final_bytes.is_some_and(|n| (90 << 20..=110 << 20).contains(&n)),
        "real write count: {final_bytes:?}"
    );
}

/// The gate's service of wrq's own CI file mounts no Docker socket and points `DOCKER_HOST` at an
/// address nothing answers.
#[test]
fn docker_wrq_ci_config_runs_the_gate_command_with_no_docker_socket() {
    use crate::{compose_config::Config, retention_tests::attempt, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("docker.compose")).unwrap();
    let tree = fs::canonicalize(tree).unwrap();
    fs::write(
        tree.join("docker.compose/clippy.yml"),
        include_str!("../../../../../docker.compose/clippy.yml"),
    )
    .unwrap();
    let file = JobFile::parse("[jobs.gate]\nkind='container'\ncompose='docker.compose/clippy.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='10m'\ncommand=['gate']\ntools=true\n").unwrap();
    let job = file.job("gate").unwrap();
    let compose = Compose::load(&tree, &job.compose, &|p| fs::read_to_string(p)).unwrap();
    let doc = compose_override(&OverrideRequest {
        job,
        compose: &compose,
        job_id: "j",
        project_name: "wrq-j",
        host: "h",
        cpu_ids: &[0],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let runner = Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(dir.path(), "0123456789abcdef", 512),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        root: dir.path().join("attempts"),
        config: RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    fs::create_dir_all(runner.directory("j")).unwrap();
    fs::write(
        runner.directory("j").join("override.yml"),
        doc.to_yaml().unwrap(),
    )
    .unwrap();
    let mut a = attempt();
    a.tree = tree.clone();
    a.compose = job.compose.clone();
    a.service = job.service.clone();
    let config_path = dir.path().join("config.json");
    runner
        .compose(
            &a,
            &[
                "config",
                "--format",
                "json",
                "--output",
                config_path.to_str().unwrap(),
            ],
        )
        .unwrap();
    let output = fs::read(config_path).unwrap();
    let config: Config = serde_json::from_slice(&output).unwrap();
    config
        .check_mounts(&tree, &compose.started_by(&job.service).unwrap())
        .unwrap();
    let config: serde_json::Value = serde_json::from_slice(&output).unwrap();
    let service = &config["services"]["job"];
    assert_eq!(service["command"], serde_json::json!(["gate"]));
    assert_eq!(service["cpuset"], "0");
    assert!(service["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|mount| mount["type"] != "bind"));
    assert_eq!(service["environment"]["DOCKER_HOST"], "tcp://127.0.0.1:1");
    assert!(config["services"].get("docker-job").is_none());
}

// r[verify jobs.compose-directory]
// r[verify jobs.env-scope]
// r[verify jobs.env-redaction]
#[test]
fn docker_demo_config_uses_the_compose_directory_and_generated_override() {
    use crate::{retention_tests::attempt, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("docker.compose")).unwrap();
    let tree = fs::canonicalize(tree).unwrap();
    for (name, text) in [
        (
            "ci.yml",
            include_str!("../../../../wrq-core/tests/fixtures/demo-ci.yml"),
        ),
        (
            "db.yml",
            include_str!("../../../../wrq-core/tests/fixtures/demo-db.yml"),
        ),
    ] {
        fs::write(tree.join("docker.compose").join(name), text).unwrap();
    }
    fs::write(tree.join("docker.compose/.env"), "DEMO_CI_TAG=wrong\n").unwrap();
    let file = JobFile::parse("[jobs.gate]\nkind='container'\ncompose='docker.compose/ci.yml'\nservice='job-pg'\ncpus=2\nmemory='1g'\ntimeout='1m'\ncommand=['gate']\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='256m'\n[jobs.gate.env]\nDEMO_CI_TAG='private-tag'\nDEMO_CI_RUN='${WRQ_JOB_ID}'\nDEMO_CI_CHECKOUT='wrq-regression'\nDEMO_CI_CPUS='8'\nDEMO_CI_MEMORY='8g'\nDEMO_CI_DB_CPUS='4'\nDEMO_CI_DB_MEMORY='4g'\nDEMO_CI_CPU_SHARES='1024'\n").unwrap();
    let job = file.job("gate").unwrap();
    let compose = Compose::load(&tree, &job.compose, &|p| fs::read_to_string(p)).unwrap();
    let doc = compose_override(&OverrideRequest {
        job,
        compose: &compose,
        job_id: "j",
        project_name: "wrq-j",
        host: "h",
        cpu_ids: &[0, 1],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let runner = Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(dir.path(), "0123456789abcdef", 512),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        root: dir.path().join("attempts"),
        config: RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    fs::create_dir_all(runner.directory("j")).unwrap();
    fs::write(
        runner.directory("j").join("override.yml"),
        doc.to_yaml().unwrap(),
    )
    .unwrap();
    let mut a = attempt();
    a.tree = tree.clone();
    a.compose = job.compose.clone();
    a.env = job.env.for_job("j");
    runner.save(&a).unwrap();
    a = runner.attempt("j").unwrap();
    let config_path = dir.path().join("config.json");
    let output_path = config_path.to_str().unwrap();
    runner
        .compose(&a, &["config", "--format", "json", "--output", output_path])
        .unwrap();
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(config_path).unwrap()).unwrap();
    assert_eq!(
        config["services"]["job-pg"]["build"]["context"],
        tree.to_str().unwrap()
    );
    assert_eq!(
        config["services"]["job-pg"]["build"]["dockerfile"],
        "docker.compose/ci.Dockerfile"
    );
    assert_eq!(config["services"]["job-pg"]["working_dir"], "/work");
    assert_eq!(
        config["services"]["job-pg"]["command"],
        serde_json::json!(["gate"])
    );
    assert_eq!(config["services"]["job-pg"]["cpuset"], "0-1");
    assert_eq!(config["services"]["db"]["cpuset"], "0-1");
    assert_eq!(config["services"]["job-pg"]["cpus"], 2.0);
    assert_eq!(config["services"]["job-pg"]["mem_limit"], "1073741824");
    assert_eq!(config["services"]["db"]["cpus"], 1.0);
    assert_eq!(config["services"]["db"]["mem_limit"], "268435456");
    assert_eq!(
        config["services"]["job-pg"]["build"]["args"]["TAG"],
        "private-tag"
    );
    assert_eq!(config["services"]["job-pg"]["build"]["args"]["RUN"], "j");
    assert_eq!(
        config["services"]["db"]["image"],
        "mirror.gcr.io/timescale/timescaledb:2.31.0-pg18"
    );
    assert_eq!(
        config["volumes"]["target"]["name"],
        "demo-target-wrq-regression"
    );
    assert_eq!(config["volumes"]["wrq-anon-db-0"]["labels"]["wrq.job"], "j");
    let failure = runner
        .compose(&a, &["invalid-action"])
        .unwrap_err()
        .to_string();
    assert!(failure.contains("DEMO_CI_TAG"), "{failure}");
    assert!(!failure.contains("private-tag"), "{failure}");
}
