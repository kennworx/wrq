//! What the polls of one round ask of Docker: a round lists and inspects the runner's
//! containers once, however many jobs it polls, and asks for no `docker stats`: the usage is
//! sampled apart and read from the containers' cgroups, with no `docker stats` call at
//! all. All on the fake Docker.
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::fs;
use wrq_core::{ContainerJob, JobFile};
use wrq_runner::{
    ContainerEngine as _, MockEngine, MockEngineGuard, Phase, RunRequest, Runner, RunnerConfig,
};

#[path = "support/scratch.rs"]
mod scratch;

const MIB: u64 = 1 << 20;

const COMPOSE: &str = "services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n";

/// A runner for the jobs of [`start`], on a fake Docker.
fn runner() -> (MockEngineGuard, scratch::Scratch, Runner) {
    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(dir.path().join("tree/compose.yml"), COMPOSE).unwrap();
    let config = RunnerConfig {
        host: format!(
            "round-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    (fake, dir, runner)
}

/// Start job `id`, running in a container of its own; the container's name.
fn start(runner: &Runner, dir: &scratch::Scratch, id: &str) -> String {
    let text = "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='300s'\ncommand=['sleep','300']\n";
    let job: ContainerJob = JobFile::parse(text).unwrap().job("test").unwrap().clone();
    let attempt = runner
        .start(RunRequest {
            id,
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
    format!("{}-job-1", attempt.project_name)
}

/// How many calls the fake has been asked whose words start with `prefix`.
fn calls(fake: &MockEngine, prefix: &str) -> usize {
    fake.calls()
        .iter()
        .filter(|call| call.starts_with(prefix))
        .count()
}

#[test]
fn three_jobs_polled_in_one_round_cost_one_listing_and_one_inspection_and_a_sample_no_stats_call() {
    let (fake, dir, runner) = runner();
    let ids = ["one", "two", "three"];
    for (index, id) in ids.iter().enumerate() {
        let container = start(&runner, &dir, id);
        fake.set_memory_use(&container, (index as u64 + 1) * MIB);
    }
    runner.sample_stats();
    assert_eq!(calls(&fake, "stats"), 0, "a sample reads cgroups");
    let (lists, inspects, stats) = (
        calls(&fake, "list_containers"),
        calls(&fake, "inspect"),
        calls(&fake, "stats"),
    );
    let round = runner.round();
    let used: Vec<u64> = ids
        .iter()
        .map(|id| runner.poll_in(id, &round).unwrap().usage.memory)
        .collect();
    assert_eq!(used, [MIB, 2 * MIB, 3 * MIB], "each job has its own usage");
    assert_eq!(calls(&fake, "list_containers") - lists, 1);
    assert_eq!(calls(&fake, "inspect") - inspects, 3);
    assert_eq!(
        calls(&fake, "stats") - stats,
        0,
        "a poll never asks for stats"
    );
    // A round of its own for each makes the calls again.
    runner.poll_in("one", &runner.round()).unwrap();
    assert_eq!(calls(&fake, "stats") - stats, 0);
    for id in ids {
        runner.cancel(id).unwrap();
    }
}

#[test]
fn a_job_the_round_was_read_before_lists_its_containers_itself_and_takes_the_usage_sampled() {
    let (fake, dir, runner) = runner();
    let one = start(&runner, &dir, "one");
    fake.set_memory_use(&one, MIB);
    runner.sample_stats();
    let round = runner.round();
    assert_eq!(runner.poll_in("one", &round).unwrap().usage.memory, MIB);
    // `two` began after the round was read: the round holds none of its containers, so its poll
    // lists them with calls of its own; its usage is what the next sample took.
    let two = start(&runner, &dir, "two");
    fake.set_memory_use(&two, 2 * MIB);
    let inspects = calls(&fake, "inspect");
    assert_eq!(runner.poll_in("two", &round).unwrap().usage.memory, 0);
    runner.sample_stats();
    assert_eq!(runner.poll_in("two", &round).unwrap().usage.memory, 2 * MIB);
    assert!(calls(&fake, "inspect") > inspects);
    assert_eq!(calls(&fake, "stats"), 0);
    runner.cancel("one").unwrap();
    runner.cancel("two").unwrap();
}

#[test]
fn a_job_whose_container_is_gone_ends_while_the_other_jobs_of_its_round_run_on() {
    let (fake, dir, runner) = runner();
    let _one = start(&runner, &dir, "one");
    let two = start(&runner, &dir, "two");
    fake.remove_container(&two, true, false, std::time::Duration::from_secs(1))
        .unwrap();
    let round = runner.round();
    let gone = runner.poll_in("two", &round).unwrap();
    assert_eq!(gone.phase, Phase::Ended, "{:?}", gone.outcome);
    assert_eq!(runner.poll_in("one", &round).unwrap().phase, Phase::Running);
    runner.cancel("one").unwrap();
}

#[test]
fn a_sample_lists_the_running_containers_and_inspects_none() {
    let (fake, dir, runner) = runner();
    runner.sample_stats();
    assert_eq!(calls(&fake, "stats"), 0, "nothing runs, nothing is asked");
    let one = start(&runner, &dir, "one");
    fake.set_memory_use(&one, MIB);
    let (lists, inspects) = (calls(&fake, "list_containers"), calls(&fake, "inspect"));
    runner.sample_stats();
    assert_eq!(calls(&fake, "list_containers") - lists, 1);
    assert_eq!(calls(&fake, "inspect") - inspects, 0);
    let listing = fake
        .calls()
        .into_iter()
        .rfind(|call| call.starts_with("list_containers"))
        .unwrap();
    assert_eq!(
        listing, "list_containers all=false",
        "the running containers only"
    );
    runner.cancel("one").unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_jobs_cpu_is_the_rate_of_its_cgroups_cpu_time_between_two_samples_and_its_peak_is_kept() {
    let (fake, dir, runner) = runner();
    let one = start(&runner, &dir, "one");
    fake.set_cpu_usec(&one, 1_000);
    fake.set_memory_use(&one, MIB);
    runner.sample_stats();
    assert_eq!(
        runner.poll("one").unwrap().usage.cpu_millis,
        0,
        "one reading is no rate"
    );
    wrq_runner::clock::record_off_runtime_advance(std::time::Duration::from_millis(50));
    tokio::time::advance(std::time::Duration::from_millis(50)).await;
    fake.set_cpu_usec(&one, 10_001_000);
    runner.sample_stats();
    let busy = runner.poll("one").unwrap().usage;
    assert!(
        busy.cpu_millis > 1_000,
        "{busy:?}: ten CPU-seconds in well under a second"
    );
    wrq_runner::clock::record_off_runtime_advance(std::time::Duration::from_millis(50));
    tokio::time::advance(std::time::Duration::from_millis(50)).await;
    runner.sample_stats();
    let idle = runner.poll("one").unwrap().usage;
    assert_eq!(idle.cpu_millis, 0, "no CPU time since");
    assert_eq!(idle.peak_cpu_millis, busy.cpu_millis);
    runner.cancel("one").unwrap();
}
