//! Script-level checks of `just docker-clean` (`just/scripts/docker-clean.sh`) against a fake Docker client
//! that serves canned objects and records the removals asked of it. No Docker is needed, and nothing
//! here can remove anything on a real host.
//!
//! The fake lists every object whatever filter it is given, the worst a listing can do: the script
//! must verify the labels of what it listed itself.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site"
)]
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const DAY_MS: u64 = 86_400_000;

/// A fake `docker`: `<kind> ls` lists every object of the fixture (filters are ignored), `<kind>
/// inspect <ids>` returns those objects, `system df` returns the canned volume sizes, and every call
/// is logged one per line.
const FAKE_DOCKER: &str = r#"#!/usr/bin/env bash
set -euo pipefail
[ "$1" != --context ] || shift 2
printf '%s\n' "$*" >> "$FAKE_LOG"
kind="$1"; verb="${2:-}"
[ "$kind" != system ] || { cat "$FAKE_DIR/df.json"; exit 0; }
key='.Id'; [ "$kind" != volume ] || key='.Name'
shift 2
case "$verb" in
    ls) jq -r ".[] | $key | ltrimstr(\"sha256:\")" "$FAKE_DIR/$kind.json" ;;
    inspect)
        for id in "$@"; do
            if [ "${FAKE_ERROR_KIND:-}" = "$kind" ] && [ "${FAKE_ERROR_ID:-}" = "$id" ]; then
                printf '%s\n' "${FAKE_ERROR_MESSAGE}" >&2
                exit 1
            fi
        done
        ids="$(printf '%s\n' "$@" | grep -v '^--' | jq -R . | jq -s .)"
        jq --argjson ids "$ids" "map(select(($key | ltrimstr(\"sha256:\")) as \$i | \$ids | index(\$i)))" "$FAKE_DIR/$kind.json" ;;
    rm) ;;
    *) echo "fake docker: unexpected $kind $verb" >&2; exit 1 ;;
esac
"#;

/// Milliseconds since the epoch.
fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// The wrq labels of an object `age_days` old.
fn wrq(component: &str, age_days: u64) -> Value {
    json!({
        "wrq.managed": "true",
        "wrq.component": component,
        "wrq.created": (now_ms() - age_days * DAY_MS - 1000).to_string(),
    })
}

fn pin_file(path: &str) -> String {
    fs::read_to_string(Path::new(ROOT).join(path))
        .unwrap()
        .trim()
        .to_owned()
}

fn container(id: &str, labels: &Value, running: bool, image: &str, volume: Option<&str>) -> Value {
    json!({
        "Id": id, "Image": image, "SizeRw": 1000,
        "State": {"Running": running, "Paused": false, "Restarting": false},
        "Config": {"Labels": labels},
        "Mounts": volume.map(|name| json!({"Type": "volume", "Name": name})).into_iter().collect::<Vec<_>>(),
        "NetworkSettings": {"Networks": {"n-in-use-name": {"NetworkID": "n-in-use"}}},
    })
}

fn image(id: &str, labels: &Value, tags: &[String]) -> Value {
    json!({"Id": format!("sha256:{id}"), "Size": 200_000_000, "RepoTags": tags, "Config": {"Labels": labels}})
}

/// One run of the script over the fixture; the removals it asked of Docker and its output.
struct Run {
    out: Output,
    calls: Vec<String>,
}

impl Run {
    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.out.stdout).into_owned()
    }

    /// Its stdout and stderr, for a failure message.
    fn text(&self) -> String {
        format!(
            "{}\n{}",
            self.stdout(),
            String::from_utf8_lossy(&self.out.stderr)
        )
    }

    /// The `<kind> rm <ids>` calls, as `<kind> <id>` pairs.
    fn removed(&self) -> Vec<String> {
        let mut removed = Vec::new();
        for call in &self.calls {
            let words: Vec<&str> = call.split_whitespace().collect();
            if let [kind, "rm", ids @ ..] = words.as_slice() {
                removed.extend(ids.iter().map(|id| format!("{kind} {id}")));
            }
        }
        removed.sort();
        removed
    }
}

/// The fixture: old objects that are removable, and every kind of object that must be kept.
fn fixture() -> Vec<(&'static str, Value)> {
    let job_tag = pin_file("just/deps/job-image")
        .lines()
        .find_map(|line| line.strip_prefix("tag="))
        .unwrap()
        .to_owned();
    let tla = format!(
        "localhost/wrq-tla:{}",
        pin_file("docker.compose/tla-image-tag")
    );
    let quint = format!(
        "localhost/wrq-quint:{}",
        pin_file("docker.compose/quint-image-tag")
    );
    let old = |component| wrq(component, 10);
    vec![
        (
            "container",
            json!([
                // Removable: labelled, old, stopped.
                container("c-old", &old("test"), false, "sha256:i-old-user", None),
                // Kept: running and using an old image, volume and network; too young; another
                // tenant's; unlabelled; `wrq.managed=false`.
                container(
                    "c-running",
                    &old("job"),
                    true,
                    "sha256:i-in-use",
                    Some("v-in-use")
                ),
                container("c-young", &wrq("ci-run", 0), false, "sha256:i-young", None),
                container(
                    "c-tenant",
                    &json!({"com.example.tenant": "ruex"}),
                    true,
                    "sha256:i-tenant",
                    Some("v-tenant-used")
                ),
                container("c-bare", &json!({}), false, "sha256:i-bare", None),
                container(
                    "c-false",
                    &json!({"wrq.managed": "false", "wrq.created": "1"}),
                    false,
                    "sha256:i-false",
                    None
                ),
                // Kept: the runner's own container, stopped.
                container("c-runner", &old("runner"), false, "sha256:i-runner", None),
            ]),
        ),
        (
            "volume",
            json!([
                {"Name": "v-old", "Labels": old("test")},
                {"Name": "v-in-use", "Labels": old("job")},
                {"Name": "v-tenant-used", "Labels": old("job")},
                {"Name": "v-young", "Labels": wrq("job", 0)},
                {"Name": "v-unlabelled", "Labels": null},
                {"Name": "v-arcane-backups", "Labels": {"arcane.backup": "true"}},
                {"Name": "v-managed-false", "Labels": {"wrq.managed": "false", "wrq.created": "1"}},
                {"Name": "v-no-created", "Labels": {"wrq.managed": "true", "wrq.component": "job"}},
                {"Name": "v-persistent", "Labels": {"wrq.persistent": "true", "wrq.managed": "true",
                    "wrq.component": "job", "wrq.created": "1"}},
                {"Name": "v-runner-state", "Labels": old("runner")},
                {"Name": "cargo-registry", "Labels": {}},
            ]),
        ),
        (
            "network",
            json!([
                {"Id": "n-old", "Name": "n-old-name", "Labels": old("test")},
                {"Id": "n-in-use", "Name": "n-in-use-name", "Labels": old("job")},
                {"Id": "n-young", "Name": "n-young-name", "Labels": wrq("job", 0)},
                {"Id": "n-bare", "Name": "n-bare-name", "Labels": {}},
                {"Id": "n-tenant", "Name": "n-tenant-name", "Labels": {"other": "tenant"}},
            ]),
        ),
        (
            "image",
            json!([
                image("i-old", &old("ci-run"), &["localhost/wrq-job:1".into()]),
                image("i-old-user", &old("ci-run"), &[]),
                image("i-in-use", &old("ci-run"), &[]),
                image("i-young", &wrq("ci-run", 0), &[]),
                image(
                    "i-ci-old",
                    &old("ci-image"),
                    &["localhost/wrq-ci:1.99.1-5-amd64".into()]
                ),
                image(
                    "i-job-pin",
                    &old("ci-image"),
                    &[format!("localhost/wrq-job:{job_tag}")]
                ),
                image(
                    "i-current",
                    &old("ci-image"),
                    &["localhost/wrq-job:current".into()]
                ),
                image("i-custom", &old("job"), &["custom-job:latest".into()]),
                image("i-tla-pin", &old("tla-image"), &[tla]),
                image("i-quint-pin", &old("quint-image"), &[quint]),
                image(
                    "i-unlabelled",
                    &json!({}),
                    &["docker.io/library/traefik:v3".into()]
                ),
                image(
                    "i-tenant",
                    &json!({"org.opencontainers.image.title": "x"}),
                    &[]
                ),
                image(
                    "i-false",
                    &json!({"wrq.managed": "false", "wrq.created": "1"}),
                    &[]
                ),
                image("i-bare", &json!({}), &[]),
                image(
                    "i-runner",
                    &old("runner-image"),
                    &["localhost/wrq-runner:7".into()]
                ),
            ]),
        ),
    ]
}

/// The pinned images of the fixture are old, and so would be removable but for their pin; the runner
/// image is kept by its stopped runner container.
fn run(args: &[&str]) -> Run {
    run_with_error(args, None)
}

fn run_with_error(args: &[&str], failure: Option<(&str, &str, &str)>) -> Run {
    let tmp = Path::new(ROOT).join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    let dir = tempfile::tempdir_in(&tmp).unwrap();
    let bin: PathBuf = dir.path().join("docker");
    fs::write(&bin, FAKE_DOCKER).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    for (kind, objects) in fixture() {
        fs::write(dir.path().join(format!("{kind}.json")), objects.to_string()).unwrap();
    }
    fs::write(
        dir.path().join("df.json"),
        json!({"Volumes": [
            {"Name": "v-old", "Size": "1.5GB"},
            {"Name": "v-in-use", "Size": "9GB"},
            {"Name": "v-unlabelled", "Size": "9GB"},
        ]})
        .to_string(),
    )
    .unwrap();
    let log = dir.path().join("log");
    fs::write(&log, "").unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let mut command = Command::new("bash");
    if let Some((kind, id, message)) = failure {
        command
            .env("FAKE_ERROR_KIND", kind)
            .env("FAKE_ERROR_ID", id)
            .env("FAKE_ERROR_MESSAGE", message);
    }
    let out = command
        .arg("just/scripts/docker-clean.sh")
        .args(args)
        .current_dir(ROOT)
        .env("PATH", path)
        .env("FAKE_DIR", dir.path())
        .env("FAKE_LOG", &log)
        .env("WRQ_CI_DOCKER_CONTEXT", "fake")
        .output()
        .unwrap();
    let calls = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    Run { out, calls }
}

/// What the fixture says should go: the old, unused, wrq-labelled objects.
const REMOVABLE: [&str; 3] = ["container c-old", "network n-old", "volume v-old"];

fn vanished(kind: &str, id: &str, error: &str) {
    let run = run_with_error(&[], Some((kind, id, error)));
    assert!(run.out.status.success(), "{}", run.text());
    assert!(
        run.text()
            .contains(&format!("skipped {kind} {id}: not found")),
        "{}",
        run.text()
    );
    let expected: Vec<_> = REMOVABLE
        .iter()
        .filter(|item| **item != format!("{kind} {id}"))
        .map(|item| (*item).to_owned())
        .collect();
    assert_eq!(run.removed(), expected, "{}", run.text());
}

#[test]
fn a_network_that_vanishes_between_list_and_inspect_is_skipped_with_a_note() {
    vanished(
        "network",
        "n-old",
        "unable to find network with name or ID n-old: network not found",
    );
}

#[test]
fn a_vanished_container_is_skipped() {
    vanished("container", "c-old", "Error: No such container: c-old");
}

#[test]
fn a_vanished_volume_is_skipped() {
    vanished("volume", "v-old", "Error: no such volume: v-old");
}

#[test]
fn a_vanished_image_is_skipped() {
    vanished("image", "i-old", "Error: No such image: i-old");
}

#[test]
fn a_daemon_error_still_fails_the_run() {
    let run = run_with_error(&[], Some(("network", "n-old", "permission denied")));
    assert!(!run.out.status.success(), "{}", run.text());
    assert!(run.text().contains("permission denied"), "{}", run.text());
    assert_eq!(run.removed(), Vec::<String>::new());
}

#[test]
fn docker_clean_never_removes_unlabelled_or_foreign_objects() {
    // `--days 0`: age alone keeps nothing, so only the labels can.
    let run = run(&["--days", "0"]);
    assert!(run.out.status.success(), "{}", run.text());
    let removed = run.removed();
    for name in [
        "c-tenant",
        "c-bare",
        "c-false",
        "v-unlabelled",
        "v-arcane-backups",
        "v-managed-false",
        "v-no-created",
        "cargo-registry",
        "n-bare",
        "n-tenant",
        "i-unlabelled",
        "i-tenant",
        "i-false",
        "i-bare",
    ] {
        assert!(
            !removed.iter().any(|call| call.ends_with(name)),
            "{name} was removed: {removed:?}"
        );
    }
    // Every removal is of an object whose labels the script verified.
    assert!(removed.iter().any(|call| call == "volume v-old"));
}

#[test]
fn pinned_and_in_use_objects_are_kept() {
    let run = run(&[]);
    assert!(run.out.status.success(), "{}", run.text());
    let removed = run.removed();
    for name in [
        "i-job-pin",
        "i-current",
        "i-custom",
        "i-tla-pin",
        "i-quint-pin",
        "i-in-use",
        "i-runner",
        "v-in-use",
        "v-tenant-used",
        "v-persistent",
        "v-runner-state",
        "n-in-use",
        "c-running",
        "c-runner",
    ] {
        assert!(
            !removed.iter().any(|call| call.ends_with(name)),
            "{name} was removed: {removed:?}"
        );
    }
    let report = run.stdout();
    assert!(
        report.contains("keep image i-ci-old (image removal belongs to the runner;"),
        "{report}"
    );
    assert_eq!(removed, REMOVABLE);
}

#[test]
fn dry_run_removes_nothing() {
    let run = run(&["--dry-run"]);
    assert!(run.out.status.success(), "{}", run.text());
    assert_eq!(run.removed(), Vec::<String>::new(), "{:?}", run.calls);
    let report = run.stdout();
    for object in REMOVABLE {
        assert!(
            report.contains(&format!("would remove {object}")),
            "{object}: {report}"
        );
    }
    assert!(report.contains("would free"), "{report}");
}

#[test]
fn old_unused_labelled_objects_are_removed_and_reported() {
    let run = run(&[]);
    assert!(run.out.status.success(), "{}", run.text());
    assert_eq!(run.removed(), REMOVABLE);
    let report = run.stdout();
    for object in REMOVABLE {
        assert!(
            report.contains(&format!("remove {object}")),
            "{object}: {report}"
        );
    }
    // The container layer is 1000 bytes and the volume is 1.5 GB; images stay.
    assert!(
        report.contains("freed 1500001000 bytes (1.5 GB)"),
        "{report}"
    );
    // The same objects, once they are younger than the limit, stay.
    let kept = self::run(&["--days", "11"]);
    assert!(kept.out.status.success());
    assert_eq!(kept.removed(), Vec::<String>::new());
}

#[test]
fn bad_arguments_are_refused() {
    for args in [&["--days", "x"][..], &["--days"], &["--nope"]] {
        let run = run(args);
        assert!(!run.out.status.success(), "{args:?} accepted");
        assert_eq!(run.removed(), Vec::<String>::new());
    }
}
