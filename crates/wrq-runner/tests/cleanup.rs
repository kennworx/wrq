//! What a runner leaves of a job on the Docker host (the owner's line of 2026-11-19): nothing
//! labelled with a job survives its ending but the shared caches, and maintenance sweeps what an
//! ended or unknown job left 10 minutes after the job was last seen, never a running or frozen
//! job's objects. All on the fake Docker.
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{collections::BTreeMap, fs, time::Duration};
use wrq_core::{ContainerJob, JobFile};
use wrq_runner::{
    ContainerEngine as _, MockEngine, MockEngineGuard, Phase, RunRequest, Runner, RunnerConfig,
};

#[path = "support/scratch.rs"]
mod scratch;

const MINUTE: u64 = 60_000;

/// A job with a sidecar, a volume of its own run, a persistent cache (`cache`) and the host's
/// shared cargo registry, which wrq never labels.
const COMPOSE: &str = "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    volumes: ['scratch:/scratch', 'cache:/cache', 'registry:/registry']\n  db:\n    image: alpine:3.20\n    command: ['sleep', '300']\nvolumes:\n  scratch: {}\n  cache: {}\n  registry: {external: true, name: cargo-registry}\n";

/// The fake (first on `PATH`), a scratch directory with the compose tree, a runner and its job.
/// Bound in this order, the fake is dropped last and fails the test if anything is left.
fn host() -> (MockEngineGuard, scratch::Scratch, Runner, ContainerJob) {
    let fake = MockEngine::install();
    let dir = scratch::Scratch::new();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(dir.path().join("tree/compose.yml"), COMPOSE).unwrap();
    let text = "[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='32m'\ntimeout='300s'\ncommand=['sh','-c','true']\n";
    let mut job = JobFile::parse(text).unwrap().job("test").unwrap().clone();
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    job.volumes = vec!["cache".into()];
    fake.create_volume("cargo-registry", &BTreeMap::new(), Duration::from_secs(1))
        .unwrap();
    let config = RunnerConfig {
        host: format!(
            "cleanup-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    (fake, dir, runner, job)
}

fn start(dir: &scratch::Scratch, runner: &Runner, job: &ContainerJob, id: &str, script: &str) {
    let mut job = job.clone();
    job.command = vec!["sh".into(), "-c".into(), script.into()];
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
}

/// Poll until the attempt ends; on the fake that is a few polls at most.
fn finish(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    let mut attempt = runner.poll(id).unwrap();
    for _ in 0..100 {
        if attempt.phase == Phase::Ended {
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        attempt = runner.poll(id).unwrap();
    }
    assert_eq!(attempt.phase, Phase::Ended, "{id} did not end");
    attempt
}

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

/// Change the attempt's saved state.
fn edit_state(runner: &Runner, id: &str, change: impl FnOnce(&mut serde_json::Value)) {
    let mut state = serde_json::to_value(runner.attempt(id).unwrap()).unwrap();
    change(&mut state);
    let updated: wrq_runner::Attempt = serde_json::from_value(state).unwrap();
    runner.save_attempt(&updated).unwrap();
}

/// The labels of the volume `name`.
fn labels(fake: &MockEngine, _kind: &str, name: &str) -> serde_json::Value {
    let record = fake
        .inspect_volume(name, Duration::from_secs(1))
        .unwrap()
        .unwrap();
    record.get("Labels").cloned().unwrap_or_default()
}

/// Every container, network and volume the mock holds labelled `wrq.job=<id>`, as `kind name`.
fn labelled_with(fake: &MockEngine, id: &str) -> Vec<String> {
    let mut found = Vec::new();
    for item in fake.list_containers(true, Duration::from_secs(1)).unwrap() {
        if item
            .pointer("/Config/Labels/wrq.job")
            .and_then(serde_json::Value::as_str)
            == Some(id)
        {
            if let Some(cid) = item.get("Id").and_then(serde_json::Value::as_str) {
                found.push(format!("container {cid}"));
            }
        }
    }
    for item in fake.list_networks(Duration::from_secs(1)).unwrap() {
        if item
            .pointer("/Labels/wrq.job")
            .and_then(serde_json::Value::as_str)
            == Some(id)
        {
            if let Some(nid) = item.get("Id").and_then(serde_json::Value::as_str) {
                found.push(format!("network {nid}"));
            }
        }
    }
    for item in fake.list_volumes(Duration::from_secs(1)).unwrap() {
        if item
            .pointer("/Labels/wrq.job")
            .and_then(serde_json::Value::as_str)
            == Some(id)
        {
            if let Some(name) = item.get("Name").and_then(serde_json::Value::as_str) {
                found.push(format!("volume {name}"));
            }
        }
    }
    found
}

/// A volume labelled as the runner labels what it makes for the job `job`, created `age` ago.
fn leftover(fake: &MockEngine, runner: &Runner, name: &str, job: &str, age: u64) {
    let labels = BTreeMap::from([
        ("wrq.managed".to_owned(), "true".to_owned()),
        ("wrq.runner".to_owned(), runner.instance().to_owned()),
        ("wrq.host".to_owned(), runner.config().host.clone()),
        ("wrq.job".to_owned(), job.to_owned()),
        ("wrq.created".to_owned(), (now_ms() - age).to_string()),
    ]);
    fake.create_volume(name, &labels, Duration::from_secs(1))
        .unwrap();
}

fn volumes(fake: &MockEngine) -> Vec<String> {
    let mut names: Vec<String> = fake
        .list_volumes(Duration::from_secs(1))
        .unwrap()
        .into_iter()
        .filter_map(|v| {
            v.get("Name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    names.sort();
    names
}

/// End a job in each way a real job ends, and run `check` with the mock and the job's id after
/// each: passed, failed, cancelled, timeout, oom, and a crash found at the next start (a new
/// boot).
fn every_ending(check: impl Fn(&MockEngine, &str)) {
    let (fake, dir, mut runner, job) = host();
    for (id, script) in [
        ("passes", "true"),
        ("fails", "exit 3"),
        ("cancelled", "sleep 300"),
    ] {
        start(&dir, &runner, &job, id, script);
        if id == "cancelled" {
            runner.cancel(id).unwrap();
        }
        finish(&runner, id);
        check(&fake, id);
    }
    let mut timed = job.clone();
    timed.timeout = Duration::from_millis(1);
    start(&dir, &runner, &timed, "times-out", "sleep 300");
    assert_eq!(
        finish(&runner, "times-out").outcome,
        Some(wrq_runner::Outcome::Timeout)
    );
    check(&fake, "times-out");
    start(&dir, &runner, &job, "oom", "sleep 300");
    let project = runner.attempt("oom").unwrap().project_name;
    fake.kill_for_memory(&format!("{project}-job-1"));
    assert_eq!(
        finish(&runner, "oom").outcome,
        Some(wrq_runner::Outcome::Oom)
    );
    check(&fake, "oom");
    start(&dir, &runner, &job, "crash", "sleep 300");
    edit_state(&runner, "crash", |state| {
        state["boot_id"] = "an earlier boot".into();
    });
    runner = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    let crashed = runner.attempt("crash").unwrap();
    assert_eq!(crashed.phase, Phase::Ended);
    check(&fake, "crash");
}

// r[verify jobs.project-cleanup]
#[test]
fn a_job_that_ends_in_any_way_leaves_nothing_labelled_with_it() {
    every_ending(|fake, id| {
        let left: Vec<String> = labelled_with(fake, id)
            .into_iter()
            .filter(|object| object != "volume wrq-vol-test-cache")
            .collect();
        assert_eq!(left, Vec::<String>::new(), "left after {id} ended");
    });
}

// r[verify jobs.project-cleanup]
#[test]
fn the_shared_caches_survive_every_ending() {
    every_ending(|fake, id| {
        assert_eq!(
            labels(fake, "volume", "wrq-vol-test-cache")["wrq.persistent"],
            "true",
            "after {id}"
        );
        assert_eq!(
            labels(fake, "volume", "cargo-registry"),
            serde_json::json!({}),
            "the host's own cache is there, unlabelled, after {id}"
        );
    });
}

#[test]
fn a_volume_of_an_ended_job_is_swept_after_ten_minutes() {
    let (fake, dir, runner, job) = host();
    for id in ["long-ago", "just-now"] {
        start(&dir, &runner, &job, id, "true");
        finish(&runner, id);
    }
    edit_state(&runner, "long-ago", |state| {
        state["ended_at"] = wrq_core::UnixMillis::from_millis(now_ms() - 11 * MINUTE)
            .to_utc_text()
            .unwrap()
            .into();
    });
    leftover(&fake, &runner, "old", "long-ago", 11 * MINUTE);
    leftover(&fake, &runner, "young", "long-ago", 9 * MINUTE);
    leftover(&fake, &runner, "of-a-recent-end", "just-now", 11 * MINUTE);
    runner.maintain().unwrap();
    assert_eq!(
        volumes(&fake),
        [
            "cargo-registry",
            "of-a-recent-end",
            "wrq-vol-test-cache",
            "young"
        ],
        "only what is 10 minutes old, of a job that ended 10 minutes ago, is swept"
    );
}

#[test]
fn a_volume_of_an_unknown_job_is_swept_after_ten_minutes() {
    let (fake, _dir, runner, _job) = host();
    leftover(&fake, &runner, "old", "unknown", 11 * MINUTE);
    leftover(&fake, &runner, "young", "unknown", 9 * MINUTE);
    let foreign = BTreeMap::from([
        ("wrq.runner".to_owned(), "another".to_owned()),
        ("wrq.job".to_owned(), "unknown".to_owned()),
        ("wrq.created".to_owned(), "1".to_owned()),
    ]);
    fake.create_volume("another-runners", &foreign, Duration::from_secs(1))
        .unwrap();
    runner.maintain().unwrap();
    assert_eq!(
        volumes(&fake),
        ["another-runners", "cargo-registry", "young"]
    );
}

#[test]
fn a_running_or_paused_jobs_objects_are_never_swept() {
    let (fake, dir, runner, job) = host();
    for id in ["running", "frozen"] {
        start(&dir, &runner, &job, id, "sleep 300");
        leftover(&fake, &runner, &format!("{id}-old"), id, 60 * MINUTE);
    }
    runner.set_frozen("frozen", true).unwrap();
    let before = [
        labelled_with(&fake, "running"),
        labelled_with(&fake, "frozen"),
    ];
    runner.maintain().unwrap();
    assert_eq!(
        [
            labelled_with(&fake, "running"),
            labelled_with(&fake, "frozen")
        ],
        before
    );
    for id in ["running", "frozen"] {
        assert_eq!(runner.attempt(id).unwrap().phase, Phase::Running);
        runner.cancel(id).unwrap();
        finish(&runner, id);
    }
}
