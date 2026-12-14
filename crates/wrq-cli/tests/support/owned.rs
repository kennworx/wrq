//! A test fixture removes a Docker object only after its inspected labels show it is the test's own.
use std::{path::Path, process::Command};

/// Remove the `kind` object `id` (`container`, `network` or `volume`) if every `(key, value)` pair is
/// among its inspected labels. An object that lacks one, that does not exist or that has no label at
/// all is left alone. Returns whether it was removed.
pub fn remove_if_labelled(kind: &str, id: &str, wanted: &[(&str, &str)]) -> bool {
    let Ok(inspected) = Command::new("timeout")
        .args(["600", "docker", kind, "inspect", id])
        .output()
    else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&inspected.stdout) else {
        return false;
    };
    let labels = value
        .pointer("/0/Config/Labels")
        .or_else(|| value.pointer("/0/Labels"));
    let own = !wanted.is_empty()
        && wanted.iter().all(|(key, want)| {
            labels
                .and_then(|labels| labels.get(*key))
                .and_then(serde_json::Value::as_str)
                == Some(*want)
        });
    if !own {
        return false;
    }
    let mut remove = Command::new("timeout");
    remove.args(["600", "docker", kind, "rm"]);
    if kind == "container" {
        remove.arg("--force");
    }
    remove
        .arg(id)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Remove every container, network and volume the runner that keeps its state in `attempts` made
/// on `host`: those listed under its instance id whose inspected labels carry both the id and the
/// host. A runner that never started has no id and so no objects.
pub fn remove_runner_objects(attempts: &Path, host: &str) {
    let Ok(runner) = std::fs::read_to_string(attempts.join("runner-id")) else {
        return;
    };
    let runner = runner.trim();
    for kind in ["container", "network", "volume"] {
        let mut list = Command::new("docker");
        list.args([
            kind,
            "ls",
            "--quiet",
            "--filter",
            &format!("label=wrq.runner={runner}"),
        ]);
        if kind == "container" {
            list.arg("--all");
        }
        if let Ok(output) = list.output() {
            for id in String::from_utf8_lossy(&output.stdout).split_whitespace() {
                let _removed =
                    remove_if_labelled(kind, id, &[("wrq.runner", runner), ("wrq.host", host)]);
            }
        }
    }
}
