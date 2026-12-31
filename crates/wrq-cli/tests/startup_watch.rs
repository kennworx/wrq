//! Launcher watchdog fixtures, including supervised recovery against Fake Docker.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their locations"
)]
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    process::{Command, Output},
    thread,
    time::Duration,
};
use wrq_manager::LEDGER_SCHEMA;

fn build(root: &Path, version: &str, body: &str) {
    build_at_schema(root, version, LEDGER_SCHEMA, body);
}

fn build_at_schema(root: &Path, version: &str, schema: u32, body: &str) {
    let dir = root.join("versions").join(version);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("manifest.toml"),
        format!(
            "version='{version}'\nprotocol={}\nledger_schema={schema}\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    fs::write(dir.join("wrq"), format!(r#"#!/bin/sh
check_pin_support() {{
    if [ "$1" = version ]; then
        printf '%s\n' '{{"protocol":{},"ledger_schema":{schema},"retention_pins":true}}'
        exit 0
    fi
}}
step() {{
    id=null
    if [ -n "$WRQ_HANDOVER_ID" ]; then id=$(printf '"%s"' "$WRQ_HANDOVER_ID"); fi
    printf '{{"pid":%s,"token":"%s","version":"%s","step":"%s","count":%s,"since":"1970-01-01T00:00:00.001Z","handover_id":%s}}' "$$" "$WRQ_STARTUP_TOKEN" "$WRQ_VERSION" "$1" "$2" "$id" > "$WRQ_ROOT/startup.tmp"
    [ -f "$WRQ_ROOT/startup.tmp" ] && mv "$WRQ_ROOT/startup.tmp" "$WRQ_ROOT/startup.json"
}}
handover() {{
    journal="$WRQ_ROOT/handover.json"
    record=$(printf '{{"format":1,"token":"%s","pid":%s,"id":"%s","source":"%s","target":"%s"}}' "$WRQ_STARTUP_TOKEN" "$$" "$2" "$WRQ_VERSION" "$1")
    if [ -z "$WRQ_HANDOVER_ID" ]; then
        printf '[%s]\n' "$record" > "$journal.tmp"
    else
        jq --argjson record "$record" '. + [$record]' "$journal" > "$journal.tmp"
    fi
    mv "$journal.tmp" "$journal"
    export WRQ_VERSION="$1" WRQ_HANDOVER_ID="$2"
}}
{body}
"#, wrq_core::PROTOCOL_VERSION)).unwrap();
    fs::set_permissions(dir.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn run(root: &Path, stall: &str, max: &str, alias: bool) -> Output {
    Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config", "not-used"])
        .env("WRQ_ROOT", root)
        .env_remove("WRQ_READY_SECS")
        .env_remove("WRQ_READY_STALL_SECS")
        .env(
            if alias {
                "WRQ_READY_SECS"
            } else {
                "WRQ_READY_STALL_SECS"
            },
            stall,
        )
        .env("WRQ_READY_MAX_SECS", max)
        .output()
        .unwrap()
}

fn fallback(root: &Path) {
    build(root, "1.0.0", "step 'service up' null; exit 37");
}

fn marker(root: &Path) -> std::path::PathBuf {
    root.join("versions/2.0.0/failed")
}

#[test]
fn silent_legacy_start_stalls_and_is_skipped_on_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "echo started; sleep 2; exit 38");
    let first = run(root, "1", "5", false);
    assert_eq!(first.status.code(), Some(37), "{first:?}");
    assert!(fs::read_to_string(marker(root))
        .unwrap()
        .contains("no startup step"));
    let second = run(root, "1", "5", false);
    assert_eq!(second.status.code(), Some(37), "{second:?}");
    assert!(second.stdout.is_empty());
}

#[test]
#[cfg(debug_assertions)]
fn supervised_docker_recovery_outlives_the_startup_stall_window() {
    use std::{io::Cursor, process::Stdio, time::Instant};

    let fake_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake_root = fake_dir.path().canonicalize().unwrap();
    let fake_docker = fake_root.join("docker");
    fs::write(
        &fake_docker,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}/calls.log'\nexit 0\n",
            fake_root.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_docker, fs::Permissions::from_mode(0o755)).unwrap();
    let fake_path = format!(
        "{}:{}",
        fake_root.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let shim = root.join("docker");
    fs::write(
        &shim,
        format!(
            r#"#!/bin/sh
case "$1 $2 $3" in
    'container ls --quiet'|'network ls --quiet'|'volume ls --quiet') sleep 0.38;;
    'image ls --quiet')
        if [ ! -e '{0}/blocked' ]; then touch '{0}/blocked'; exec sleep 20; fi;;
esac
exec '{1}' "$@"
"#,
            root.display(),
            fake_docker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let config = root.join("host.toml");
    fs::write(
        &config,
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config"])
        .arg(config)
        .env("WRQ_ROOT", &root)
        .env("PATH", format!("{}:{}", root.display(), fake_path))
        .env("WRQ_TEST_IMAGE_LIST_SECS", "1")
        // Three 380ms listings plus a 1s timeout (or back-off) exceed the stall window.
        .env("WRQ_READY_STALL_SECS", "2")
        .env("WRQ_READY_MAX_SECS", "7")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let mut recovering = false;
    let ready = loop {
        if wrq_manager::Startup::read(&root).is_some_and(|s| s.step == "service up") {
            break true;
        }
        if child.try_wait().unwrap().is_some() || started.elapsed() >= Duration::from_secs(8) {
            break false;
        }
        if !recovering && root.join("blocked").exists() {
            let request = serde_json::to_vec(&wrq_manager::Request::new("status")).unwrap();
            let mut output = Vec::new();
            if wrq_manager::proxy(&root, "status", Cursor::new(request), &mut output).is_ok() {
                let reply: wrq_manager::Response = serde_json::from_slice(&output).unwrap();
                recovering = reply.error.is_none() && reply.recovering == Some(0);
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    };
    Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .output()
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(ready && output.status.success(), "{stderr}");
    assert!(recovering);
    assert!(stderr.contains("still running after 1s"), "{stderr}");
    let calls = fs::read_to_string(fake_root.join("calls.log")).unwrap_or_default();
    assert!(calls.lines().any(|call| call.starts_with("image ls ")));
}

const APPLY_FAILURE: &str = "health deadline expired during migration";

fn failed_apply_fixture(root: &Path, previous_schema: u32) -> wrq_manager::SqliteStore {
    let store = wrq_manager::SqliteStore::open(&root.join("state.sqlite")).unwrap();
    fs::write(
        root.join("update-switch.json"),
        serde_json::json!({"previous": "1.0.0", "target": "2.0.0", "schema": previous_schema, "admitted": []})
            .to_string(),
    )
    .unwrap();
    build_at_schema(
        root,
        "1.0.0",
        previous_schema,
        r#"
touch "$WRQ_ROOT/predecessor-ran"
test ! -e "$WRQ_ROOT/update-switch.json" || exit 39
step 'service up' null
exit 37
"#,
    );
    build(root, "2.0.0", "exit 38");
    fs::write(marker(root), format!("{APPLY_FAILURE}\n")).unwrap();
    store
}

#[test]
fn launcher_settles_failed_apply_before_the_legacy_predecessor_starts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let store = failed_apply_fixture(root, LEDGER_SCHEMA);
    fs::remove_file(marker(root)).unwrap();
    build(
        root,
        "2.0.0",
        &format!(
            "printf '%s\\n' '{APPLY_FAILURE}' > '{}'\nsleep 2",
            marker(root).display()
        ),
    );
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(root.join("predecessor-ran").exists());
    assert!(!root.join("update-switch.json").exists());
    let record = store.runner_version("2.0.0").unwrap().unwrap();
    assert_eq!(record.replaces.as_deref(), Some("1.0.0"));
    assert!(
        matches!(record.applied_outcome, wrq_manager::AppliedOutcome::RolledBack(reason) if reason == APPLY_FAILURE)
    );
    assert_eq!(
        fs::read_to_string(marker(root)).unwrap().trim(),
        APPLY_FAILURE
    );
}

// r[verify storage.schema-rollback]
#[test]
fn launcher_settles_failed_apply_but_refuses_an_older_legacy_predecessor() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let previous = LEDGER_SCHEMA - 1;
    let store = failed_apply_fixture(root, previous);
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(!root.join("predecessor-ran").exists());
    assert!(!root.join("update-switch.json").exists());
    let refusal = store
        .runner_version("2.0.0")
        .unwrap()
        .unwrap()
        .apply_failure
        .unwrap();
    assert!(refusal.contains(&format!("rollback refused: ledger schema {LEDGER_SCHEMA}")));
    assert!(refusal.contains(&format!("predecessor schema {previous}")));
    assert!(refusal.contains(APPLY_FAILURE));
    assert!(String::from_utf8_lossy(&output.stderr).contains(&refusal));

    // The compatible launcher has closed the intent. The next start can select a replacement.
    build(root, "1.5.0", "step 'service up' null; exit 39");
    let restarted = run(root, "1", "5", false);
    assert_eq!(restarted.status.code(), Some(39), "{restarted:?}");
    assert!(!root.join("predecessor-ran").exists());
    let db = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    let schema: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema, LEDGER_SCHEMA);
}

// r[verify storage.schema-rollback]
#[test]
fn committed_fallback_needs_an_eligible_runner_to_settle_a_failed_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let store = failed_apply_fixture(root, LEDGER_SCHEMA - 1);
    build(root, "1.5.0", "exit 13");
    fs::write(root.join("versions/1.5.0/failed"), "fallback committed\n").unwrap();
    fs::write(
        root.join("startup-fallback.json"),
        serde_json::json!({
            "good": ["1.0.0"],
            "fallback": {
                "source": "1.5.0", "target": "1.0.0",
                "message": "fallback committed", "ordering_boundary": "1.5.0"
            }
        })
        .to_string(),
    )
    .unwrap();

    let blocked = run(root, "1", "5", false);
    assert_eq!(blocked.status.code(), Some(70), "{blocked:?}");
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("committed fallback could not start"));
    assert!(root.join("update-switch.json").exists());
    assert!(store.runner_version("2.0.0").unwrap().is_none());

    build(
        root,
        "3.0.0",
        "check_pin_support \"$@\"; step 'service up' null; exit 39",
    );
    let settled = run(root, "1", "5", false);
    assert_eq!(settled.status.code(), Some(70), "{settled:?}");
    assert!(String::from_utf8_lossy(&settled.stderr).contains("does not match predecessor schema"));
    assert!(!root.join("update-switch.json").exists());
    let restarted = run(root, "1", "5", false);
    assert_eq!(restarted.status.code(), Some(39), "{restarted:?}");
    assert!(!root.join("predecessor-ran").exists());
}

#[test]
fn launcher_resumes_apply_past_a_skipped_newer_candidate() {
    for bad in [true, false] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        let store = failed_apply_fixture(root, LEDGER_SCHEMA);
        fs::remove_file(marker(root)).unwrap();
        build(root, "2.0.0", "step 'service up' null; exit 38");
        let schema = if bad {
            LEDGER_SCHEMA
        } else {
            LEDGER_SCHEMA - 1
        };
        build_at_schema(root, "3.0.0", schema, "echo skipped-candidate-ran; exit 39");
        if bad {
            fs::write(root.join("versions/3.0.0/bad"), "3.0.0\nprevious failure\n").unwrap();
        }
        let output = run(root, "1", "5", false);
        assert_eq!(output.status.code(), Some(38), "{output:?}");
        assert!(output.stdout.is_empty());
        assert!(root.join("update-switch.json").exists());
        assert!(!marker(root).exists());
        assert!(store.runner_version("2.0.0").unwrap().is_none());
    }
}

#[test]
fn launcher_records_early_apply_target_exit_in_history() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let store = failed_apply_fixture(root, LEDGER_SCHEMA);
    fs::remove_file(marker(root)).unwrap();
    let reason = "target refused the host config";
    build(root, "2.0.0", &format!("echo '{reason}' >&2; exit 70"));
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(root.join("predecessor-ran").exists());
    let record = store.runner_version("2.0.0").unwrap().unwrap();
    assert!(
        matches!(record.applied_outcome, wrq_manager::AppliedOutcome::RolledBack(text) if text == reason)
    );
    assert_eq!(fs::read_to_string(marker(root)).unwrap().trim(), reason);
}

// r[verify storage.schema-rollback]
#[test]
fn launcher_records_refusal_when_an_apply_exits_after_publication() {
    check_snapshot_after_apply_failure(false, false);
}

#[test]
fn launcher_keeps_the_apply_failure_reason_after_publication() {
    check_snapshot_after_apply_failure(true, false);
}

#[test]
fn launcher_keeps_the_apply_failure_reason_when_startup_times_out_after_publication() {
    check_snapshot_after_apply_failure(true, true);
}

fn check_snapshot_after_apply_failure(watchdog_failed: bool, launcher_times_out: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    drop(failed_apply_fixture(root, LEDGER_SCHEMA));
    let next = LEDGER_SCHEMA + 1;
    fs::remove_file(marker(root)).unwrap();
    let migrated = root.join("migrated.sqlite");
    fs::copy(root.join("state.sqlite"), &migrated).unwrap();
    let db = rusqlite::Connection::open(migrated).unwrap();
    db.pragma_update(None, "user_version", next).unwrap();
    drop(db);
    let watchdog = if watchdog_failed {
        format!("printf '%s\\n' '{APPLY_FAILURE}' > \"$WRQ_ROOT/versions/2.0.0/failed\" || exit 38")
    } else {
        String::new()
    };
    let exit_reason = "target exited after migration";
    let finish = if launcher_times_out {
        "sleep 30"
    } else {
        "exit 70"
    };
    build_at_schema(
        root,
        "2.0.0",
        next,
        &format!(
            r#"
if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{},"ledger_schema":{next},"handover":true,"working_ledger":true}}'
    exit 0
fi
cp "$WRQ_ROOT/migrated.sqlite" "$WRQ_WORKING_LEDGER" || exit 38
step 'ledger ready for publication' null
while [ ! -f "${{WRQ_WORKING_LEDGER%/*}}/published" ]; do sleep .02; done
{watchdog}
echo '{exit_reason}' >&2
{finish}
"#,
            wrq_core::PROTOCOL_VERSION
        ),
    );
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(!root.join("predecessor-ran").exists());
    assert!(root.join("update-switch.json").exists());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains(&format!("rollback refused: ledger schema {next}")));
    let backup = root.join("backup-pre-schema-1");
    let failure = fs::read_to_string(marker(root)).unwrap();
    let reason = if watchdog_failed {
        APPLY_FAILURE
    } else {
        exit_reason
    };
    assert!(failure.starts_with(reason), "{failure}");
    assert!(failure.contains("published ledger retained"), "{failure}");
    assert!(!failure.contains("reselecting"), "{failure}");
    let snapshot = rusqlite::Connection::open(backup.join("state.sqlite")).unwrap();
    let schema: u32 = snapshot
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema, LEDGER_SCHEMA);
    let live = rusqlite::Connection::open(root.join("state.sqlite")).unwrap();
    let schema: u32 = live
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(schema, next);
}

#[test]
fn launcher_does_not_settle_or_start_a_predecessor_while_the_state_is_locked() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let store = failed_apply_fixture(root, LEDGER_SCHEMA);
    let owner = fs::File::create(root.join("coordinator.lock")).unwrap();
    owner.try_lock().unwrap();
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("another coordinator owns this state directory"));
    assert!(root.join("update-switch.json").exists());
    assert!(!root.join("predecessor-ran").exists());
    assert!(store.runner_version("2.0.0").unwrap().is_none());
}

#[test]
fn progressing_start_outlives_stall_but_not_overall_cap() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "for n in 1 2 3 4 5 6; do step reconcile $n; sleep 0.4; done; step 'service up' null; exit 38");
    assert_eq!(run(root, "1", "5", false).status.code(), Some(38));
    assert!(!marker(root).exists());
    assert_eq!(run(root, "1", "2", false).status.code(), Some(37));
    let reason = fs::read_to_string(marker(root)).unwrap();
    assert!(
        reason.contains("overall") && reason.contains("reconcile"),
        "{reason}"
    );
}

#[test]
fn zero_stall_does_not_disable_the_overall_cap() {
    for alias in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        fallback(dir.path());
        build(dir.path(), "2.0.0", "sleep 2; exit 38");
        assert_eq!(run(dir.path(), "0", "1", alias).status.code(), Some(37));
        assert!(fs::read_to_string(marker(dir.path()))
            .unwrap()
            .contains("overall"));
    }
}

#[test]
fn readiness_publication_failure_falls_back_without_accepting_the_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    build(
        root,
        "2.0.0",
        r#"
check_pin_support "$@"
step reconcile 1
mkdir -p "$WRQ_ROOT/startup.tmp"
step 'service up' null || { echo 'cannot publish startup readiness' >&2; exit 70; }
exit 38
"#,
    );
    // Block only the final write by making its temporary file a directory.
    // The fallback fixture uses the same temp path, so let it remove the obstruction.
    build(
        root,
        "1.0.0",
        "check_pin_support \"$@\"; rmdir \"$WRQ_ROOT/startup.tmp\"; step 'service up' null; exit 37",
    );
    fs::write(
        root.join("startup-fallback.json"),
        r#"{"good":["1.0.0"],"failing":"2.0.0","count":2}"#,
    )
    .unwrap();
    assert_eq!(run(root, "1", "5", false).status.code(), Some(37));
    let tail = fs::read_to_string(root.join("versions/2.0.0/failed")).unwrap();
    assert!(tail.contains("cannot publish startup readiness"), "{tail}");
}

fn answer(
    listener: UnixListener,
    version: &'static str,
    recovering: bool,
) -> thread::JoinHandle<()> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(1250) {
            if let Ok((mut socket, _)) = listener.accept() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(250));
                let count = if recovering { "1" } else { "null" };
                let _sent = writeln!(
                    socket,
                    "{{\"runner_version\":\"{version}\",\"recovering\":{count},\"code\":0}}"
                );
            }
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
    })
}

#[test]
#[cfg(target_os = "linux")]
fn unrelated_same_version_responder_does_not_disarm_watchdog() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "sleep 1.5; exit 38");
    let responder = answer(
        UnixListener::bind(root.join("coordinator.sock")).unwrap(),
        "2.0.0",
        false,
    );
    let output = run(root, "1", "5", false);
    responder.join().unwrap();
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(fs::read_to_string(marker(root))
        .unwrap()
        .contains("no startup progress"));
}

#[test]
fn undrained_stderr_does_not_block_marker_or_fallback() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "head -c 4194304 /dev/zero >&2; sleep 4");
    let output = Command::new("python3")
        .args([
            "-c",
            r#"
import subprocess, sys
with subprocess.Popen([sys.argv[1], 'serve', '--config', 'not-used'], stderr=subprocess.PIPE) as p:
    try:
        assert p.wait(timeout=3) == 37
    except subprocess.TimeoutExpired:
        p.kill()
        raise AssertionError('fallback did not exit with stderr undrained')
"#,
            env!("CARGO_BIN_EXE_wrq"),
        ])
        .env("WRQ_ROOT", root)
        .env("WRQ_READY_STALL_SECS", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(fs::read_to_string(marker(root))
        .unwrap()
        .contains("no startup progress"));
}

// Exec the responder, so SO_PEERCRED sees the selected PID rather than the test's PID.
fn legacy(root: &Path, version: &str, recovering: bool, end: &str) {
    fs::write(root.join("legacy.py"), format!(r#"
import json, os, socket, time
with socket.socket(socket.AF_UNIX) as listener:
    listener.bind('coordinator.sock')
    listener.listen()
    deadline = time.monotonic() + 1.3
    while (left := deadline - time.monotonic()) > 0:
        listener.settimeout(left)
        try:
            peer, _ = listener.accept()
        except TimeoutError:
            break
        with peer:
            while peer.recv(4096):
                pass
            time.sleep(0.25)
            reply = {{'runner_version': os.environ['WRQ_VERSION'], 'recovering': {count}, 'code': 0}}
            try:
                peer.sendall((json.dumps(reply) + '\n').encode())
            except BrokenPipeError:
                pass
{end}
"#, count = if recovering { "1" } else { "None" })).unwrap();
    build(root, version, r#"cd "$WRQ_ROOT"; exec python3 legacy.py"#);
}

#[test]
fn delayed_legacy_reply_is_ready_only_after_recovery() {
    for recovering in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        fallback(root);
        legacy(root, "2.0.0", recovering, "raise SystemExit(38)");
        let output = run(root, "1", "5", false);
        assert_eq!(
            output.status.code(),
            Some(if recovering { 37 } else { 38 }),
            "{output:?}"
        );
        assert_eq!(marker(root).exists(), recovering);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn final_image_timeout_exits_with_stderr_already_full() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let output = Command::new("python3")
        .args([
            "-c",
            r#"
import fcntl, os, subprocess, sys
os.mkfifo('config')
read, write = os.pipe()
os.write(write, b'x' * fcntl.fcntl(write, fcntl.F_GETPIPE_SZ))
with subprocess.Popen([sys.argv[1], 'serve', '--config', 'config'], stderr=write) as p:
    try:
        assert p.wait(timeout=4) == 70
    except subprocess.TimeoutExpired:
        p.kill()
        raise AssertionError('terminal launcher error blocked on stderr')
"#,
            env!("CARGO_BIN_EXE_wrq"),
        ])
        .current_dir(dir.path())
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_STALL_SECS", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
#[cfg(target_os = "linux")]
fn final_image_start_is_also_bounded() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = dir.path().join("config");
    assert!(Command::new("mkfifo")
        .arg(&config)
        .status()
        .unwrap()
        .success());
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config"])
        .arg(config)
        .env("WRQ_ROOT", dir.path())
        .env("WRQ_READY_STALL_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("image service: no startup progress"));
}

#[test]
#[cfg(target_os = "linux")]
fn visible_legacy_exec_is_diagnosed_without_marking_a_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    legacy(
        root,
        "1.0.0",
        false,
        r#"
open('switched', 'w').close()
os.execl('versions/2.0.0/wrq', 'wrq', '2')
"#,
    );
    build(
        root,
        "1.0.0",
        r#"
if [ -f "$WRQ_ROOT/switched" ]; then step 'service up' null; exit 37; fi
cd "$WRQ_ROOT"; exec python3 legacy.py
"#,
    );
    let target = root.join("versions/2.0.0");
    fs::create_dir(&target).unwrap();
    fs::copy("/bin/sleep", target.join("wrq")).unwrap();
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(70), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("without a handover record"));
    assert!(!marker(root).exists());
    assert!(!root.join("versions/1.0.0/bad").exists());
}

#[test]
fn launcher_refuses_executable_outside_its_version_directory() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "step 'service up' null; exit 38");
    let binary = root.join("versions/2.0.0/wrq");
    fs::rename(&binary, root.join("outside")).unwrap();
    std::os::unix::fs::symlink("../../outside", binary).unwrap();
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("outside its version directory"));
    assert!(!marker(root).exists());
}

#[test]
fn handover_identifies_a_target_that_exits_between_polls() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    build(&root, "2.0.0", "exit 38");
    fs::rename(root.join("versions/2.0.0"), root.join("staged")).unwrap();
    build(
        &root,
        "1.0.0",
        r#"
step 'service up' null
if [ -f "$WRQ_ROOT/switched" ]; then exit 37; fi
sleep 0.2
mv "$WRQ_ROOT/staged" "$WRQ_ROOT/versions/2.0.0"
touch "$WRQ_ROOT/switched"
handover 2.0.0 8be67edc-af3c-475c-aabf-f9cc99889f8c
exec "$WRQ_ROOT/versions/2.0.0/wrq"
"#,
    );
    let output = run(&root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(fs::read_to_string(marker(&root)).unwrap().contains("38"));
    assert!(!root.join("versions/1.0.0/bad").exists());
}

#[test]
fn launcher_catches_up_across_an_entire_unobserved_handover() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    build(&root, "3.0.0", "kill -CONT \"$PPID\"; exit 39");
    build(
        &root,
        "2.0.0",
        r#"
step 'service up' null
if [ -z "$WRQ_HANDOVER_ID" ]; then exit 37; fi
handover 3.0.0 96fc0adc-6058-400e-9652-16ab0af43f54
exec "$WRQ_ROOT/versions/3.0.0/wrq"
"#,
    );
    for v in ["2.0.0", "3.0.0"] {
        fs::rename(root.join("versions").join(v), root.join(v)).unwrap();
    }
    build(
        &root,
        "1.0.0",
        r#"
step 'service up' null
sleep 0.1
kill -STOP "$PPID"
mv "$WRQ_ROOT/2.0.0" "$WRQ_ROOT/3.0.0" "$WRQ_ROOT/versions"
handover 2.0.0 dfc57631-b7f5-4dba-9a49-ea3b86114f7d
exec "$WRQ_ROOT/versions/2.0.0/wrq"
"#,
    );
    let output = run(&root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(fs::read_to_string(root.join("versions/3.0.0/failed"))
        .unwrap()
        .contains("39"));
    assert!(!marker(&root).exists());
}

#[test]
fn launcher_diagnoses_an_escaping_manifest_before_reading_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fallback(root);
    build(root, "2.0.0", "exit 38");
    let path = root.join("versions/2.0.0/manifest.toml");
    fs::remove_file(&path).unwrap();
    fs::write(root.join("outside"), "not valid TOML").unwrap();
    std::os::unix::fs::symlink("../../outside", path).unwrap();
    let output = run(root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37));
    assert!(String::from_utf8_lossy(&output.stderr).contains("manifest.toml resolves outside"));
}

#[test]
fn returning_to_a_version_does_not_reuse_its_readiness() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    build(
        &root,
        "2.0.0",
        r#"
step 'service up' null
if [ -z "$WRQ_HANDOVER_ID" ]; then exit 37; fi
sleep 0.2
handover 1.0.0 312a5906-76b4-45f0-b6ff-0a57adff70af
exec "$WRQ_ROOT/versions/1.0.0/wrq"
"#,
    );
    fs::rename(root.join("versions/2.0.0"), root.join("staged")).unwrap();
    build(
        &root,
        "1.0.0",
        r#"
if [ -n "$WRQ_HANDOVER_ID" ]; then
    mv "$WRQ_ROOT/stale" "$WRQ_ROOT/startup.json"
    sleep 2
    exit 39
fi
step 'service up' null
cp "$WRQ_ROOT/startup.json" "$WRQ_ROOT/stale"
sleep 0.2
mv "$WRQ_ROOT/staged" "$WRQ_ROOT/versions/2.0.0"
handover 2.0.0 78ed675e-2960-4617-80d1-f1c6ccdbe35b
exec "$WRQ_ROOT/versions/2.0.0/wrq"
"#,
    );
    let output = run(&root, "1", "5", false);
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert!(fs::read_to_string(root.join("versions/1.0.0/failed"))
        .unwrap()
        .contains("no startup step"));
    assert!(!marker(&root).exists());
}
