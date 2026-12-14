//! Kernel-backed proof; run against a disposable local rootless Podman with the helper installed.
#![expect(clippy::unwrap_used, reason = "fixture failures carry their call site")]

use std::{
    fs,
    path::Path,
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

fn assert_workload_placement(runner: &Runner, cgroup: &Path) {
    let ids = runner.resources("cpu-quota").unwrap();
    let inspect = Command::new("docker")
        .arg("inspect")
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
        assert!(
            Path::new(path).starts_with(cgroup),
            "{service} ({pid}) is outside {cgroup:?}: {path}"
        );
        eprintln!("{service}: PID {pid}, cgroup {path}");
    }
    eprintln!("All workload PIDs are under {}", cgroup.display());
    services.sort_unstable();
    assert_eq!(services, ["cache", "db", "job", "search"]);
}

fn assert_quota_retired(runner: &Runner, path: &Path) {
    // Allow the runner's full 60 s backoff plus time for a helper reply.
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let attempt = runner.poll("cpu-quota").unwrap();
        runner.reap_cpu_quotas();
        let slice_exists = path.try_exists().unwrap();
        if attempt.cleaned && !slice_exists {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "quota cleanup did not finish: phase={:?}, cleaned={}, slice_exists={slice_exists}, path={}",
            attempt.phase,
            attempt.cleaned,
            path.display(),
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(250));
    }
}

#[test]
#[ignore = "requires WRQ_E2E_CPU_QUOTA=1 and a disposable local rootless Podman host"]
fn e2e_four_busy_services_share_eight_cpus() {
    let Some(enabled) = std::env::var_os("WRQ_E2E_CPU_QUOTA") else {
        eprintln!("skip: set WRQ_E2E_CPU_QUOTA=1 to run the Podman CPU quota proof");
        return;
    };
    assert_eq!(enabled, "1", "WRQ_E2E_CPU_QUOTA must be 1");
    assert_eq!(std::env::var("WRQ_E2E_DOCKER_READY").as_deref(), Ok("1"));
    let cpus = std::env::var("WRQ_E2E_QUOTA_CPUS").expect("WRQ_E2E_QUOTA_CPUS is required");
    let mut cpus: Vec<u32> = cpus.split(',').map(|cpu| cpu.parse().unwrap()).collect();
    cpus.sort_unstable();
    cpus.dedup();
    assert!(
        cpus.len() > 8,
        "test must not enforce the cap by cpuset alone"
    );
    let dir = scratch::Scratch::new();
    let tree = dir.path();
    let mut compose = String::from("services:\n  job:\n    depends_on: [db, cache, search]\n");
    let mut jobs = String::from(
        "[jobs.work]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=8\nmemory='1g'\ntimeout='90s'\n",
    );
    for service in ["job", "db", "cache", "search"] {
        if service != "job" {
            use std::fmt::Write;
            writeln!(compose, "  {service}:").unwrap();
            writeln!(jobs, "[jobs.work.sidecars.{service}]").unwrap();
        }
        compose.push_str("    image: mirror.gcr.io/library/alpine:3.20\n    command: ['sh', '-c', 'for i in 1 2 3 4 5 6 7 8; do (while :; do :; done) & done; wait']\n");
    }
    fs::write(tree.join("compose.yml"), compose).unwrap();
    let file = JobFile::parse(&jobs).unwrap();
    let runner = Runner::new(tree.join("attempts"), RunnerConfig::default()).unwrap();
    let share = wrq_core::TestsShare {
        ids: cpus,
        cpus: 8,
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
    let slice = fs::read_to_string(runner.directory("cpu-quota").join("cpu-quota-slice")).unwrap();
    let output = Command::new("systemctl")
        .args(["--user", "show", "--value", "-p", "ControlGroup", &slice])
        .output()
        .unwrap();
    assert!(output.status.success());
    let group = String::from_utf8(output.stdout).unwrap();
    let group = Path::new(group.trim());
    assert!(group.is_absolute() && group.file_name() == Some(slice.as_ref()));
    assert_workload_placement(&runner, group);
    let path = Path::new("/sys/fs/cgroup").join(group.strip_prefix("/").unwrap());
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
    eprintln!("30 s aggregate: {milli_cpus} milli-CPUs (declared 8000)");
    assert!(u128::from(consumed) <= 8 * (elapsed + 100_000));
    assert!(
        cpu_counter(&path, "nr_throttled") > throttled,
        "the workload did not hit the parent quota"
    );
    drop(cleanup);
    assert_quota_retired(&runner, &path);
}
