use crate::cpuset::move_ids;
use crate::engine::container_engine::ContainerEngine as _;
use crate::{runner::Result, Error, MockEngine};

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn run(
    names: &[&str],
    failing: &[&str],
    state: Result<Option<String>>,
) -> (Result<()>, Vec<String>) {
    let mut moved = Vec::new();
    let mut state = Some(state);
    let result = move_ids(
        &ids(names),
        "4-7",
        &mut |id, _| {
            if failing.contains(&id) {
                return Err(Error::Docker(format!("update {id}")));
            }
            moved.push(id.to_owned());
            Ok(())
        },
        &mut |_| state.take().unwrap_or(Ok(Some("running".into()))),
    );
    (result, moved)
}

#[test]
fn incomplete_placement_cannot_confirm_a_remote_sample_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    crate::cpuset::save_applied_placement(dir.path(), 3, &[9, 8], true).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("placement.sqlite")).unwrap();
    db.execute("DELETE FROM placement_cpus WHERE position=1", [])
        .unwrap();
    assert!(crate::Runner::remote_sample_pool(dir.path()).is_err());
}

#[test]
fn every_container_is_moved() {
    let (result, moved) = run(&["a", "b"], &[], Ok(None));
    assert!(result.is_ok());
    assert_eq!(moved, ["a", "b"]);
}

#[test]
fn a_container_that_vanished_or_exited_counts_as_moved() {
    for state in [None, Some("exited".to_owned()), Some("dead".to_owned())] {
        let (result, moved) = run(&["a", "b"], &["a"], Ok(state.clone()));
        assert!(result.is_ok(), "{state:?}");
        assert_eq!(moved, ["b"]);
    }
}

#[test]
fn a_failed_update_of_a_live_container_fails_but_the_rest_move() {
    let (result, moved) = run(&["a", "b"], &["a"], Ok(Some("running".into())));
    assert!(result.unwrap_err().to_string().contains("container a"));
    assert_eq!(moved, ["b"]);
}

#[test]
fn an_unknown_state_after_a_failed_update_fails() {
    let (result, _) = run(&["a"], &["a"], Err(Error::Docker("no answer".into())));
    let text = result.unwrap_err().to_string();
    assert!(
        text.contains("update a") && text.contains("no answer"),
        "{text}"
    );
}

fn create(engine: &MockEngine, name: &str, labels: &[&str]) {
    let label_map: serde_json::Map<String, serde_json::Value> = labels
        .iter()
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), serde_json::Value::String(v.to_owned())))
        .collect();
    let inspect = serde_json::json!({
        "Id": name,
        "Name": format!("/{name}"),
        "State": {
            "Running": true,
            "Status": "running",
            "FinishedAt": "",
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": ""
        },
        "Config": { "Labels": label_map, "WorkingDir": "" },
        "HostConfig": { "CpusetCpus": "8-9" }
    });
    engine.insert_container(name, serde_json::to_vec(&inspect).unwrap(), 0);
}

fn cpuset(engine: &MockEngine, name: &str) -> String {
    let bytes = engine
        .inspect_container(name, std::time::Duration::from_secs(1))
        .unwrap()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    value["HostConfig"]["CpusetCpus"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn every_container_of_a_job_moves_and_other_jobs_stay() {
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
    let owned = |job: &str, component: &str| {
        vec![
            "wrq.managed=true".to_owned(),
            format!("wrq.component={component}"),
            format!("wrq.job={job}"),
            format!("wrq.runner={}", runner.instance()),
            "wrq.host=host".to_owned(),
        ]
    };
    for (name, job, component) in [
        ("main", "attempt", "job"),
        ("side", "attempt", "job"),
        ("other", "other", "job"),
    ] {
        let labels = owned(job, component);
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        create(&engine, name, &labels);
    }
    runner.set_cpuset("attempt", "4-7").unwrap();
    for (name, expected) in [("main", "4-7"), ("side", "4-7"), ("other", "8-9")] {
        assert_eq!(cpuset(&engine, name), expected, "{name}");
    }
    runner.set_cpuset("missing", "1").unwrap();
}

#[test]
fn a_missing_container_fails_its_update_and_has_no_state() {
    let _engine = MockEngine::install();
    assert_eq!(crate::cpuset::state_of("missing").unwrap(), None);
    crate::cpuset::update_one("missing", "1").unwrap_err();
    // The state decides: a vanished container counts as moved.
    move_ids(
        &ids(&["missing"]),
        "1",
        &mut crate::cpuset::update_one,
        &mut crate::cpuset::state_of,
    )
    .unwrap();
}
