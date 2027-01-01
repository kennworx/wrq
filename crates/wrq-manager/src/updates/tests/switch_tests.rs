use crate::switch::{
    adopt, binary_of, inherited, newer_than, order, running_version, set_inherited,
};
use crate::{Manager, Request, SqliteStore, Store};
use sha2::Digest;
use std::{
    ffi::OsString,
    fs,
    io::Cursor,
    os::{
        fd::{AsRawFd, IntoRawFd},
        unix::{ffi::OsStringExt, fs::PermissionsExt, net::UnixListener},
    },
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const ONE_CPU: &str = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";

/// Put a `wrq` of `version` in the volume, executable or not, with the manifest that says what it
/// reports for `version --check`.
fn place(root: &Path, version: &str, mode: u32) {
    let binary = binary_of(root, version);
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(
        &binary,
        format!("#!/bin/sh\necho '{}'\n", crate::check_line()),
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
    fs::write(
        binary.with_file_name("manifest.toml"),
        format!(
            "version = '{version}'\nprotocol = {}\nledger_schema = {}\n",
            wrq_core::PROTOCOL_VERSION,
            crate::LEDGER_SCHEMA
        ),
    )
    .unwrap();
}

#[test]
fn deploy_reload_refuses_to_switch_to_an_unchecked_newer_version() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "900.0.0", 0o755);
    place(dir.path(), "901.0.0", 0o755);
    fs::write(
        dir.path().join("versions/901.0.0/manifest.toml"),
        format!(
            "version='901.0.0'\nprotocol={}\nledger_schema={}\n",
            wrq_core::PROTOCOL_VERSION,
            crate::LEDGER_SCHEMA + 1
        ),
    )
    .unwrap();
    let mut request = Request::new("reload-version");
    assert!(coordinator
        .handle(&request, 1)
        .unwrap_err()
        .to_string()
        .contains("target"));
    request.id = Some("900.0.0".into());
    let error = coordinator.handle(&request, 1).unwrap_err().to_string();
    assert!(error.contains("901.0.0"), "{error}");
    assert!(coordinator.switching_to.is_none());
    fs::remove_dir_all(dir.path().join("versions/901.0.0")).unwrap();
    fs::write(
        dir.path().join("host.toml"),
        format!("deploy_max_load = 21\n{ONE_CPU}"),
    )
    .unwrap();
    let reply = coordinator.handle(&request, 1).unwrap();
    assert_eq!(reply.switching_to.as_deref(), Some("900.0.0"));
}

fn open(dir: &Path) -> Manager<SqliteStore> {
    fs::write(dir.join("host.toml"), ONE_CPU).unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        wrq_core::HostConfig::parse(ONE_CPU).unwrap(),
        120_000,
    )
    .unwrap();
    coordinator.config_path = Some(dir.join("host.toml"));
    coordinator
}

macro_rules! client_queue_control_parity {
    ($test:ident, $verb:literal, $request_type:ty, $answer_type:ty, $setup:expr) => {
        #[test]
        fn $test() {
            let dir = tempfile::tempdir_in("../../tmp").unwrap();
            let mut coordinator = open(dir.path());
            let mut request = Request::new($verb);
            ($setup)(&mut coordinator, &dir, &mut request);
            let json = serde_json::to_value(&request).unwrap();
            let generated: $request_type = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
            let mut wrong = json;
            wrong["verb"] = serde_json::json!("unexpected");
            serde_json::from_value::<$request_type>(wrong).unwrap_err();
            let reply = coordinator.handle(&request, 10).unwrap();
            let json = serde_json::to_value(reply).unwrap();
            let generated: $answer_type = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(generated).unwrap(), json);
        }
    };
}

client_queue_control_parity!(
    client_queue_hold_parity,
    "queue-hold",
    wrq_api::types::ClientQueueHoldRequest,
    wrq_api::types::ClientQueueStatus,
    |_: &mut Manager<SqliteStore>, _: &tempfile::TempDir, request: &mut Request| {
        request.reason = Some("maintenance".into());
    }
);
client_queue_control_parity!(
    client_queue_release_parity,
    "queue-release",
    wrq_api::types::ClientQueueReleaseRequest,
    wrq_api::types::ClientQueueStatus,
    |coordinator: &mut Manager<SqliteStore>, _: &tempfile::TempDir, _: &mut Request| {
        coordinator.handle(&Request::new("queue-hold"), 1).unwrap();
    }
);
client_queue_control_parity!(
    client_reload_parity,
    "reload",
    wrq_api::types::ClientReloadRequest,
    wrq_api::types::ClientReload,
    |_: &mut Manager<SqliteStore>, dir: &tempfile::TempDir, _: &mut Request| {
        place(dir.path(), "999.0.0", 0o755);
    }
);

#[test]
fn versions_are_ordered_by_their_numbers() {
    assert!(order("0.1.0-1763500000") > order("0.1.0"));
    assert!(order("0.10.0") > order("0.9.0"));
    assert!(order("1.0.0") > order("0.99.99"));
    assert_eq!(order("0.1.0"), order("v0.1.0"));
    assert_eq!(order("latest"), Vec::<u64>::new());
}

#[test]
fn the_newest_executable_version_above_the_running_one_is_chosen() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    place(dir.path(), "0.1.0", 0o755);
    place(dir.path(), "0.2.0", 0o755);
    place(dir.path(), "0.3.0", 0o755);
    place(dir.path(), "0.4.0", 0o644);
    place(dir.path(), "latest", 0o755);
    fs::write(dir.path().join("versions/0.5.0"), "a file, not a version").unwrap();
    fs::create_dir(dir.path().join("versions/0.6.0")).unwrap();
    fs::create_dir(
        dir.path()
            .join("versions")
            .join(OsString::from_vec(vec![0xff, b'9'])),
    )
    .unwrap();
    assert_eq!(
        newer_than(dir.path(), "0.1.0").unwrap().as_deref(),
        Some("0.3.0")
    );
    assert_eq!(newer_than(dir.path(), "0.3.0").unwrap(), None);
    assert_eq!(newer_than(dir.path(), "0.3.1").unwrap(), None);
}

#[test]
fn an_unreadable_versions_directory_is_an_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(dir.path().join("versions"), "a file, not a directory").unwrap();
    newer_than(dir.path(), "0.1.0").unwrap_err();
}

#[test]
fn no_versions_directory_is_nothing_to_switch_to() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(newer_than(dir.path(), "0.1.0").unwrap(), None);
}

#[test]
fn undo_reload_clears_only_the_new_reservation() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = open(root);
    let version = "999.0.0";
    place(root, version, 0o755);
    let marker = crate::handover::pending(root, version);
    crate::handover::reserve(root, version).unwrap();
    coordinator.switching_to = Some(version.into());
    coordinator.undo_reload_switch(Some(version.into()), true);
    assert!(marker.is_file());
    coordinator.undo_reload_switch(None, true);
    assert!(coordinator.switching_to.is_none());
    assert!(!marker.exists());

    fs::create_dir(&marker).unwrap();
    coordinator.switching_to = Some(version.into());
    coordinator.undo_reload_switch(None, true);
    assert!(coordinator.switching_to.is_none());
    assert!(marker.is_dir(), "an I/O failure leaves the target excluded");
}

#[test]
fn handover_reload_refuses_a_legacy_target_before_drain() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "999.0.0", 0o755);
    fs::write(
        binary_of(dir.path(), "999.0.0"),
        format!(
            "#!/bin/sh\necho '{{\"protocol\":{},\"ledger_schema\":{}}}'\n",
            wrq_core::PROTOCOL_VERSION,
            crate::LEDGER_SCHEMA
        ),
    )
    .unwrap();
    let error = coordinator
        .reload_and_plan_switch(Some("999.0.0"))
        .unwrap_err();
    assert!(error.to_string().contains("unit restart"), "{error:#}");
    assert!(coordinator.switching_to.is_none());
}

#[test]
fn supervised_reload_cannot_authorize_a_legacy_pruner_before_the_first_pin() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = open(root);
    std::env::set_var(crate::handover::TOKEN_ENV, "pin-test");
    std::env::set_var(crate::handover::HANDOVER_SUPPORTED, "1");
    let version = "999.0.0";
    place(root, version, 0o755);
    let binary = binary_of(root, version);
    let mut facts = crate::Facts::of_this_build();
    facts.retention_pins = false;
    fs::write(
        &binary,
        format!(
            "#!/bin/sh\necho '{}'\n",
            serde_json::to_string(&facts).unwrap()
        ),
    )
    .unwrap();
    let mut history = crate::FallbackHistory::default();
    history.save(root).unwrap();
    let authorization = coordinator.reload_and_plan_switch(Some(version));
    // Publish the first pin between the request and the point where the service would exec.
    history.good.enroll("1.0.0", &crate::Facts::of_this_build());
    history.save(root).unwrap();
    let error = authorization.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot honor known-good build pins"),
        "{error:#}"
    );
    assert!(coordinator.take_switch(&AtomicBool::new(false)).is_none());
    assert!(!crate::handover::pending(root, version).exists());
}

#[test]
fn a_reload_names_the_newer_version_it_will_switch_to() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let reply = coordinator.handle(&Request::new("reload"), 1).unwrap();
    assert_eq!(reply.switching_to, None);
    assert_eq!(coordinator.switching_to, None);

    place(dir.path(), "999.0.0", 0o755);
    let reply = coordinator.handle(&Request::new("reload"), 2).unwrap();
    assert_eq!(reply.switching_to.as_deref(), Some("999.0.0"));
    assert_eq!(coordinator.switching_to.as_deref(), Some("999.0.0"));
}

#[test]
fn deploy_hold_allows_a_target_bound_switch_when_drained() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let root = dir.path();
    let version = "999.0.0";
    let mut hold = Request::new("deploy-hold");
    hold.reason = Some("deploying test".into());
    hold.hold_limit_minutes = Some(1);
    coordinator.handle(&hold, 1_000).unwrap();
    let mut reload = Request::new("deploy-reload");
    reload.reason.clone_from(&hold.reason);
    assert_eq!(coordinator.handle(&reload, 2_000).unwrap().progress, "");
    place(root, version, 0o755);
    let binary = binary_of(root, version);
    let marker = binary.with_file_name(crate::switch::FAILED);
    reload.id = Some(version.into());
    let error = coordinator.handle(&reload, 2_001).unwrap_err();
    assert!(error.to_string().contains("not published for this deploy"));
    fs::write(&marker, "deploy pending: deploying earlier\n").unwrap();
    let error = coordinator.handle(&reload, 2_002).unwrap_err();
    assert!(error.to_string().contains("not published for this deploy"));
    fs::write(&marker, "deploy pending: deploying test\n").unwrap();
    place(root, "999.1.0", 0o755);
    let error = coordinator.handle(&reload, 2_003).unwrap_err();
    assert!(error.to_string().contains("not newer than 999.1.0"));
    fs::remove_dir_all(root.join("versions/999.1.0")).unwrap();
    let reply = coordinator.handle(&reload, 2_004).unwrap();
    assert_eq!(reply.switching_to.as_deref(), Some(version));
    assert!(marker.exists(), "the guard stays in place through planning");
    coordinator.expire_deploy_hold(61_000).unwrap();
    assert!(coordinator.state.queue_hold().is_some());
}

#[test]
fn guarded_deploy_exec_reaches_target_after_publishing_handover() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "updates::switch_tests::guarded_deploy_exec_in_child",
        ])
        .env("WRQ_TEST_GUARDED_DEPLOY", dir.path())
        .env(crate::handover::TOKEN_ENV, "deploy-test-token")
        .env(crate::handover::HANDOVER_SUPPORTED, "1")
        .env_remove(crate::handover::ID_ENV)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let handover = crate::Handover::read(dir.path()).unwrap().pop().unwrap();
    assert_eq!(handover.target, "999.0.0");
    assert_eq!(handover.token, "deploy-test-token");
    assert_eq!(handover.pid, pid);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&format!("target saw {}\n", handover.id))
    );
}

#[test]
fn guarded_deploy_exec_in_child() {
    let Some(root) = std::env::var_os("WRQ_TEST_GUARDED_DEPLOY") else {
        return;
    };
    let root = Path::new(&root);
    let mut coordinator = open(root);
    let version = "999.0.0";
    place(root, version, 0o755);
    let binary = binary_of(root, version);
    fs::write(
        &binary,
        format!(
            r#"#!/bin/sh
set -eu
if [ "${{1:-}}" = version ]; then
    echo '{}'
    exit 0
fi
[ "$WRQ_VERSION" = '999.0.0' ]
dir=${{0%/*}}
[ ! -e "$dir/failed" ]
[ ! -e "$dir/handover-pending" ]
python3 - "$WRQ_TEST_GUARDED_DEPLOY/handover.sqlite" "$WRQ_HANDOVER_ID" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute('SELECT id FROM handovers ORDER BY seq DESC LIMIT 1').fetchone() == (sys.argv[2],)
PY
printf 'target saw %s\n' "$WRQ_HANDOVER_ID"
"#,
            crate::check_line()
        ),
    )
    .unwrap();
    let marker = binary.with_file_name(crate::switch::FAILED);
    fs::write(&marker, "deploy pending: deploying test\n").unwrap();
    let mut hold = Request::new("deploy-hold");
    hold.reason = Some("deploying test".into());
    hold.hold_limit_minutes = Some(1);
    coordinator.handle(&hold, 1_000).unwrap();
    let mut request = Request::new("deploy-reload");
    request.id = Some(version.into());
    request.reason = hold.reason;
    coordinator.handle(&request, 2_000).unwrap();
    assert!(marker.is_file());
    assert!(crate::handover::pending(root, version).is_file());
    let planned = coordinator.take_switch(&AtomicBool::new(false)).unwrap();
    let listener = UnixListener::bind(root.join("a.sock")).unwrap();
    let error = crate::Switch::new(root, planned, listener).exec(["wrq".into(), "serve".into()]);
    panic!("guarded deploy did not exec: {error:#}");
}

#[test]
fn probe_crossing_deploy_deadline_refuses_the_switch() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = open(root);
    let version = "999.0.0";
    let mut hold = Request::new("deploy-hold");
    hold.reason = Some("deploying test".into());
    hold.hold_limit_minutes = Some(1);
    coordinator.handle(&hold, 1_000).unwrap();
    place(root, version, 0o755);
    let binary = binary_of(root, version);
    fs::write(
        &binary,
        format!(
            "#!/bin/sh\nsleep 0.1\ntouch \"$0.checked\"\necho '{}'\n",
            crate::check_line()
        ),
    )
    .unwrap();
    let marker = binary.with_file_name(crate::switch::FAILED);
    fs::write(&marker, "deploy pending: deploying test\n").unwrap();
    let mut reload = Request::new("deploy-reload");
    reload.reason = hold.reason;
    reload.id = Some(version.into());
    fs::write(
        root.join("host.toml"),
        format!("deploy_max_load = 21\n{ONE_CPU}"),
    )
    .unwrap();
    let old_config = coordinator.state.ledger.config().clone();
    let result = coordinator.handle(&reload, 60_999);
    assert!(binary.with_file_name("wrq.checked").is_file());
    assert_eq!(
        result.unwrap_err().to_string(),
        "queue hold expired after 1m; queue released"
    );
    assert!(coordinator.switching_to.is_none());
    assert!(coordinator.state.queue_hold().is_none());
    assert!(marker.is_file());
    assert_eq!(newer_than(root, &running_version()).unwrap(), None);
    assert_eq!(coordinator.state.ledger.config(), &old_config);
    drop(coordinator);
    let saved = SqliteStore::open(&root.join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(saved.queue_hold().is_none());
    assert_eq!(saved.ledger.config(), &old_config);
}

#[test]
fn interrupted_or_expired_deploy_publication_cannot_be_reloaded() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = open(root);
    let mut hold = Request::new("deploy-hold");
    hold.reason = Some("deploying test".into());
    hold.hold_limit_minutes = Some(1);
    coordinator.handle(&hold, 1_000).unwrap();
    let mut reload = Request::new("deploy-reload");
    reload.reason = hold.reason;
    assert_eq!(coordinator.handle(&reload, 2_000).unwrap().progress, "");
    place(root, "999.0.0", 0o755);
    let marker = binary_of(root, "999.0.0").with_file_name(crate::switch::FAILED);
    fs::write(&marker, "deploy pending: deploying test\n").unwrap();

    // The client can disappear after the copy. Neither explicit nor untargeted reload can pick it.
    let mut target = Request::new("reload-version");
    target.id = Some("999.0.0".into());
    let error = coordinator.handle(&target, 2_001).unwrap_err();
    assert!(error
        .to_string()
        .contains("reload would select no newer version"));
    assert!(coordinator
        .handle(&Request::new("reload"), 2_002)
        .unwrap()
        .switching_to
        .is_none());
    reload.id = target.id;
    let error = coordinator.handle(&reload, 61_000).unwrap_err();
    assert!(error.to_string().contains("queue hold expired after 1m"));
    assert!(coordinator.state.queue_hold().is_none());
    assert!(coordinator.switching_to.is_none());
    assert!(marker.is_file());
    drop(coordinator);
    let mut restarted = open(root);
    assert!(restarted
        .handle(&Request::new("reload"), 61_001)
        .unwrap()
        .switching_to
        .is_none());
}

#[test]
fn deploy_activation_preserves_failure_evidence_and_reports_io_errors() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let binary = dir.path().join("wrq");
    let marker = binary.with_file_name(crate::switch::FAILED);
    crate::switch::activate_deploy(&binary).unwrap();
    fs::write(&marker, "a startup failure\n").unwrap();
    assert!(crate::switch::activate_deploy(&binary).is_err());
    assert_eq!(fs::read_to_string(&marker).unwrap(), "a startup failure\n");
    fs::remove_file(&marker).unwrap();
    fs::create_dir(&marker).unwrap();
    let listener = UnixListener::bind(dir.path().join("a.sock")).unwrap();
    let mut switch = crate::Switch::new(dir.path(), "999.0.0".into(), listener);
    switch.binary = binary;
    let error = switch.exec([OsString::from("wrq")]);
    assert_eq!(
        error.to_string(),
        "cannot activate guarded deploy candidate"
    );
}

#[test]
fn the_version_verb_names_the_version_the_service_runs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let reply = coordinator.handle(&Request::new("version"), 1).unwrap();
    assert_eq!(reply.runner_version, Some(running_version()));
    assert_eq!(
        reply.runner_usage.is_some(),
        cfg!(target_os = "linux"),
        "the version verb says what the runner uses, where `/proc` can be read"
    );
    assert_eq!(reply.switching_to, None);
}

#[test]
fn inventory_names_bad_and_schema_skipped_versions() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    for name in ["1.0.0", "2.0.0", "3.0.0", "4.0.0"] {
        place(dir.path(), name, 0o755);
    }
    fs::write(
        dir.path().join("versions/3.0.0/bad"),
        "4.0.0\nconfig refused\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("versions/4.0.0/manifest.toml"),
        format!(
            "version='4.0.0'\nprotocol={}\nledger_schema=0\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    let revision = coordinator.revision;
    let reply = coordinator.handle(&Request::new("versions"), 1).unwrap();
    assert_eq!(coordinator.revision, revision, "inventory is read-only");
    assert_eq!(
        reply.runner_pruning.as_deref(),
        Some("pruning skipped: launcher protocol unknown")
    );
    let versions = reply.runner_versions.unwrap();
    assert_eq!(versions.len(), 4);
    assert_eq!(versions[0].version, "4.0.0");
    assert_eq!(versions[0].skipped.as_deref(), Some("ledger_schema older"));
    assert_eq!(
        versions[1].bad.as_deref(),
        Some("config refused (recorded when newest 4.0.0; a newer candidate permits retry)")
    );
    assert_eq!(versions[1].protocol, Some(wrq_core::PROTOCOL_VERSION));
    assert_eq!(versions[1].ledger_schema, Some(crate::LEDGER_SCHEMA));
}

#[test]
fn the_version_verb_gives_the_checksum_of_the_client_it_would_serve() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), &running_version(), 0o755);
    let reply = coordinator.handle(&Request::new("version"), 1).unwrap();
    let binary = crate::binary_of(dir.path(), &running_version());
    let bytes = fs::read(&binary).unwrap();
    assert_eq!(reply.runner_client_path.as_deref(), binary.to_str());
    assert_eq!(
        reply.runner_sha256,
        Some(format!("{:x}", sha2::Sha256::digest(bytes)))
    );
}

#[test]
fn a_refused_config_switches_nothing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "999.0.0", 0o755);
    fs::write(dir.path().join("host.toml"), "[cpus\n").unwrap();
    coordinator.handle(&Request::new("reload"), 1).unwrap_err();
    assert_eq!(coordinator.switching_to, None);
}

#[test]
fn a_reload_during_recovery_cannot_plan_a_switch() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "999.0.0", 0o755);
    coordinator.recovering = Some(1);
    let result = coordinator.reload_and_plan_switch(None).unwrap_err();
    assert!(result.to_string().contains("recovering"));
    coordinator.reload_on_signal();
    assert_eq!(coordinator.switching_to, None);
    coordinator.recovering = None;
    coordinator.reload_on_signal();
    assert_eq!(coordinator.switching_to.as_deref(), Some("999.0.0"));
}

#[test]
fn a_hangup_plans_the_switch_too() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "999.0.0", 0o755);
    coordinator.reload_on_signal();
    assert_eq!(coordinator.switching_to.as_deref(), Some("999.0.0"));
}

#[test]
fn an_inherited_listener_is_adopted_and_kept_from_the_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let socket = dir.path().join("a.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let before = listener.local_addr().unwrap();
    set_inherited(listener.as_raw_fd(), true).unwrap();
    assert!(inherited(listener.as_raw_fd()));
    let fd = listener.into_raw_fd();

    let adopted = adopt(Some(&fd.to_string())).unwrap();
    assert_eq!(
        adopted.local_addr().unwrap().as_pathname(),
        before.as_pathname()
    );
    // Closed on exec again, so no job's process inherits the service's socket.
    assert!(!inherited(adopted.as_raw_fd()));
}

#[test]
fn a_stale_or_absent_descriptor_is_not_adopted() {
    assert!(adopt(None).is_none());
    assert!(adopt(Some("not a number")).is_none());
    assert!(adopt(Some("9999")).is_none());
}

/// The service ends with the switch to make, still holding its socket, when `reload` finds a newer
/// version; and a binary that cannot start comes back as the error, not as a vanished process.
#[test]
fn a_reload_ends_the_service_with_a_switch_that_holds_the_socket() {
    let _engine = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    fs::write(root.join("host.toml"), ONE_CPU).unwrap();
    place(&root, "999.0.0", 0o755);
    let (requested, stop) = (
        AtomicBool::new(false),
        std::sync::Arc::new(AtomicBool::new(false)),
    );
    let reload = crate::Reload {
        path: root.join("host.toml"),
        requested: &requested,
    };
    let (switch, reply) = std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                wrq_core::HostConfig::parse(ONE_CPU).unwrap(),
                wrq_runner::RunnerConfig::default(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                Some(&reload),
                None,
            )
        });
        let started = Instant::now();
        while !crate::Startup::read(&root).is_some_and(|report| report.step == "service up") {
            assert!(started.elapsed() < Duration::from_secs(5));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        let input = format!(
            "{}\n",
            serde_json::to_string(&Request::new("reload")).unwrap()
        );
        let mut output = Vec::new();
        crate::proxy(&root, "reload", Cursor::new(input), &mut output).unwrap();
        let reply: crate::Response = serde_json::from_slice(&output).unwrap();
        (service.join().unwrap().unwrap().unwrap(), reply)
    });
    assert_eq!(reply.switching_to.as_deref(), Some("999.0.0"));
    assert_eq!(switch.version(), "999.0.0");
    assert_eq!(switch.binary, binary_of(&root, "999.0.0"));
    assert!(
        root.join("coordinator.sock").exists(),
        "the socket stays for the new version"
    );

    let mut switch = switch;
    switch.binary = root.join("missing");
    switch.previous = None;
    let error = switch.exec([OsString::from("wrq"), OsString::from("serve")]);
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(error.to_string(), "cannot start version 999.0.0");
}

#[test]
fn a_fault_looking_for_versions_leaves_the_config_as_it_was() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    fs::write(dir.path().join("versions"), "a file, not a directory").unwrap();
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let general = |coordinator: &Manager<SqliteStore>| {
        coordinator
            .state
            .ledger
            .config()
            .home(wrq_core::Side::General)
            .to_vec()
    };
    coordinator.handle(&Request::new("reload"), 1).unwrap_err();
    assert_eq!(general(&coordinator), [0], "the verb applied nothing");
    coordinator.reload_on_signal();
    assert_eq!(general(&coordinator), [0], "the hangup applied nothing");
    let saved = SqliteStore::open(&dir.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap();
    assert!(saved.is_none_or(|saved| saved.ledger.config().home(wrq_core::Side::General) == [0]));
    assert_eq!(coordinator.switching_to, None);
}

#[test]
fn a_version_given_up_is_not_switched_to_again() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    place(dir.path(), "0.2.0", 0o755);
    place(dir.path(), "0.3.0", 0o755);
    crate::switch_guard::give_up(dir.path(), "0.3.0", "did not become ready");
    assert_eq!(
        newer_than(dir.path(), "0.1.0").unwrap().as_deref(),
        Some("0.2.0")
    );
}

/// A version that fails the check is refused by the verb and by the hangup, and applies nothing: not
/// the switch and not the host config read with it.
#[test]
fn a_version_that_fails_the_check_is_refused_and_nothing_is_applied() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    place(dir.path(), "999.0.0", 0o755);
    fs::write(
        dir.path().join("versions/999.0.0/manifest.toml"),
        "version = '999.0.0'\nprotocol = 99\nledger_schema = 1\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let message = format!(
        "{:#}",
        coordinator.handle(&Request::new("reload"), 1).unwrap_err()
    );
    assert!(message.contains("version 999.0.0 is refused"), "{message}");
    assert!(message.contains("protocol 99"), "{message}");
    coordinator.reload_on_signal();
    assert_eq!(coordinator.switching_to, None);
    assert_eq!(
        coordinator
            .state
            .ledger
            .config()
            .home(wrq_core::Side::General),
        [0],
        "the config read with it was not applied"
    );
}

/// A binary that cannot start is given up, recorded, and the version before it is started again; when
/// that cannot start either the error says both.
#[test]
fn a_binary_that_cannot_start_is_recorded_and_the_previous_one_is_tried() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    place(&root, "999.0.0", 0o755);
    let listener = UnixListener::bind(root.join("a.sock")).unwrap();
    let mut switch = crate::Switch::new(&root, "999.0.0".to_owned(), listener);
    switch.binary = root.join("missing");
    switch.previous = Some(root.join("also-missing"));
    let error = switch.exec([OsString::from("wrq")]);
    let message = format!("{error:#}");
    assert!(
        message.contains("cannot start version 999.0.0"),
        "{message}"
    );
    assert!(message.contains("again"), "{message}");
    let marker = binary_of(&root, "999.0.0").with_file_name("failed");
    assert!(fs::read_to_string(marker).unwrap().contains("cannot start"));
}
