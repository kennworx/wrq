//! Script-level check of the CI cleanup (`just/scripts/ci-clean.sh`) against a fake Docker client: the
//! listing by `wrq.ci.run` also returns a ruex-like object with no label and another run's object,
//! the worst a listing can do, and only the object whose inspected labels name the run is removed.
//! No Docker is needed.
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// A fake `docker`: `container ls` lists every container left in `containers` whatever the filter,
/// `container inspect <id>` shows the labels recorded for it in `labels/<id>`, `container rm` removes
/// it, and every call is logged. The other kinds hold nothing.
const FAKE_DOCKER: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_DIR/log"
[ "$1" = container ] || exit 0
case "$2" in
    ls) cat "$FAKE_DIR/containers" ;;
    inspect) cat "$FAKE_DIR/labels/$3" ;;
    rm)
        shift 2
        for id in "$@"; do
            [ "$id" = --force ] && continue
            { grep -vxF "$id" "$FAKE_DIR/containers" || true; } > "$FAKE_DIR/next"
            mv "$FAKE_DIR/next" "$FAKE_DIR/containers"
        done ;;
esac
"#;

#[test]
fn ci_cleanup_removes_only_the_runs_labelled_objects() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    fs::create_dir_all(path.join("labels")).unwrap();
    fs::write(path.join("containers"), "mine\nruex\nother-run\nbare\n").unwrap();
    for (id, labels) in [
        ("mine", "    \"wrq.ci.run\": \"this-run\",\n"),
        ("ruex", "    \"com.docker.compose.project\": \"ruex\",\n"),
        ("other-run", "    \"wrq.ci.run\": \"another-run\",\n"),
        ("bare", ""),
    ] {
        fs::write(path.join("labels").join(id), labels).unwrap();
    }
    fs::write(path.join("docker"), FAKE_DOCKER).unwrap();
    fs::set_permissions(path.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("bash")
        .arg(Path::new(ROOT).join("just/scripts/ci-clean.sh"))
        .arg("this-run")
        .env("FAKE_DIR", path)
        .env("WRQ_CI_DOCKER_BIN", path.join("docker"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let removed: Vec<String> = fs::read_to_string(path.join("log"))
        .unwrap()
        .lines()
        .filter(|call| call.contains(" rm ") || call.starts_with("container rm"))
        .map(str::to_owned)
        .collect();
    assert_eq!(removed, ["container rm --force mine"], "{removed:?}");
    assert_eq!(
        fs::read_to_string(path.join("containers")).unwrap(),
        "ruex\nother-run\nbare\n"
    );
}

/// A fake `docker` whose network `n-1` is still held by the daemon at the first `network rm` (a
/// container removed just before has not let go of it yet) and goes at the second. The other kinds hold
/// nothing.
const SLOW_NETWORK_DOCKER: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_DIR/log"
[ "$1" = network ] || exit 0
case "$2" in
    ls) [ -f "$FAKE_DIR/gone" ] || echo n-1 ;;
    inspect) echo '    "wrq.ci.run": "this-run",' ;;
    rm) if [ -f "$FAKE_DIR/tried" ]; then touch "$FAKE_DIR/gone"; else touch "$FAKE_DIR/tried"; fi ;;
esac
"#;

/// A network whose first removal does not take is tried again, not left behind; one the daemon
/// never lets go of still fails the cleanup and is named.
#[test]
fn ci_cleanup_tries_a_network_again_before_it_calls_it_left() {
    // Each cleanup has a directory of its own, so the fake's state is fresh.
    let clean = |script: &str| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        fs::write(path.join("docker"), script).unwrap();
        fs::set_permissions(path.join("docker"), fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new("bash")
            .arg(Path::new(ROOT).join("just/scripts/ci-clean.sh"))
            .arg("this-run")
            .env("FAKE_DIR", path)
            .env("WRQ_CI_DOCKER_BIN", path.join("docker"))
            .output()
            .unwrap();
        (out, fs::read_to_string(path.join("log")).unwrap())
    };
    let (out, log) = clean(SLOW_NETWORK_DOCKER);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(log.matches("network rm n-1").count(), 2, "{log}");
    let stuck = SLOW_NETWORK_DOCKER.replace("touch \"$FAKE_DIR/gone\"; else", "true; else");
    let (out, _) = clean(&stuck);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("CI cleanup left network resources: n-1"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
