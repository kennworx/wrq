#[test]
fn a_new_attempt_records_its_main_container_id_and_name() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "identity",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let containers = runner.inspect("identity").unwrap();
    let main = containers
        .iter()
        .find(|c| c.config.labels.get("com.docker.compose.service") == Some(&attempt.service))
        .unwrap();
    assert_eq!(attempt.main_container_id.as_deref(), Some(main.id.as_str()));
    assert_eq!(
        attempt.main_container_name.as_deref(),
        Some(main.name.as_str())
    );
    let restored = runner.attempt("identity").unwrap();
    assert_eq!(restored.main_container_id, attempt.main_container_id);
    assert_eq!(restored.main_container_name, attempt.main_container_name);
    runner.cancel("identity").unwrap();
}

// r[verify jobs.runner-recovery]
#[test]
fn a_tests_pool_attempt_keeps_container_identities_and_attribution_across_restart() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [db, cache]\n  db:\n    image: alpine:3.20\n    command: [sleep, '600']\n  cache:\n    image: alpine:3.20\n    command: [sleep, '600']\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "identities",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: Some(&wrq_core::TestsShare {
                ids: vec![0, 1],
                cpus: 1,
                lent: false,
            }),
        })
        .unwrap();
    let containers = runner.inspect("identities").unwrap();
    let identities = attempt.container_identities.as_ref().unwrap();
    assert_eq!(identities.len(), 3);
    for container in containers {
        assert!(identities
            .iter()
            .any(|identity| identity.id == container.id && identity.name == container.name));
    }
    drop(runner);
    let runner = Runner::open(root, RunnerConfig::default()).unwrap();
    assert_eq!(
        runner.attempt("identities").unwrap().container_identities,
        attempt.container_identities
    );
    let main = attempt.main_container_id.as_deref().unwrap();
    fake.set_memory_use(main, 12345);
    assert_eq!(
        runner.poll("identities").unwrap().phase,
        crate::Phase::Running
    );
    runner.sample_stats();
    runner.cancel("identities").unwrap();
    assert!(runner
        .take_samples("identities")
        .iter()
        .any(|sample| { sample.container_id == main && sample.pool.as_deref() == Some("tests") }));
}

#[test]
fn fake_cgroup_writes_follow_ticks_and_settle() {
    use crate::{
        stats::{Cgroups, Sampled},
        RunRequest, Runner, RunnerConfig,
    };
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    depends_on: [db]\n  db:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("cgroups");
    let open_runner = || {
        let mut runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
        runner.sampled = Sampled::new(Box::new(Cgroups::new(root.clone())));
        runner
    };
    let runner = open_runner();
    runner
        .start(RunRequest {
            id: "write",
            tree: &tree,
            job: file.job("ci").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(runner.poll("write").unwrap().usage.written_bytes, None);
    let mut expected = serde_json::Map::new();
    let mut io_files = std::collections::BTreeMap::new();
    let containers = crate::docker::running_jobs(runner.instance()).unwrap();
    assert_eq!(containers.len(), 2);
    for (service, bytes) in [("job", 100 << 20), ("db", 7 << 20)] {
        let container = containers
            .iter()
            .find(|c| c.service.as_deref() == Some(service))
            .unwrap();
        let crate::docker::Seen::Present(inspected) = crate::docker::inspect_one(&container.id)
        else {
            panic!("missing container for {service}");
        };
        expected.insert(
            inspected.name.trim_start_matches('/').into(),
            serde_json::json!(bytes),
        );
        let group = root.join("docker").join(&container.id);
        fs::create_dir_all(&group).unwrap();
        fs::write(group.join("memory.current"), "0").unwrap();
        if service == "db" {
            fs::write(group.join("memory.stat"), "anon 0\nfile 0\nactive_file 0\n").unwrap();
        }
        fs::write(group.join("cpu.stat"), "usage_usec 0\n").unwrap();
        let io = group.join("io.stat");
        fs::write(&io, format!("8:0 wbytes={bytes}\n")).unwrap();
        io_files.insert(
            service,
            (io, inspected.name.trim_start_matches('/').to_owned()),
        );
    }
    let mut expected = serde_json::Value::Object(expected);
    runner.sample_stats();
    let running = runner.poll("write").unwrap();
    assert_eq!(running.usage.written_bytes, Some(107 << 20));
    assert_eq!(
        serde_json::to_value(&running.usage).unwrap()["container_written_bytes"],
        expected
    );
    // Reopen the runner after the sidecar's cgroup disappears. Only the main container
    // answers the new sampler; the sidecar's measurement must come from disk.
    drop(runner);
    fs::remove_dir_all(io_files["db"].0.parent().unwrap()).unwrap();
    let runner = open_runner();
    let (main_io, main_name) = &io_files["job"];
    fs::write(main_io, "8:0 wbytes=104857600\n8:1 wbytes=1048576\n").unwrap();
    runner.sample_stats();
    expected[main_name] = serde_json::json!(101 << 20);
    let resumed = runner.poll("write").unwrap();
    assert_eq!(resumed.usage.written_bytes, Some(101 << 20));
    assert_eq!(
        serde_json::to_value(resumed.usage).unwrap()["container_written_bytes"],
        expected
    );
    // A replacement with the same name is a different container, not a counter reset.
    let db = containers
        .iter()
        .find(|c| c.service.as_deref() == Some("db"))
        .unwrap();
    fake.docker(&["rm", "--force", &db.id]);
    runner.compose(&running, &["create", "db"]).unwrap();
    runner.compose(&running, &["start", "db"]).unwrap();
    let replacement = crate::docker::running_jobs(runner.instance())
        .unwrap()
        .into_iter()
        .find(|c| c.name == io_files["db"].1)
        .unwrap();
    assert_ne!(replacement.id, db.id);
    let group = root.join("docker").join(replacement.id);
    fs::create_dir_all(&group).unwrap();
    fs::write(group.join("memory.current"), "0").unwrap();
    fs::write(group.join("io.stat"), "8:0 wbytes=3145728\n").unwrap();
    runner.sample_stats();
    expected[&io_files["db"].1] = serde_json::json!(10 << 20);
    let running_replacement = runner.poll("write").unwrap();
    assert_eq!(running_replacement.usage.written_bytes, Some(104 << 20));
    assert_eq!(
        serde_json::to_value(running_replacement.usage).unwrap()["container_written_bytes"],
        expected
    );
    fs::write(main_io, "8:0 wbytes=104857600\n8:1 wbytes=2097152\n").unwrap();
    runner.sample_stats();
    expected[main_name] = serde_json::json!(102 << 20);
    assert_eq!(
        runner.cancel("write").unwrap().written_bytes,
        Some(105 << 20)
    );
    let ended = runner.attempt("write").unwrap();
    assert_eq!(
        serde_json::to_value(ended.usage).unwrap()["container_written_bytes"],
        expected
    );
    let memory = serde_json::to_value(&running.usage.containers).unwrap();
    assert_eq!(memory["db"]["container_name"], io_files["db"].1);
}

#[test]
fn attempt_end_records_docker_exit_without_inventing_a_signal() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 137']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let started = runner
        .start(RunRequest {
            id: "exit-137",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    fake.docker(&["wait", started.main_container_id.as_deref().unwrap()]);
    let attempt = runner.poll("exit-137").unwrap();
    let end = attempt.end.as_ref().unwrap();
    assert_eq!(end.exit_code, Some(137));
    assert_eq!(end.signal, crate::Signal::Unknown);
    assert!(!end.oom_killed);
    let restored = runner.attempt("exit-137").unwrap();
    assert_eq!(restored.end, attempt.end);
}

#[test]
fn attempt_end_after_oom_cancel_and_runner_restart() {
    use crate::{EndReason, RunRequest, Runner, RunnerConfig, Signal};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    for id in ["oom", "cancel", "restart"] {
        runner
            .start(RunRequest {
                id,
                tree: dir.path(),
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
    }
    let container = runner.inspect("oom").unwrap().remove(0);
    fake.kill_for_memory(&container.id);
    let end = runner.poll("oom").unwrap().end.unwrap();
    assert!(end.oom_killed);
    assert_eq!(end.signal, Signal::Named("SIGKILL".into()));
    let mut frozen = runner.set_frozen("cancel", true).unwrap();
    let since = crate::runner::now() - 400_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 30_000;
    runner.save(&frozen).unwrap();
    let restored = runner.set_frozen("cancel", true).unwrap();
    assert_eq!(restored.overload_freeze.since_ms, Some(since));
    assert_eq!(runner.poll("cancel").unwrap().phase, crate::Phase::Running);
    let cancelled = runner.cancel("cancel").unwrap();
    assert!(cancelled.overload_freeze.since_ms.is_none());
    assert!(cancelled.overload_freeze.total_ms >= 400_000);
    assert_eq!(cancelled.sent_stop_signal.as_deref(), Some("SIGTERM"));
    let end = cancelled.end.unwrap();
    assert_eq!(end.reason, EndReason::Cancelled);
    assert_eq!(end.signal, Signal::Unknown);
    runner.note_runner_stop("restart").unwrap();
    drop(runner);
    let runner = Runner::new(root, RunnerConfig::default()).unwrap();
    let end = runner.cancel("restart").unwrap().end.unwrap();
    assert_eq!(end.reason, EndReason::Cancelled);
}

#[test]
fn container_timeout_resumes_after_unfreeze() {
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner =
        crate::Runner::new(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let id = "unfreeze";
    runner
        .start(crate::RunRequest {
            id,
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let mut frozen = runner.set_frozen(id, true).unwrap();
    assert!(frozen.overload_freeze.since_ms.is_some());
    let since = crate::runner::now() - 400_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 30_000;
    runner.save(&frozen).unwrap();
    let thawed = runner.set_frozen(id, false).unwrap();
    assert!(!thawed.frozen);
    assert!(thawed.overload_freeze.since_ms.is_none());
    assert!(thawed.overload_freeze.total_ms >= 400_000);
    let repeated = runner.set_frozen(id, false).unwrap();
    assert_eq!(repeated.overload_freeze, thawed.overload_freeze);
    let mut running = runner.poll(id).unwrap();
    assert_eq!(running.phase, crate::Phase::Running);
    running.started_ms -= 280_000;
    runner.save(&running).unwrap();
    assert_eq!(
        runner.poll(id).unwrap().outcome,
        Some(crate::Outcome::Timeout)
    );
}
