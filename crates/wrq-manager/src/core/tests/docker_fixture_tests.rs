//! What a Docker-backed test fixture removes or kills: only an object whose inspected labels carry
//! the test's own runner id and host (and, for a kill, its job), found by listing on the runner id,
//! never by the host label alone. A fixture whose runner never started has no id and so no objects.

use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

/// The instance id the test's runner kept under `root` (`<root>/attempts/runner-id`).
pub(crate) fn runner_id(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("attempts/runner-id")).ok()?;
    Some(text.trim().to_owned()).filter(|id| !id.is_empty())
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

/// The inspected labels of an object, `Null` when it is gone.
fn labels(kind: &str, id: &str) -> Value {
    let inspected: Value = docker(&[kind, "inspect", id])
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    inspected
        .pointer("/0/Config/Labels")
        .or_else(|| inspected.pointer("/0/Labels"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Whether the inspected labels of the object say all of the `wanted` pairs.
pub(crate) fn has_labels(kind: &str, id: &str, wanted: &[(&str, &str)]) -> bool {
    let labels = labels(kind, id);
    !wanted.is_empty()
        && wanted
            .iter()
            .all(|(key, value)| labels.get(*key).and_then(Value::as_str) == Some(*value))
}

/// The ids of the `kind` objects listed under this runner's id whose inspected labels carry its id,
/// the host and, when given, the job.
pub(crate) fn owned(kind: &str, runner: &str, host: &str, job: Option<&str>) -> Vec<String> {
    let filter = format!("label=wrq.runner={runner}");
    let mut args = vec![kind, "ls", "--quiet", "--filter", &filter];
    if kind == "container" {
        args.push("--all");
    }
    let listed = docker(&args).unwrap_or_default();
    listed
        .split_whitespace()
        .filter(|id| {
            let mut wanted = vec![("wrq.runner", runner), ("wrq.host", host)];
            wanted.extend(job.map(|job| ("wrq.job", job)));
            has_labels(kind, id, &wanted)
        })
        .map(str::to_owned)
        .collect()
}

/// Remove this test's containers, networks and volumes: those its runner (kept under `root`) made on
/// `host`.
pub(crate) fn remove_all(root: &Path, host: &str) {
    let Some(runner) = runner_id(root) else {
        return;
    };
    for kind in ["container", "network", "volume"] {
        for id in owned(kind, &runner, host, None) {
            let args = [kind, "rm", "-f", &id];
            if docker(&args).is_none() {
                eprintln!("cleanup: docker {kind} rm {id} failed");
            }
        }
    }
}

/// What a test created on the Docker host, removed when it is dropped, a panic's unwinding
/// included: everything its runner (kept under `root`) made on `host`. Declare it after the
/// directory that holds `root`, so it is dropped first.
pub(crate) struct Created {
    pub(crate) root: PathBuf,
    pub(crate) host: String,
}

impl Drop for Created {
    fn drop(&mut self) {
        remove_all(&self.root, &self.host);
    }
}

/// Remove the image `tag` if its inspected labels say all of the `wanted` pairs.
pub(crate) fn remove_image(tag: &str, wanted: &[(&str, &str)]) {
    if has_labels("image", tag, wanted) {
        let _removed = docker(&["image", "rm", "-f", tag]);
    }
}

/// An image owned by one test, removed on drop only while its inspected label matches.
pub(crate) struct TestImage {
    tag: String,
    id: String,
}

impl TestImage {
    pub(crate) fn new(tag: &str, id: &str) -> Self {
        Self {
            tag: tag.into(),
            id: id.into(),
        }
    }
}

impl Drop for TestImage {
    fn drop(&mut self) {
        remove_image(&self.tag, &[("wrq.test.id", &self.id)]);
    }
}

#[test]
fn a_test_image_is_removed_when_its_guard_drops() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image_with_labels(
        "wrq-test:one",
        dir.path(),
        [("wrq.test.id".into(), "one".into())].into(),
    );
    {
        let _guard = TestImage::new("wrq-test:one", "one");
    }
    assert_ne!(fake.docker(&["image", "inspect", "wrq-test:one"]).code, 0);
}

#[test]
fn a_test_image_is_removed_when_the_test_fails() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image_with_labels(
        "wrq-test:two",
        dir.path(),
        [("wrq.test.id".into(), "two".into())].into(),
    );
    let panic = std::panic::catch_unwind(|| {
        let _guard = TestImage::new("wrq-test:two", "two");
        panic!("injected test failure");
    });
    assert!(panic.is_err());
    assert_ne!(fake.docker(&["image", "inspect", "wrq-test:two"]).code, 0);
}

#[test]
fn a_test_image_guard_leaves_another_tests_image() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image_with_labels(
        "wrq-test:foreign",
        dir.path(),
        [("wrq.test.id".into(), "other".into())].into(),
    );
    {
        let _guard = TestImage::new("wrq-test:foreign", "mine");
    }
    assert_eq!(
        fake.docker(&["image", "inspect", "wrq-test:foreign"]).code,
        0
    );
    assert_eq!(fake.docker(&["image", "rm", "wrq-test:foreign"]).code, 0);
}

/// Kill the containers of `job` that this test's runner made on `host`; how many were killed.
pub(crate) fn kill_job(root: &Path, host: &str, job: &str) -> usize {
    let Some(runner) = runner_id(root) else {
        return 0;
    };
    owned("container", &runner, host, Some(job))
        .iter()
        .filter(|id| docker(&["kill", id]).is_some())
        .count()
}
