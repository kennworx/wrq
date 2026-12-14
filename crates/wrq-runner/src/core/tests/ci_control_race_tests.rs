use crate::ci_control::{CiContainerControl, ForgejoControl};
use crate::engine::container_engine::ContainerEngine as _;
use crate::MockEngine;

fn insert_task(engine: &MockEngine, name: &str, status: &str, running: bool) -> String {
    let inspect = serde_json::json!({
        "Id": name,
        "Name": format!("/{name}"),
        "State": {
            "Running": running,
            "Paused": false,
            "Status": status,
            "FinishedAt": "",
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": ""
        },
        "Config": {
            "Labels": {
                "wrq.managed": "true",
                "wrq.component": "ci-task",
                "wrq.job": "job",
                "wrq.runner": "runner",
                "wrq.host": "host"
            },
            "WorkingDir": ""
        },
        "HostConfig": {},
        "NetworkSettings": { "Networks": {} }
    });
    engine.insert_container(name, serde_json::to_vec(&inspect).unwrap(), 0);
    name.to_owned()
}

fn task(engine: &MockEngine, name: &str) -> String {
    let id = insert_task(engine, name, "running", true);
    engine.join_network(name, "test-network", &[]);
    id
}

fn status_of(engine: &MockEngine, name: &str) -> String {
    let bytes = engine
        .inspect_container(name, std::time::Duration::from_secs(1))
        .unwrap()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    value["State"]["Status"].as_str().unwrap().to_owned()
}

#[test]
fn ci_control_skips_exited_and_created_containers() {
    let engine = MockEngine::install();
    task(&engine, "live");
    task(&engine, "exited");
    engine.kill_for_memory("exited");
    insert_task(&engine, "created", "created", false);
    let control = ForgejoControl::new("runner", "host");
    control.freeze("job").unwrap();
    control.freeze("job").unwrap();
    control.unfreeze("job").unwrap();
    control.unfreeze("job").unwrap();
}

#[test]
fn ci_control_accepts_a_container_that_exits_during_freeze() {
    let engine = MockEngine::install();
    let id = task(&engine, "exiting");
    engine.set_exit_on_pause(Some(&id));
    let result = ForgejoControl::new("runner", "host").freeze("job");
    engine.set_exit_on_pause(None);
    result.unwrap();
    assert_eq!(status_of(&engine, "exiting"), "exited");
}

#[test]
fn ci_control_rolls_back_a_partial_freeze_failure() {
    let engine = MockEngine::install();
    let a = task(&engine, "first");
    let b = task(&engine, "second");
    let first = a.clone().min(b.clone());
    let last = a.max(b);
    engine.set_fail_after_pause(Some(&first));
    engine.set_fail_pause(Some(&last));
    let control = ForgejoControl::new("runner", "host");
    let result = control.freeze("job");
    engine.set_fail_pause(None);
    engine.set_fail_after_pause(None);
    assert!(result.is_err());
    for name in ["first", "second"] {
        assert_eq!(status_of(&engine, name), "running");
    }
    control.freeze("job").unwrap();
    engine.set_fail_unpause(Some(&last));
    let result = control.unfreeze("job");
    engine.set_fail_unpause(None);
    assert!(result.is_err());
    for name in ["first", "second"] {
        assert_eq!(status_of(&engine, name), "paused");
    }
    control.unfreeze("job").unwrap();
    engine.set_fail_pause(Some(&last));
    engine.set_fail_unpause(Some(&first));
    let error = control.freeze("job").unwrap_err().to_string();
    engine.set_fail_pause(None);
    engine.set_fail_unpause(None);
    assert!(error.contains("rollback failed"), "{error}");
    control.unfreeze("job").unwrap();
    for name in ["first", "second"] {
        assert_eq!(status_of(&engine, name), "running");
    }
}
