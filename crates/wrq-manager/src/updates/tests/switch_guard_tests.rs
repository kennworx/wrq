use crate::switch::{binary_of, FAILED};
use crate::switch_guard::{finalize, give_up, Armed};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn versions(root: &Path, names: &[&str]) {
    for name in names {
        fs::create_dir_all(binary_of(root, name).parent().unwrap()).unwrap();
    }
}

fn left(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("versions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn armed(previous: &Path) -> Armed {
    Armed::from_vars(
        Some(previous.display().to_string()),
        Some("0.1.0".to_owned()),
    )
    .unwrap()
}

#[test]
fn an_armed_process_needs_both_variables() {
    assert!(Armed::from_vars(None, Some("1".into())).is_none());
    assert!(Armed::from_vars(Some("/x".into()), None).is_none());
    assert_eq!(
        armed(Path::new("/x")).previous,
        Path::new("/x").to_path_buf()
    );
    // This test process was not started by a switch.
    assert!(Armed::from_env().is_none());
}

#[test]
fn giving_up_a_version_records_why_in_its_directory() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    versions(dir.path(), &["0.2.0"]);
    give_up(dir.path(), "0.2.0", "did not become ready in 5s");
    let marker = binary_of(dir.path(), "0.2.0").with_file_name(FAILED);
    assert_eq!(
        fs::read_to_string(marker).unwrap(),
        "did not become ready in 5s\n"
    );
    // A version that is not there cannot hold the record: said, not fatal.
    give_up(dir.path(), "0.9.0", "gone");
}

#[test]
fn watch_reports_a_rollback_that_cannot_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let version = crate::switch::running_version();
    versions(dir.path(), &[&version]);
    armed(&dir.path().join("missing"))
        .watch_with(dir.path(), Duration::ZERO, false)
        .join()
        .unwrap();
    let marker = binary_of(dir.path(), &version).with_file_name(FAILED);
    assert!(marker.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn a_full_stderr_pipe_does_not_block_startup_or_rollback() {
    with_stderr_pipe("rollback", 0);
}

#[test]
#[cfg(target_os = "linux")]
fn startup_diagnostics_leave_stderr_room_for_ledger_open() {
    with_stderr_pipe("open", 64);
}

#[cfg(target_os = "linux")]
fn with_stderr_pipe(mode: &str, spare: usize) {
    use std::{
        io::Write,
        os::fd::AsRawFd,
        process::{Command, Stdio},
    };

    if let Some(root) = std::env::var_os("WRQ_TEST_BLOCKED_STDERR") {
        let root = Path::new(&root);
        crate::switch_guard::startup_step(root, "ledger open");
        if mode == "open" {
            // Synchronize with the diagnostic writer before the real store emits its vacuum line.
            give_up(
                root,
                &crate::switch::running_version(),
                "test diagnostic barrier",
            );
            crate::SqliteStore::open(&root.join("state.sqlite")).unwrap();
            let log = root.join("startup.log");
            while !fs::read_to_string(&log)
                .is_ok_and(|text| text.contains("test diagnostic barrier"))
            {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
            }
            return;
        }
        let _error =
            armed(Path::new("/bin/true")).expire(root, &AtomicBool::new(false), Duration::ZERO);
        panic!("expected to exec the previous binary");
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let version = crate::switch::running_version();
    versions(dir.path(), &[&version]);
    let (read, mut write) = std::io::pipe().unwrap();
    #[expect(
        unsafe_code,
        reason = "read the capacity of this test's live pipe descriptor"
    )]
    let capacity = {
        // SAFETY: the descriptor is open and F_GETPIPE_SZ takes no additional argument.
        unsafe { libc::fcntl(write.as_raw_fd(), libc::F_GETPIPE_SZ) }
    };
    write
        .write_all(&vec![b'x'; usize::try_from(capacity).unwrap() - spare])
        .unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            if mode == "open" {
                "updates::switch_guard_tests::startup_diagnostics_leave_stderr_room_for_ledger_open"
            } else {
                "updates::switch_guard_tests::a_full_stderr_pipe_does_not_block_startup_or_rollback"
            },
            "--nocapture",
        ])
        .env("WRQ_TEST_BLOCKED_STDERR", dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::from(write))
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("full stderr blocked startup or rollback");
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    };
    drop(read);
    assert!(status.success(), "{status}");
    let marker = binary_of(dir.path(), &version).with_file_name(FAILED);
    let reason = fs::read_to_string(marker).unwrap();
    if mode == "open" {
        assert!(reason.contains("test diagnostic barrier"));
        let log = fs::read_to_string(dir.path().join("startup.log")).unwrap();
        let elapsed = log.lines().find_map(|line| {
            line.strip_prefix("wrq: startup +")?
                .strip_suffix("ms: ledger open")
        });
        assert!(elapsed.is_some_and(|ms| ms.parse::<u64>().is_ok()), "{log}");
    } else {
        assert!(reason.contains("last startup step: ledger open"));
    }
}

#[test]
fn a_version_that_is_ready_in_time_is_left_alone() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let settled = AtomicBool::new(false);
    let ready = armed(&dir.path().join("missing"));
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| ready.expire(dir.path(), &settled, Duration::from_secs(60)));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        settled.store(true, Ordering::Relaxed);
        assert!(waiting.join().unwrap().is_none());
    });
}

#[test]
fn a_version_that_is_not_ready_in_time_is_given_up_and_the_previous_exec_d_back() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    versions(dir.path(), &["0.0.0-test"]);
    let started = Instant::now();
    // The version before it cannot start either, so the exec returns and the error says so.
    let error = armed(&dir.path().join("missing"))
        .expire(
            dir.path(),
            &AtomicBool::new(false),
            Duration::from_millis(200),
        )
        .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert!(format!("{error:#}").contains("cannot go back to version 0.1.0"));
}

#[test]
fn a_service_that_ends_in_error_before_it_is_ready_rolls_back() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let armed = armed(&dir.path().join("missing"));
    let failed = || anyhow::anyhow!("no port");
    let error = Armed::settle::<()>(
        Some(&armed),
        dir.path(),
        &AtomicBool::new(false),
        Err(failed()),
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("cannot go back"));
    // Ended well, not armed, or already ready: the end stands.
    let ready = AtomicBool::new(true);
    assert_eq!(
        Armed::settle(Some(&armed), dir.path(), &AtomicBool::new(false), Ok(7)).unwrap(),
        7
    );
    let unarmed = Armed::settle::<()>(None, dir.path(), &AtomicBool::new(false), Err(failed()));
    assert_eq!(unarmed.unwrap_err().to_string(), "no port");
    let late = Armed::settle::<()>(Some(&armed), dir.path(), &ready, Err(failed()));
    assert_eq!(late.unwrap_err().to_string(), "no port");
    Armed::settle_service(None, dir.path(), Ok(())).unwrap();
}

#[test]
fn apply_settlement_success_wins_before_watchdog() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let settled = AtomicBool::new(false);
    finalize(&settled, || Ok(())).unwrap();
    assert!(armed(&dir.path().join("missing"))
        .expire(dir.path(), &settled, Duration::ZERO)
        .is_none());
}

#[test]
fn apply_settlement_watchdog_wins_before_success() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let settled = AtomicBool::new(false);
    assert!(armed(&dir.path().join("missing"))
        .expire(dir.path(), &settled, Duration::ZERO)
        .is_some());
    let error = finalize(&settled, || panic!("late success wrote the record")).unwrap_err();
    assert!(error.to_string().contains("already settled"));
}

#[test]
fn readiness_publication_failure_leaves_start_unannounced() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    // A directory at the published name prevents the final atomic rename, even as root.
    fs::create_dir(dir.path().join("startup.sqlite")).unwrap();
    let mut announced = false;
    let error = crate::switch_guard::ready_once(&mut announced, true, dir.path()).unwrap_err();
    assert_eq!(error.to_string(), "cannot publish startup readiness");
    assert!(!announced);
    assert!(crate::Startup::read(dir.path()).is_none());
    fs::remove_dir(dir.path().join("startup.sqlite")).unwrap();
    crate::switch_guard::ready_once(&mut announced, true, dir.path()).unwrap();
    assert!(announced);
    assert_eq!(crate::Startup::read(dir.path()).unwrap().step, "service up");
}

#[test]
fn readiness_is_announced_once_and_only_when_reconciled() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    versions(
        dir.path(),
        &["0.1.0-1", "0.1.0-2", "0.1.0-3", "0.1.0-4", "0.1.0-5"],
    );
    let mut announced = false;
    crate::switch_guard::ready_once(&mut announced, false, dir.path()).unwrap();
    assert!(!announced);
    assert_eq!(left(dir.path()).len(), 5, "nothing is pruned before");
    crate::switch_guard::ready_once(&mut announced, true, dir.path()).unwrap();
    assert!(announced);
    assert_eq!(crate::Startup::read(dir.path()).unwrap().step, "service up");
    assert_eq!(left(dir.path()).len(), 5, "readiness alone does not prune");
}
