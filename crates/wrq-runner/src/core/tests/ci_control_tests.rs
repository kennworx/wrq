use crate::ci_control::{CiContainerControl, ForgejoControl};
use crate::engine::container_engine::ContainerEngine as _;
use crate::MockEngine;

fn insert_ci_task(engine: &MockEngine, name: &str, job: &str, runner: &str, host: &str) {
    let inspect = serde_json::json!({
        "Id": name,
        "Name": format!("/{name}"),
        "State": {
            "Running": true,
            "Paused": false,
            "Status": "running",
            "FinishedAt": "",
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": ""
        },
        "Config": {
            "Labels": {
                "wrq.managed": "true",
                "wrq.component": "ci-task",
                "wrq.job": job,
                "wrq.runner": runner,
                "wrq.host": host
            },
            "WorkingDir": ""
        },
        "HostConfig": {
            "CpusetCpus": "",
            "NanoCpus": 0
        },
        "NetworkSettings": { "Networks": {} }
    });
    engine.insert_container(name, serde_json::to_vec(&inspect).unwrap(), 0);
}

fn inspect_one(engine: &MockEngine, name: &str) -> serde_json::Value {
    let bytes = engine
        .inspect_container(name, std::time::Duration::from_secs(1))
        .unwrap()
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

// r[verify ci.live-placement]
#[test]
fn cpuset_update_keeps_ci_container_quota() {
    let engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(
        dir.path().to_path_buf(),
        crate::RunnerConfig {
            host: "host".into(),
            ..Default::default()
        },
    )
    .unwrap();
    insert_ci_task(&engine, "first", "job", runner.instance(), "host");
    let control = ForgejoControl::new(runner.instance(), "host");
    control.update("job", "1-3", 2).unwrap();
    control.update_cpuset("job", "4-5").unwrap();
    let value = inspect_one(&engine, "first");
    assert_eq!(value["HostConfig"]["CpusetCpus"], "4-5");
    assert_eq!(value["HostConfig"]["NanoCpus"], 2_000_000_000_u64);
}

// r[verify ci.task-control]
// r[verify ci.task-sampling]
#[test]
fn control_reaches_every_labelled_container_and_ignores_other_jobs() {
    let engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::RunnerConfig {
        host: "host".into(),
        ..Default::default()
    };
    let runner = crate::Runner::open(dir.path().to_path_buf(), config).unwrap();
    for (name, job) in [("first", "job"), ("second", "job"), ("other", "other")] {
        insert_ci_task(&engine, name, job, runner.instance(), "host");
        engine.join_network(name, "test-network", &[]);
        engine.set_memory_use(name, 12345);
    }
    let control = ForgejoControl::new(runner.instance(), "host");
    control.update("job", "1-3", 2).unwrap();
    control.freeze("job").unwrap();
    control.unfreeze("job").unwrap();
    control.update("missing", "1-3", 2).unwrap();
    control.freeze("missing").unwrap();
    control.unfreeze("missing").unwrap();
    engine.set_cpu_usec("first", 100_000);
    runner.keep_sample_pool("job", true);
    runner.sample_stats();
    runner
        .move_sample_pool("job", false, || control.update_cpuset("job", "1-3"))
        .unwrap();
    engine.set_cpu_usec("first", 1_000_000);
    runner.sample_stats();
    runner.sampled.samples.finish_job("job");
    let samples = runner.take_samples("job");
    assert!(samples
        .iter()
        .any(|sample| sample.pool.as_deref() == Some("lent")));
    assert!(samples
        .iter()
        .any(|sample| sample.pool.is_none() && sample.cpu_usage > 0));
    assert!(!samples
        .iter()
        .any(|sample| sample.pool.as_deref() == Some("tests")));
    let readings = control.sample("job", &runner).unwrap();
    assert_eq!(readings.len(), 2);
    assert!(readings.iter().all(|(_, reading)| reading.memory == 12345));
    assert_eq!(control.sample("missing", &runner).unwrap(), vec![]);
    let calls = engine.calls().join("\n");
    for name in ["first", "second", "other"] {
        let value = inspect_one(&engine, name);
        let id = value["Id"].as_str().unwrap();
        for operation in ["update", "pause", "unpause"] {
            assert_eq!(
                calls
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some(operation)
                        && line.contains(id)),
                name != "other",
                "{operation} {name}: {calls}"
            );
        }
        if name != "other" {
            assert_eq!(value["HostConfig"]["CpusetCpus"], "1-3");
            assert_eq!(value["HostConfig"]["NanoCpus"], 2_000_000_000_u64);
        }
    }
}
