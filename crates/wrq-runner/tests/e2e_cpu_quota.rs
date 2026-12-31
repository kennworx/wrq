//! Kernel-backed proof of a shared pod quota on a disposable local rootless Podman host.
//! Run with at least three CPU IDs so the cpuset alone cannot enforce the limit.
#![expect(clippy::unwrap_used, reason = "fixture failures carry their call site")]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use wrq_core::JobFile;
use wrq_runner::{Phase, RunRequest, Runner, RunnerConfig};

#[path = "support/scratch.rs"]
mod scratch;

fn cpu_counter(path: &Path, key: &str) -> u64 {
    fs::read_to_string(path.join("cpu.stat"))
        .unwrap()
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(' ')?;
            (name == key).then(|| value.parse().unwrap())
        })
        .unwrap()
}

fn workload_cgroup(runner: &Runner, parent: &Path) -> PathBuf {
    let ids = runner.resources("cpu-quota").unwrap();
    let inspect = Command::new("timeout")
        .args(["600", "docker", "inspect"])
        .args(&ids)
        .output()
        .unwrap();
    assert!(
        inspect.status.success(),
        "{}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let containers: Vec<serde_json::Value> = serde_json::from_slice(&inspect.stdout).unwrap();
    let mut services = Vec::new();
    let mut group = None;
    for container in &containers {
        let service = container
            .pointer("/Config/Labels/com.docker.compose.service")
            .unwrap()
            .as_str()
            .unwrap();
        services.push(service);
        assert_eq!(container["State"]["Running"], true, "{service}");
        let pid = container["State"]["Pid"]
            .as_u64()
            .filter(|pid| *pid > 0)
            .unwrap();
        let membership = fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        let path = membership
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .unwrap();
        // Podman returns either the full cgroup path or the parent unit name.
        let actual = Path::new(path)
            .ancestors()
            .find(|ancestor| ancestor.ends_with(parent))
            .unwrap_or_else(|| panic!("{service} ({pid}) is outside {parent:?}: {path}"));
        assert_eq!(group.get_or_insert_with(|| actual.to_owned()), actual);
        eprintln!("{service}: PID {pid}, cgroup {path}");
    }
    services.sort_unstable();
    assert_eq!(services, ["cache", "db", "job", "search"]);
    Path::new("/sys/fs/cgroup").join(group.unwrap().strip_prefix("/").unwrap())
}

fn assert_quota_retired(runner: &Runner, path: &Path) {
    // Allow the runner's full 60 s backoff plus time for a Podman reply.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let attempt = runner.poll("cpu-quota").unwrap();
        runner.reap_cpu_quotas();
        let group_exists = path.try_exists().unwrap();
        if attempt.cleaned && !group_exists {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "quota cleanup did not finish: phase={:?}, cleaned={}, group_exists={group_exists}, path={}",
            attempt.phase,
            attempt.cleaned,
            path.display(),
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(250));
    }
}

// r[verify jobs.cpu-quota]
#[test]
#[ignore = "requires WRQ_E2E_CPU_QUOTA=1 and a disposable local rootless Podman host"]
fn e2e_four_busy_services_share_one_quota() {
    const QUOTA: u32 = 2;
    assert_eq!(std::env::var("WRQ_E2E_CPU_QUOTA").as_deref(), Ok("1"));
    assert_eq!(std::env::var("WRQ_E2E_DOCKER_READY").as_deref(), Ok("1"));
    let cpus = std::env::var("WRQ_E2E_QUOTA_CPUS").expect("WRQ_E2E_QUOTA_CPUS is required");
    let mut cpus: Vec<u32> = cpus.split(',').map(|cpu| cpu.parse().unwrap()).collect();
    cpus.sort_unstable();
    cpus.dedup();
    assert!(
        cpus.len() > QUOTA as usize,
        "test must not enforce the cap by cpuset alone"
    );
    let dir = scratch::Scratch::new();
    let tree = dir.path();
    let mut compose = String::from("services:\n  job:\n    depends_on: [db, cache, search]\n");
    let mut jobs = format!(
        "[jobs.work]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus={QUOTA}\nmemory='1g'\ntimeout='90s'\n",
    );
    for service in ["job", "db", "cache", "search"] {
        if service != "job" {
            use std::fmt::Write;
            writeln!(compose, "  {service}:").unwrap();
            writeln!(jobs, "[jobs.work.sidecars.{service}]").unwrap();
        }
        compose.push_str("    image: mirror.gcr.io/library/alpine:3.20\n    command: ['sh', '-c', 'while :; do :; done']\n");
    }
    fs::write(tree.join("compose.yml"), compose).unwrap();
    let file = JobFile::parse(&jobs).unwrap();
    let runner = Runner::new(tree.join("attempts"), RunnerConfig::default()).unwrap();
    let share = wrq_core::TestsShare {
        ids: cpus,
        cpus: QUOTA,
        lent: false,
    };
    let attempt = runner
        .start(RunRequest {
            id: "cpu-quota",
            tree,
            job: file.job("work").unwrap(),
            cpu_ids: &share.ids,
            tests_pool: Some(&share),
            args: &[],
            project: "e2e",
            worktree: "/e2e",
            owner: None,
        })
        .unwrap();
    struct Cleanup<'a>(&'a Runner);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.0.cancel("cpu-quota");
        }
    }
    let cleanup = Cleanup(&runner);
    assert_eq!(attempt.phase, Phase::Running, "{attempt:?}");
    let marker = fs::read_to_string(runner.directory("cpu-quota").join("cpu-quota-slice")).unwrap();
    let parent = marker.lines().nth(1).expect("quota pod cgroup parent");
    let path = workload_cgroup(&runner, Path::new(parent));
    let limit = fs::read_to_string(path.join("cpu.max")).unwrap();
    assert_eq!(limit.trim(), format!("{} 100000", QUOTA * 100_000));
    let throttled = cpu_counter(&path, "nr_throttled");
    let started = Instant::now();
    let usage = cpu_counter(&path, "usage_usec");
    // This owner-only proof needs 30 s to measure sustained use across many quota periods.
    wrq_runner::clock::sleep_blocking(Duration::from_secs(30));
    let consumed = cpu_counter(&path, "usage_usec") - usage;
    let elapsed = started.elapsed().as_micros();
    // The interval may straddle two partial quota periods, so check the long-window rate
    // with room for one additional 100 ms period; this is not a clamp of the measured use.
    let milli_cpus = u128::from(consumed) * 1_000 / elapsed;
    eprintln!("30 s aggregate: {milli_cpus} milli-CPUs (declared {QUOTA} CPUs)");
    assert!(u128::from(consumed) <= u128::from(QUOTA) * (elapsed + 100_000));
    assert!(
        cpu_counter(&path, "nr_throttled") > throttled,
        "the workload did not hit the parent quota"
    );
    drop(cleanup);
    assert_quota_retired(&runner, &path);
}
