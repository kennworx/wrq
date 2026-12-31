#[test]
fn docker_compose_config_includes_a_profiled_started_service_and_its_volumes() {
    use crate::{retention_tests::attempt, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::Compose;
    let _docker = crate::MockEngine::install();

    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join("docker.compose")).unwrap();
    let tree = fs::canonicalize(tree).unwrap();
    fs::write(
        tree.join("docker.compose/profile.yml"),
        "services:\n  job:\n    image: alpine\n    profiles: [manual]\n    volumes: [cache:/cache]\nvolumes:\n  cache:\n    name: cache-volume\n",
    )
    .unwrap();
    let runner = Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(dir.path(), "0123456789abcdef", 512),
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
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    fs::create_dir_all(runner.directory("j")).unwrap();
    fs::write(runner.directory("j").join("override.yml"), "services: {}\n").unwrap();
    let mut attempt = attempt();
    attempt.tree = tree;
    attempt.compose = "docker.compose/profile.yml".into();
    attempt.service = "job".into();
    let compose = Compose::load(&attempt.tree, &attempt.compose, &|path| {
        fs::read_to_string(path)
    })
    .unwrap();
    let started = compose.started_by(&attempt.service).unwrap();
    let config = runner.resolved_config(&attempt, &started).unwrap();
    assert_eq!(
        config.volumes["cache"].name.as_deref(),
        Some("cache-volume")
    );
}

#[test]
fn old_attempts_without_environment_still_load() {
    let mut saved = serde_json::to_value(crate::retention_tests::attempt()).unwrap();
    saved.as_object_mut().unwrap().remove("env");
    let attempt: crate::Attempt = serde_json::from_value(saved).unwrap();
    assert!(attempt.env.values().is_empty());
}

// r[verify jobs.env-validation]
#[test]
fn saved_environment_cannot_redirect_compose_after_restart() {
    let runner = crate::Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        configured_images: Default::default(),
        builds: crate::Builds::new(std::path::Path::new("unused"), "0123456789abcdef", 512),
        root: "unused".into(),
        config: crate::RunnerConfig::default(),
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
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
    };
    for name in [
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "HOME",
        "PATH",
    ] {
        let mut value = serde_json::to_value(crate::retention_tests::attempt()).unwrap();
        value["env"] = serde_json::json!({name: "private-control-value"});
        let saved: crate::Attempt = serde_json::from_value(value).unwrap();
        // version needs no daemon; a recovered unsafe value must be refused before any command.
        let error = runner.compose(&saved, &["version"]).unwrap_err();
        assert!(matches!(error, crate::Error::Invalid(_)), "{error}");
        assert!(error.to_string().contains(name), "{error}");
        assert!(
            !error.to_string().contains("private-control-value"),
            "{error}"
        );
    }
}
