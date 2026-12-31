use crate::history::write_runs;
use wrq_manager::RunList;

fn list() -> RunList {
    serde_json::from_value(serde_json::json!({
        "key": {"project": "p", "job": "model", "configuration": "Spec.cfg"},
        "reference": {"spec_hash": "s2", "config_hash": null},
        "runs": [
            run("b", "Timeout", false, "tlc", false, 4000),
            run("a", "Passed", true, "tlx", true, 2500),
        ]
    }))
    .unwrap()
}

fn run(
    id: &str,
    outcome: &str,
    complete: bool,
    engine: &str,
    comparable: bool,
    running_ms: u64,
) -> serde_json::Value {
    serde_json::json!({
        "run": id, "key": {"project": "p", "job": "model", "configuration": "Spec.cfg"},
        "job_id": "j", "engine": engine, "identity": "x", "spec_hash": "s", "config_hash": "c",
        "size": "Small", "host": "h", "source": {"project": "p", "worktree": "/w", "agent": null},
        "started_at": "1970-01-01T00:00:00.001Z", "ended_at": "1970-01-01T00:00:00.002Z",
        "outcome": outcome, "complete": complete, "running": format!("{running_ms}ms"),
        "counts": {"depth": 0, "generated": 0, "distinct": 0, "queue": 0},
        "peak_memory": 1, "peak_disk": 2, "paused": "0s", "comparable": comparable
    })
}

#[test]
fn runs_print_one_line_each_or_the_whole_list_as_json() {
    let mut out = Vec::new();
    write_runs(&list(), false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "b timeout partial tlc not-comparable 4000ms\na passed complete tlx comparable 2500ms\n"
    );
    let mut out = Vec::new();
    write_runs(&list(), true, &mut out).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(json["reference"]["spec_hash"], "s2");
    assert_eq!(json["runs"][0]["comparable"], false);
    assert_eq!(json["runs"][1]["run"], "a");
    assert_eq!(json["runs"][0]["running"], "4s");
    assert!(json["runs"][0].get("running_ms").is_none());
}

#[test]
fn runs_name_a_stop_at_the_cap_apart_from_a_pause() {
    let paused = |kind| serde_json::json!({"Paused": {"kind": kind, "text": "t"}});
    let list: RunList = serde_json::from_value(serde_json::json!({
        "key": {"project": "p", "job": "model", "configuration": "Spec.cfg"},
        "reference": {"spec_hash": "s2", "config_hash": null},
        "runs": [
            run("b", "x", false, "tlx", true, 2000),
            run("a", "x", false, "tlx", true, 1000),
        ]
    }))
    .map(|mut list: serde_json::Value| {
        list["runs"][0]["outcome"] = paused("cap");
        list["runs"][1]["outcome"] = paused("requested");
        list
    })
    .and_then(serde_json::from_value)
    .unwrap();
    let mut out = Vec::new();
    write_runs(&list, false, &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "b at_cap partial tlx comparable 2000ms\na paused partial tlx comparable 1000ms\n"
    );
}
