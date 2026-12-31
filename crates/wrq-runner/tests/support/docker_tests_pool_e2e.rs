//! The tests pool on a real Docker: a pool job gets the pool's cpuset and a hard CPU
//! quota; a job with exclusive ids (as TLA and Quint get) keeps those ids.
//!
//! This proof is in the `e2e` set, is `#[ignore]`d, and needs a **local** Docker
//! with at least 4 CPUs and cgroup v2. Run it by hand on a dedicated test host:
//!
//! ```text
//! just e2e --run-ignored only -E 'test(docker_tests_pool)'
//! ```
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{fs, time::Duration};
use wrq_core::{JobFile, TestsShare};
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

use super::{scratch, wait};

/// Wider than the two-CPU quota and disjoint from the pinned job on CPU 0.
const POOL_SIZE: u32 = 3;

/// What a job that only reads its settings prints.
const SETTINGS: &str = "echo \"cpuset=$(cat /sys/fs/cgroup/cpuset.cpus.effective)\"; \
    echo \"max=$(cat /sys/fs/cgroup/cpu.max)\"";

#[path = "e2e_guard.rs"]
mod guard;

fn poll_patiently(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    wait::patiently(&format!("a docker reply while polling {id}"), || {
        wait::busy_host(runner.poll(id))
    })
}

/// A job that declares `cpus` and runs `script`, with its own runner (a host name of its own).
struct Fixture {
    dir: scratch::Scratch,
    runner: Runner,
    job: wrq_core::ContainerJob,
}

impl Fixture {
    fn new(cpus: u32, script: &str) -> Self {
        let dir = scratch::Scratch::new();
        fs::create_dir(dir.path().join("tree")).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n",
        )
        .unwrap();
        let text = format!(
            "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus={cpus}\nmemory='64m'\ntimeout='300s'\ncommand=['sh','-c',{}]\n",
            serde_json::to_string(script).unwrap()
        );
        let job = JobFile::parse(&text).unwrap().job("test").unwrap().clone();
        let config = RunnerConfig {
            host: format!("pool-{}", dir.path().file_name().unwrap().to_string_lossy()),
            stop_grace: Duration::from_secs(1),
            ..RunnerConfig::default()
        };
        let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
        Self { dir, runner, job }
    }

    /// Start it with `ids` of its own, or as a share of the pool.
    fn start(&self, ids: &[u32], share: Option<&TestsShare>) {
        self.runner
            .start(RunRequest {
                id: "pool",
                tree: &self.dir.path().join("tree"),
                job: &self.job,
                cpu_ids: ids,
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: share,
            })
            .unwrap();
    }

    /// Wait for the job to end, and read what it printed as `key=value` lines.
    fn finish(&self) -> Vec<(String, String)> {
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        loop {
            let attempt = poll_patiently(&self.runner, "pool");
            if attempt.phase == Phase::Ended {
                assert_eq!(attempt.outcome, Some(Outcome::Passed), "{attempt:?}");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the job did not end");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
        self.runner
            .logs("pool")
            .unwrap()
            .iter()
            .filter_map(|line| line.text.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
            .collect()
    }
}

fn get<'a>(printed: &'a [(String, String)], key: &str) -> &'a str {
    printed
        .iter()
        .find(|(name, _)| name == key)
        .unwrap_or_else(|| panic!("the job printed no {key}: {printed:?}"))
        .1
        .as_str()
}

/// The pool: the machine's top `POOL_SIZE` CPU ids, as a share of `cpus` declared CPUs.
fn pool(cpus: u32) -> (TestsShare, String) {
    // Docker Desktop's VM can have fewer CPUs than the machine running this test.
    let info = wrq_runner::active_engine()
        .expect("local Docker socket")
        .daemon_info(Duration::from_secs(5))
        .unwrap();
    let machine = u32::try_from(info["NCPU"].as_u64().unwrap()).unwrap();
    assert!(
        machine > POOL_SIZE,
        "Docker needs {POOL_SIZE} CPUs besides CPU 0"
    );
    let ids: Vec<u32> = (machine - POOL_SIZE..machine).collect();
    let text = format!("{}-{}", ids[0], ids[ids.len() - 1]);
    (
        TestsShare {
            ids,
            cpus,
            lent: false,
        },
        text,
    )
}

#[test]
#[ignore = "requires a local Docker on cgroup v2 with at least 4 CPUs"]
fn docker_tests_pool_gives_the_pool_cpuset_and_hard_quota() {
    if !guard::allowed() {
        return;
    }
    let (share, cpuset) = pool(2);
    let job = Fixture::new(2, SETTINGS);
    job.start(&[], Some(&share));
    let printed = job.finish();
    assert_eq!(get(&printed, "cpuset"), cpuset);
    assert_eq!(get(&printed, "max"), "200000 100000", "{printed:?}");
    let pinned = Fixture::new(1, SETTINGS);
    pinned.start(&[0], None);
    assert_eq!(get(&pinned.finish(), "cpuset"), "0");
}
