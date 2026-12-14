//! A Docker test's scratch directory, which takes everything its runner made on the Docker host
//! with it: when the test ends, fails on an assertion or panics, its `Drop` removes every
//! container, network, volume and built image that carries the `wrq.runner` id the runner kept
//! under `<dir>/attempts/runner-id` (`wrq.image.runner` for an image). The id is 16 random hex
//! digits, so the label names this test's runner and nothing else on the host; a directory whose
//! runner never started has no id and removes nothing. A process killed by a timeout runs no
//! `Drop`: on a real Docker, the leak check at the end of `just e2e` (`just/scripts/ci-leaks.sh`)
//! finds what it left.
use std::{path::Path, process::Command};

/// A temporary directory under `tmp/` whose runner's Docker objects are removed with it.
pub struct Scratch(tempfile::TempDir);

impl Scratch {
    /// A scratch directory under the repository's `tmp/`.
    pub fn new() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
        std::fs::create_dir_all(&root).unwrap();
        Self::under(&root)
    }

    /// A scratch directory inside `parent`.
    pub fn under(parent: &Path) -> Self {
        Self(tempfile::tempdir_in(parent).unwrap())
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        remove_runner_objects(&self.0.path().join("attempts"));
    }
}

/// The runner id kept in the state directory `attempts`, when it is a well-formed one.
fn runner_id(attempts: &Path) -> Option<String> {
    let id = std::fs::read_to_string(attempts.join("runner-id")).ok()?;
    let id = id.trim();
    (id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
}

fn docker(args: &[&str]) -> Option<String> {
    if let Some(engine) = wrq_runner::MockEngine::current() {
        let reply = engine.docker(args);
        return (reply.code == 0).then(|| reply.text());
    }
    let out = Command::new("timeout")
        .args(["600", "docker"])
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The ids of the objects of the `kind` that `list` names under `filter` and whose own inspected
/// labels say `key=id`: a listing is only candidates, and nothing else is ever removed.
fn owned(kind: &str, list: &[&str], filter: &str, key: &str, id: &str) -> Vec<String> {
    let mut args = list.to_vec();
    args.extend(["--quiet", "--filter", filter]);
    let listed = docker(&args).unwrap_or_default();
    let candidates: Vec<&str> = listed.split_whitespace().collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut inspect = vec![kind, "inspect"];
    inspect.extend(&candidates);
    let inspected: serde_json::Value = docker(&inspect)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let objects = inspected.as_array().map(Vec::as_slice).unwrap_or_default();
    objects
        .iter()
        .filter(|object| {
            let labels = object
                .pointer("/Config/Labels")
                .or_else(|| object.get("Labels"));
            labels.and_then(|labels| labels[key].as_str()) == Some(id)
        })
        .filter_map(|object| {
            // A volume is named by its name; the rest by their id.
            object["Id"]
                .as_str()
                .or_else(|| object["Name"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Remove everything the runner of the state directory `attempts` made, containers first, each
/// object only after its inspected labels carry this runner's id.
pub fn remove_runner_objects(attempts: &Path) {
    let Some(id) = runner_id(attempts) else {
        return;
    };
    let label = format!("label=wrq.runner={id}");
    let image = format!("label=wrq.image.runner={id}");
    for (kind, list, remove, filter, key) in [
        (
            "container",
            &["ps", "--all"][..],
            &["rm", "--force", "--volumes"][..],
            &label,
            "wrq.runner",
        ),
        (
            "network",
            &["network", "ls"],
            &["network", "rm", "--force"],
            &label,
            "wrq.runner",
        ),
        (
            "volume",
            &["volume", "ls"],
            &["volume", "rm", "--force"],
            &label,
            "wrq.runner",
        ),
        (
            "image",
            &["image", "ls", "--all"],
            &["image", "rm", "--force"],
            &image,
            "wrq.image.runner",
        ),
    ] {
        let ids = owned(kind, list, filter, key, &id);
        if !ids.is_empty() {
            let mut args = remove.to_vec();
            args.extend(ids.iter().map(String::as_str));
            if docker(&args).is_none() {
                eprintln!("cleanup: docker {remove:?} of {filter} failed");
            }
        }
    }
}
