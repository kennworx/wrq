use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const OLD: &str = "1.0.0-1234567-20261216T000008Z";
const RUNNING: &str = "6.0.0-abcdef1-20261216T000010Z";
const STAGED: &str = "6.0.0-1234567-20261216T000011Z";

fn builds(root: &Path) {
    for version in [OLD, "2.0.0", "3.0.0", "4.0.0", "5.0.0", RUNNING, STAGED] {
        let dir = root.join("versions").join(version);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("wrq"), "binary").unwrap();
        fs::write(
            dir.join("manifest.toml"),
            format!("version = '{version}'\nprotocol = 5\nledger_schema = 1\n"),
        )
        .unwrap();
    }
    fs::write(
        root.join("versions").join(STAGED).join("failed"),
        "staged: not yet applied\n",
    )
    .unwrap();
    fs::create_dir(root.join("versions/0.9.0")).unwrap();
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "service did not complete the pass"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn service(root: &Path, runner_only: bool, keep: usize, ready_seconds: &str, early: bool) {
    std::env::set_var("WRQ_VERSION", RUNNING);
    std::env::set_var("WRQ_LAUNCHER_VERSION", RUNNING);
    std::env::set_var("WRQ_LAUNCHER_PROTOCOL", "5");
    std::env::set_var("WRQ_READY_SECS", ready_seconds);
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let path = root.to_owned();
    let config = wrq_runner::RunnerConfig {
        image_names: vec!["wrq-job:current".into()],
        image_keep_versions: keep,
        ..Default::default()
    };
    let handle = std::thread::spawn(move || {
        if runner_only {
            crate::runner_service::serve_inner(
                &path,
                config,
                crate::ArchiveLimits::default(),
                &thread_stop,
                Duration::from_millis(30),
            )
        } else {
            crate::service::serve_inner(
                &path,
                crate::store_tests::state().ledger.config().clone(),
                config,
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_millis(30),
                &thread_stop,
                None,
                None,
            )
            .map(|_| ())
        }
    });
    let schedule = root.join("versions/image-prune-schedule.sqlite");
    wait_until(|| schedule.exists());
    if early {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(300));
        assert!(root.join("versions").join(OLD).join("wrq").exists());
    } else {
        wait_until(|| !root.join("versions").join(OLD).exists());
    }
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap().unwrap();
    for key in [
        "WRQ_VERSION",
        "WRQ_LAUNCHER_VERSION",
        "WRQ_LAUNCHER_PROTOCOL",
        "WRQ_READY_SECS",
    ] {
        std::env::remove_var(key);
    }
}

#[test]
fn the_switch_path_respects_keep_versions() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path());
    service(dir.path(), false, 5, "0", false);
    for name in ["2.0.0", "3.0.0", "4.0.0", "5.0.0", RUNNING, STAGED] {
        assert!(dir.path().join("versions").join(name).join("wrq").exists());
    }
}

#[test]
fn an_unknown_build_is_never_removed_by_the_switch_path() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path());
    service(dir.path(), false, 1, "0", false);
    assert!(dir.path().join("versions/0.9.0").is_dir());
}

#[test]
fn a_launcher_fallback_is_kept_for_the_launcher_interval() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    builds(dir.path());
    service(dir.path(), false, 1, "2", true);
    assert!(dir.path().join("versions").join(OLD).join("wrq").exists());
}

#[test]
fn both_service_modes_run_the_guarded_pass() {
    let _fake = wrq_runner::MockEngine::install();
    for runner_only in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        builds(dir.path());
        let started = Instant::now();
        service(dir.path(), runner_only, 1, "1", false);
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert!(dir
            .path()
            .join("versions")
            .join(RUNNING)
            .join("wrq")
            .exists());
        assert!(dir.path().join("versions/0.9.0").exists());
    }
}
