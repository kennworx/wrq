//! A test fixture removes a Docker object only after its inspected labels show it is the test's own.
use std::{path::Path, process::Command};

/// Remove the `kind` object `id` (`container`, `network`, `volume` or `image`) if every `(key, value)` pair is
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

/// Remove the fixture runner's containers, networks, volumes and prepared images.
/// Images carry the runner instance and managed labels instead of the host label.
pub fn remove_runner_objects(attempts: &Path, host: &str) {
    let Ok(runner) = std::fs::read_to_string(attempts.join("runner-id")) else {
        return;
    };
    let runner = runner.trim();
    for kind in ["container", "network", "volume", "image"] {
        let labels = if kind == "image" {
            [("wrq.image.runner", runner), ("wrq.managed", "true")]
        } else {
            [("wrq.runner", runner), ("wrq.host", host)]
        };
        let mut list = Command::new("timeout");
        list.args([
            "600",
            "docker",
            kind,
            "ls",
            "--quiet",
            "--filter",
            &format!("label={}={runner}", labels[0].0),
        ]);
        if kind == "container" {
            list.arg("--all");
        }
        if let Ok(output) = list.output() {
            for id in String::from_utf8_lossy(&output.stdout).split_whitespace() {
                let _removed = remove_if_labelled(kind, id, &labels);
            }
        }
    }
}
