//! One memory quota for all the containers of a job: each container is held at the quota by
//! the kernel, and the runner ends the job out of memory when the containers together pass it,
//! naming the quota and the largest service. All on the fake Docker.
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{fs, time::Duration};
use wrq_core::{ContainerJob, JobFile};
use wrq_runner::{
    Attempt, MockEngine, MockEngineGuard, Outcome, Phase, RunRequest, Runner, RunnerConfig,
};

#[path = "support/scratch.rs"]
mod scratch;

const MIB: u64 = 1 << 20;

const COMPOSE: &str = "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    command: ['sleep', '300']\n  db:\n    image: alpine:3.20\n    command: ['sleep', '300']\n";

/// A job with a 32 MiB quota and a sidecar that declares nothing, started and running.
fn running() -> (MockEngineGuard, scratch::Scratch, Runner, String) {
    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(dir.path().join("tree/compose.yml"), COMPOSE).unwrap();
    let text = "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='300s'\ncommand=['sleep','300']\n";
    let mut job: ContainerJob = JobFile::parse(text).unwrap().job("test").unwrap().clone();
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    let config = RunnerConfig {
        host: format!(
            "quota-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "quota",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running, "{:?}", attempt.outcome);
    (fake, dir, runner, attempt.project_name)
}

fn finish(runner: &Runner) -> Attempt {
    runner.sample_stats();
    let mut attempt = runner.poll("quota").unwrap();
    for _ in 0..100 {
        if attempt.phase == Phase::Ended {
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        runner.sample_stats();
        attempt = runner.poll("quota").unwrap();
    }
    assert_eq!(attempt.phase, Phase::Ended, "the job did not end");
    attempt
}

fn set_memory(fake: &MockEngine, project: &str, service: &str, mib: u64) {
    fake.set_memory_use(&format!("{project}-{service}-1"), mib * MIB);
    let group = fs::read_dir(fake.cgroup_root().join("system.slice"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            fs::read_to_string(path.join("memory.current"))
                .is_ok_and(|text| text.trim() == (mib * MIB).to_string())
        })
        .unwrap();
    fs::write(
        group.join("memory.stat"),
        format!(
            "anon {}\nfile {}\nactive_file 0\ninactive_file 0\n",
            (mib - 2) * MIB,
            2 * MIB
        ),
    )
    .unwrap();
}

// r[verify jobs.memory-quota]
#[test]
fn two_containers_each_below_the_quota_and_above_it_together_end_the_job_out_of_memory() {
    let (fake, _dir, runner, project) = running();
    set_memory(&fake, &project, "job", 12);
    set_memory(&fake, &project, "db", 24);
    let ended = finish(&runner);
    assert_eq!(ended.outcome, Some(Outcome::Oom));
    assert_eq!(
        ended.oom_reason.as_deref(),
        Some("the job passed its memory quota of 32 MiB (36 MiB counted (includes fallback usage); file cache unavailable; largest: `db`, 24 MiB; containers: `db` 24 MiB (anon 22 MiB, file 2 MiB, current 24 MiB), `job` 12 MiB (anon 10 MiB, file 2 MiB, current 12 MiB))")
    );
    assert_eq!(
        runner.attempt("quota").unwrap().oom_reason,
        ended.oom_reason
    );
    assert_eq!(ended.usage.peak_memory, 36 * MIB);
}

// r[verify jobs.memory-quota]
#[test]
fn containers_within_the_quota_between_them_keep_running() {
    let (fake, _dir, runner, project) = running();
    fake.set_memory_use(&format!("{project}-job-1"), 12 * MIB);
    fake.set_memory_use(&format!("{project}-db-1"), 20 * MIB);
    runner.sample_stats();
    let polled = runner.poll("quota").unwrap();
    assert_eq!(polled.phase, Phase::Running);
    assert_eq!(polled.usage.memory, 32 * MIB);
    assert_eq!(polled.oom_reason, None);
    let ended = runner.cancel("quota").unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Cancelled));
}

// r[verify jobs.memory-quota]
#[test]
fn clean_cache_does_not_stop_a_job_but_anon_does() {
    let (fake, _dir, runner, project) = running();
    for service in ["job", "db"] {
        fake.set_memory_use(&format!("{project}-{service}-1"), 24 * MIB);
    }
    let groups: Vec<_> = fs::read_dir(fake.cgroup_root().join("system.slice"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(groups.len(), 2);
    let stat = |anon| {
        format!("anon {anon}\nshmem 0\nkernel 0\nslab_reclaimable 0\nfile_dirty 0\nfile_writeback 0\nfile {}\ninactive_file {}\nactive_file {}\n", 16 * MIB, 4 * MIB, 16 * MIB)
    };
    for group in &groups {
        fs::write(group.join("memory.stat"), stat(4 * MIB)).unwrap();
    }
    runner.sample_stats();
    assert_eq!(runner.poll("quota").unwrap().phase, Phase::Running);
    assert_eq!(runner.poll("quota").unwrap().oom_reason, None);
    fs::write(groups[0].join("memory.stat"), stat(30 * MIB)).unwrap();
    let ended = finish(&runner);
    assert_eq!(ended.outcome, Some(Outcome::Oom));
    let reason = ended.oom_reason.unwrap();
    assert!(reason.contains("34 MiB counted"), "{reason}");
    assert!(reason.contains("32 MiB file cache not counted"), "{reason}");
}

#[test]
fn a_container_the_kernel_kills_reports_the_last_available_container_readings() {
    let (fake, _dir, runner, project) = running();
    for (service, mib) in [("job", 12), ("db", 20)] {
        set_memory(&fake, &project, service, mib);
    }
    runner.sample_stats();
    runner.poll("quota").unwrap();
    fake.kill_for_memory(&format!("{project}-db-1"));
    let ended = finish(&runner);
    assert_eq!(ended.outcome, Some(Outcome::Oom));
    assert_eq!(
        ended.oom_reason.as_deref(),
        Some("kernel OOM; last sampled container memory: `db` (anon 18 MiB, file 2 MiB, current 20 MiB), `job` (anon 10 MiB, file 2 MiB, current 12 MiB)")
    );
}
