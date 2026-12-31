use crate::*;

// r[verify jobs.timeout]
#[test]
fn docker_limits_cancel_timeout_and_restart() {
    let _docker = wrq_runner::MockEngine::install();
    // The fake's container ignores TERM, as `trap '' TERM` made the real one: a stop kills it.
    let (dir, runner, job) = fixture("while :; do echo alive; sleep 1; done");
    start(&dir, &runner, &job);
    let ids = runner.resources("acceptance").unwrap();
    let inspect = docker(&["inspect", ids.first().unwrap()]);
    let value: serde_json::Value = serde_json::from_str(&inspect).unwrap();
    assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0");
    assert_eq!(value[0]["HostConfig"]["Memory"], 32 * 1024 * 1024);
    // The default network is the one `default_network` names (the override names it explicitly,
    // with a hyphen, not Compose's `<project>_default`).
    let network = runner.default_network("acceptance").unwrap();
    assert_ne!(
        docker(&[
            "network",
            "ls",
            "--quiet",
            "--filter",
            &format!("name=^{network}$")
        ]),
        ""
    );
    // The name is short: `wrq-<the first characters of the id>-<service>-1`, with the longer prefix
    // another test's job of the same id may have made necessary.
    let name = value[0]["Name"].as_str().unwrap();
    assert!(
        name.starts_with("/wrq-acceptan") && name.ends_with("-job-1") && name.len() < 40,
        "{name}"
    );
    let restarted = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    assert_eq!(
        poll_patiently(&restarted, "acceptance").phase,
        Phase::Running
    );
    assert_eq!(
        cancel_patiently(&restarted, "acceptance").outcome,
        Some(Outcome::Cancelled)
    );
    assert_eq!(restarted.resources("acceptance").unwrap().len(), 0);
    assert_clean(&restarted);

    let (dir, runner, mut job) = fixture("sleep 30");
    // This case exercises the timeout; the sleeping job cannot finish before its short limit.
    job.timeout = Duration::from_millis(1);
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Timeout));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
}

#[expect(
    clippy::unwrap_in_result,
    clippy::indexing_slicing,
    reason = "probe setup faults must fail the test, not report unavailable evidence"
)]
pub(crate) fn kernel_oom_source() -> Result<std::path::PathBuf, String> {
    // Probe a live labelled container: the daemon may be in another PID/cgroup namespace.
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    let id = runner.resources("acceptance").unwrap().remove(0);
    let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
    let source = if cfg!(target_os = "linux") {
        let root = std::env::var_os("WRQ_CGROUP_ROOT").unwrap_or_else(|| "/sys/fs/cgroup".into());
        container_oom_source(Path::new(&root), value[0]["Id"].as_str().unwrap())
    } else {
        Err("per-container cgroup v2 memory.events is Linux-only".into())
    };
    cancel_patiently(&runner, "acceptance");
    assert_clean(&runner);
    source
}

fn container_oom_source(root: &Path, id: &str) -> Result<std::path::PathBuf, String> {
    // Match the observer's full-ID cgroup names, even with a private PID namespace.
    let names = [
        id.to_owned(),
        format!("docker-{id}.scope"),
        format!("libpod-{id}.scope"),
    ];
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            if names.iter().any(|name| entry.file_name() == name.as_str()) {
                let events = entry.path().join("memory.events");
                fs::read_to_string(&events)
                    .map_err(|error| format!("{}: {error}", events.display()))?;
                return Ok(events);
            }
            pending.push(entry.path());
        }
    }
    Err(format!(
        "per-container cgroup v2 memory.events unavailable under {} for {id}",
        root.display()
    ))
}

#[test]
fn kernel_oom_source_matches_readable_container_cgroups() {
    let dir = scratch::Scratch::new();
    let root = dir.path().join("cgroups");
    let id = "a".repeat(64);
    assert!(container_oom_source(&root, &id)
        .unwrap_err()
        .contains("unavailable"));
    for name in [
        format!("{id}-unrelated"),
        format!("docker-{id}.scope-extra"),
    ] {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("memory.events"), "oom_kill 0\n").unwrap();
    }
    assert!(container_oom_source(&root, &id)
        .unwrap_err()
        .contains("unavailable"));
    for name in [
        id.clone(),
        format!("docker-{id}.scope"),
        format!("libpod-{id}.scope"),
    ] {
        let path = root.join("nested/user.slice").join(name);
        fs::create_dir_all(&path).unwrap();
        assert!(container_oom_source(&root, &id)
            .unwrap_err()
            .contains("memory.events"));
        let events = path.join("memory.events");
        fs::write(&events, "oom_kill 0\n").unwrap();
        assert_eq!(container_oom_source(&root, &id), Ok(events));
        fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn docker_oom_and_start_error() {
    let fake = wrq_runner::MockEngine::install();
    let source = kernel_oom_source();
    // The test kills it for memory, as the kernel would; the kernel's own kill is in e2e.
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    let id = runner.resources("acceptance").unwrap().remove(0);
    fake.kill_for_memory(&id);
    let stopped: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
    let full_id = stopped[0]["Id"].as_str().unwrap();
    let outcome = finish(&runner).outcome;
    let retained = fs::read_to_string(runner.directory("acceptance").join("oom").join(full_id));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
    let diagnostics = format!(
        "kernel source={source:?}; retained={retained:?}; Docker state={}; outcome={outcome:?}",
        stopped[0]["State"]
    );
    eprintln!("memory kill: {diagnostics}");
    match (&source, &retained) {
        (Err(reason), Err(_)) if stopped[0]["State"]["OOMKilled"] == false => {
            // Docker can permanently lose OOMKilled. Without readable host cgroups,
            // this known memory-exhaustion fixture cannot distinguish that loss from a fault.
            // Only this test allows failed(137); plain exit 137 must still be failed.
            eprintln!("{reason}; accepting oom or failed(137) for this memory-kill fixture");
            assert!(
                matches!(outcome, Some(Outcome::Oom | Outcome::Failed(137))),
                "{diagnostics}"
            );
        }
        _ => assert_eq!(outcome, Some(Outcome::Oom), "{diagnostics}"),
    }

    let (dir, runner, job) = fixture("true");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: missing.invalid/wrq:no-such-image\n",
    )
    .unwrap();
    start(&dir, &runner, &job);
    assert!(matches!(finish(&runner).outcome, Some(Outcome::Error(_))));
    assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
    assert_clean(&runner);
}

// r[verify jobs.volumes]
#[test]
fn docker_sidecars_persistent_volumes_and_per_run_cleanup() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("echo persisted > /cache/data");
    let volume = format!(
        "wrq-test-{}",
        dir.path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase()
            .replace('.', "")
    );
    let yaml = format!(
        "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    volumes: ['cache:/cache', 'scratch:/scratch', '/anon']\n  db:\n    image: alpine:3.20\n    command: ['sleep','60']\nvolumes:\n  cache: {{ external: true, name: '{volume}' }}\n  scratch: {{}}\n"
    );
    fs::write(dir.path().join("tree/compose.yml"), yaml).unwrap();
    job.volumes.push("cache".into());
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: Some("guest-${WRQ_JOB_ID}"),
            tests_pool: None,
        })
        .unwrap();
    for id in runner.resources("acceptance").unwrap() {
        let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
        let service = value[0]["Config"]["Labels"]["com.docker.compose.service"]
            .as_str()
            .unwrap();
        assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0", "{service}");
        assert_eq!(value[0]["HostConfig"]["Memory"], 32 * 1024 * 1024);
        // A Docker UI shows what each container is without the long project name.
        let labels = &value[0]["Config"]["Labels"];
        assert_eq!(labels["wrq.job"], "acceptance");
        assert_eq!(labels["wrq.kind"], "container");
        assert_eq!(labels["wrq.name"], "test");
        assert_eq!(labels["wrq.source"], "test");
        assert_eq!(labels["wrq.source.owner"], "guest-${WRQ_JOB_ID}");
    }
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_clean(&runner);
    let actual_volume = "wrq-vol-test-cache";
    let value: serde_json::Value =
        serde_json::from_str(&docker(&["volume", "inspect", actual_volume])).unwrap();
    assert_eq!(value[0]["Labels"]["wrq.persistent"], "true");
    assert_eq!(value[0]["Labels"]["wrq.source.worktree"], "/source/test");
    assert!(value[0]["Labels"].get("wrq.source.owner").is_none());
    docker(&["volume", "rm", actual_volume]);
}

#[test]
fn docker_restart_reboot_missing_containers_and_cleanup_replay() {
    let _docker = wrq_runner::MockEngine::install();
    for reboot in [true, false] {
        let (dir, runner, job) = fixture("while :; do sleep 1; done");
        start(&dir, &runner, &job);
        if reboot {
            edit_state(&runner, |s| s["boot_id"] = "previous-boot".into());
        } else {
            for id in runner.resources("acceptance").unwrap() {
                docker(&["rm", "--force", &id]);
            }
        }
        let ended = finish(&runner);
        // A changed boot id and a started job found without containers read the same.
        assert_eq!(
            ended.outcome,
            Some(Outcome::Error("interrupted by a host restart".into()))
        );
        assert_clean(&runner);
        edit_state(&runner, |s| s["cleaned"] = false.into());
        assert_eq!(poll_patiently(&runner, "acceptance"), ended);
        assert_eq!(cancel_patiently(&runner, "acceptance"), ended);
    }
    let (dir, runner, job) = fixture("while :; do sleep 1; done");
    start(&dir, &runner, &job);
    edit_state(&runner, |s| {
        s["phase"] = "Stopping".into();
        s["stop_reason"] = "Timeout".into();
    });
    let recovered = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    assert_eq!(
        recovered.attempt("acceptance").unwrap().outcome,
        Some(Outcome::Timeout)
    );
    assert_clean(&recovered);
}

#[test]
fn symlinked_attempt_and_broken_link_keep_resources_during_maintenance() {
    use std::os::unix::fs::symlink;
    let _docker = wrq_runner::MockEngine::install();
    let (dir, initial, job) = fixture("sleep 300");
    start(&dir, &initial, &job);
    let scratch_root = dir.path().join("scratch-root");
    fs::create_dir(&scratch_root).unwrap();
    let mut config = initial.config().clone();
    config.scratch_dir = Some(scratch_root.clone());
    config.orphan_grace = Duration::ZERO;
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    let attempt_dir = runner.directory("acceptance");
    let actual = dir.path().join("saved-attempt");
    let mut saved = runner.attempt("acceptance").unwrap();
    let scratch = scratch_root
        .join(runner.instance())
        .join(&saved.project_name)
        .join("acceptance");
    fs::create_dir_all(scratch.join("target")).unwrap();
    saved.scratch_dir = Some(scratch.clone());
    runner.save_attempt(&saved).unwrap();
    fs::rename(&attempt_dir, &actual).unwrap();
    symlink(&actual, &attempt_dir).unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    runner.maintain().unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    assert!(scratch.exists());
    fs::rename(&actual, dir.path().join("temporarily-missing")).unwrap();
    runner.maintain().unwrap();
    assert!(!runner.resources("acceptance").unwrap().is_empty());
    assert!(scratch.exists());
    fs::rename(dir.path().join("temporarily-missing"), &actual).unwrap();
    cancel_patiently(&runner, "acceptance");
}
