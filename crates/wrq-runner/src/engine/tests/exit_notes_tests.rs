use crate::exit_notes::ExitNotes;

struct ShimGuard {
    _dir: tempfile::TempDir,
    old_path: Option<std::ffi::OsString>,
}

impl Drop for ShimGuard {
    fn drop(&mut self) {
        if let Some(old) = self.old_path.take() {
            std::env::set_var("PATH", old);
        }
    }
}

fn docker_shim(script: &str) -> ShimGuard {
    use std::os::unix::fs::PermissionsExt as _;
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let bin = dir.path().join("docker");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![dir.path().to_path_buf()];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    ShimGuard {
        _dir: dir,
        old_path,
    }
}

#[test]
fn fast_settle_decision_table() {
    use crate::exit_notes::{fast_settle_decision, AttemptView, ExitNote, FastSettle, Reason};
    let note = ExitNote {
        container_id: "one".into(),
        exit_ms: 100,
        code: Some(0),
    };
    let stale = ExitNote {
        container_id: "old".into(),
        ..note.clone()
    };
    let view = AttemptView {
        containers: &["one"],
        registered: true,
        poll_in_flight: false,
        cancel_pending: false,
    };
    for (view, note, expected) in [
        (view, Some(&note), FastSettle::FromNote),
        (view, None, FastSettle::UseRound(Reason::NoNote)),
        (
            AttemptView {
                containers: &["one", "two"],
                ..view
            },
            Some(&note),
            FastSettle::UseRound(Reason::Sidecars),
        ),
        (
            AttemptView {
                poll_in_flight: true,
                ..view
            },
            Some(&note),
            FastSettle::UseRound(Reason::PollInFlight),
        ),
        (
            AttemptView {
                cancel_pending: true,
                ..view
            },
            Some(&note),
            FastSettle::UseRound(Reason::CancelPending),
        ),
        (
            AttemptView {
                registered: false,
                ..view
            },
            Some(&note),
            FastSettle::UseRound(Reason::ContainerGone),
        ),
        (view, Some(&stale), FastSettle::UseRound(Reason::NoteStale)),
    ] {
        assert_eq!(fast_settle_decision(&view, note), expected);
    }
}

#[test]
fn exit_notes_keep_the_first_note_until_taken() {
    let notes = ExitNotes::default();
    assert_eq!(notes.peek("a"), None);
    assert_eq!(notes.take("a"), None);
    notes.note("a", Some(7));
    let first = notes.peek("a").unwrap();
    assert_eq!(first.code, Some(7));
    assert!(first.exit_ms > 0);
    crate::clock::sleep_blocking(std::time::Duration::from_millis(3));
    notes.note("a", Some(8));
    notes.note("b", None);
    assert_eq!(notes.peek("a"), Some(first.clone()));
    assert_eq!(notes.take("a"), Some(first));
    assert_eq!(notes.take("a"), None);
    assert_eq!(notes.take("b").unwrap().code, None);
    notes.note("a", Some(9));
    assert_eq!(notes.take("a").unwrap().code, Some(9));
}

#[test]
fn waiters_note_separate_exits_and_wake_once() {
    use crate::waiters::Waiters;
    use std::{sync::mpsc, time::Duration};
    let fake = crate::MockEngine::install();
    fake.wait_response("container-a", Duration::from_millis(50), Some(7));
    fake.wait_response("container-b", Duration::from_millis(80), Some(8));
    let (wake, receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    assert!(waiters.note_for_poll("job-a").is_none());
    waiters.start("job-a", "container-a");
    waiters.start("job-a", "container-a");
    waiters.start("job-b", "container-b");
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(receive.try_recv().is_err());
    assert_eq!(waiters.note_for_poll("job-a").unwrap().code, Some(7));
    fake.wait_response("container-c", Duration::from_millis(1), Some(0));
    waiters.start("job-a", "container-c");
    assert!(waiters.note_for_poll("job-a").is_none());
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(waiters.notes.peek("container-a").unwrap().code, Some(7));
    assert_eq!(waiters.notes.peek("container-b").unwrap().code, Some(8));
    waiters.shutdown();
}

#[test]
fn waiter_notes_exit_while_listing_is_slow() {
    use crate::waiters::Waiters;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    fake.wait_response("probe", Duration::from_millis(50), Some(0));
    let _shim = docker_shim("#!/bin/sh\nif [ \"$1\" = ps ]; then sleep 1; fi\nexit 0\n");
    let listing = std::thread::spawn(|| {
        std::process::Command::new("docker")
            .args(["ps", "-a", "-q"])
            .output()
            .unwrap()
    });
    let (wake, receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    let start = Instant::now();
    waiters.start("job", "probe");
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!listing.is_finished());
    assert_eq!(waiters.notes.peek("probe").unwrap().code, Some(0));
    waiters.shutdown();
    let listed = listing.join().unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
}

#[test]
fn removed_container_ends_waiter_without_note_or_wake() {
    use crate::waiters::Waiters;
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "probe", "alpine:3.20", "sleep", "300"])
            .code,
        0
    );
    // Remove exit code so wait_container polls until the container is removed.
    fake.clear_exit_code("probe");
    let (wake, receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    waiters.start("job", "probe");
    crate::clock::sleep_blocking(Duration::from_millis(50));
    assert_eq!(fake.docker(&["rm", "--force", "probe"]).code, 0);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !waiters.is_finished("job", "probe") && Instant::now() < deadline {
        crate::clock::sleep_blocking(Duration::from_millis(2));
    }
    assert!(waiters.is_finished("job", "probe"));
    waiters.finish("job");
    assert_eq!(waiters.notes.peek("probe"), None);
    assert!(receive.try_recv().is_err());
}

#[test]
fn multiple_long_waits_cancel_promptly() {
    use crate::waiters::Waiters;
    use std::{sync::mpsc, time::Duration};
    let fake = crate::MockEngine::install();
    let (wake, _receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    for id in ["one", "two", "three"] {
        fake.wait_response(id, Duration::from_secs(10), Some(0));
    }
    for id in ["one", "two", "three"] {
        waiters.start("job", id);
    }
    let (done, completed) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        waiters.shutdown();
        done.send(()).unwrap();
    });
    completed.recv_timeout(Duration::from_secs(2)).unwrap();
    thread.join().unwrap();
}

#[test]
fn immediate_exit_is_noted_without_poll_delay() {
    use crate::waiters::Waiters;
    use std::{sync::mpsc, time::Duration};
    let fake = crate::MockEngine::install();
    fake.wait_response("quick", Duration::from_millis(10), Some(0));
    let (wake, receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    waiters.start("job", "quick");
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(waiters.notes.peek("quick").unwrap().code, Some(0));
}

#[test]
fn stdout_eof_wakes_wait_before_child_exits() {
    use crate::docker::{Docker, Local};
    use std::{sync::mpsc, time::Duration};
    let _shim = docker_shim("#!/bin/sh\nexec 1>&-\nexec sleep 30\n");
    let mut handle = Local.wait_container("job").unwrap();
    let (send, receive) = mpsc::channel();
    handle.observe_eof(send);
    let waiting = handle.clone();
    let thread = std::thread::spawn(move || waiting.wait());
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        !thread.is_finished(),
        "stdout EOF must not settle a running child"
    );
    handle.cancel().unwrap();
    assert!(matches!(
        thread.join().unwrap(),
        Err(crate::Error::Cancelled)
    ));
}

#[test]
fn shutdown_joins_waiters_without_noting_running_containers() {
    use crate::waiters::Waiters;
    use std::{sync::mpsc, time::Duration};
    let fake = crate::MockEngine::install();
    fake.wait_response("running", Duration::from_secs(10), Some(0));
    let (wake, receive) = mpsc::channel();
    let waiters = Waiters::default();
    waiters.set_wake(wake);
    waiters.start("job", "running");
    let (done, completed) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        waiters.shutdown();
        done.send(waiters.notes.peek("running")).unwrap();
    });
    let result = completed.recv_timeout(Duration::from_secs(2));
    thread.join().unwrap();
    assert_eq!(result.unwrap(), None);
    assert!(receive.try_recv().is_err());
}

#[test]
fn container_wait_can_be_cancelled_without_waiting_for_exit() {
    use crate::docker::{Docker, Local};
    use std::time::{Duration, Instant};
    let _shim = docker_shim("#!/bin/sh\nexec sleep 10\n");
    let handle = Local.wait_container("job").unwrap();
    let waiting = handle.clone();
    let thread = std::thread::spawn(move || waiting.wait());
    let start = Instant::now();
    handle.cancel().unwrap();
    assert!(thread
        .join()
        .unwrap()
        .unwrap_err()
        .to_string()
        .contains("cancelled"));
    assert!(start.elapsed() < Duration::from_secs(5));
    handle.cancel().unwrap();
}

#[test]
fn cancellation_after_stdout_closes_still_reaps_promptly() {
    use crate::docker::{Docker, Local};
    use std::{sync::mpsc, time::Duration};
    let _shim = docker_shim("#!/bin/sh\nexec 1>&-\nexec sleep 10\n");
    let mut handle = Local.wait_container("job").unwrap();
    let (eof_send, eof_receive) = mpsc::channel();
    handle.observe_eof(eof_send);
    let waiting = handle.clone();
    let (done_send, done_receive) = mpsc::channel();
    let thread = std::thread::spawn(move || done_send.send(waiting.wait()).unwrap());
    eof_receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(done_receive.try_recv().is_err());
    handle.cancel().unwrap();
    let result = done_receive.recv_timeout(Duration::from_secs(2));
    thread.join().unwrap();
    assert!(matches!(result.unwrap(), Err(crate::Error::Cancelled)));
}

#[test]
fn cancel_and_drop_reap_wait_clients_without_a_waiter() {
    use crate::docker::{Docker, Local};
    let _shim = docker_shim("#!/bin/sh\nexec sleep 10\n");
    let alive = |pid: u32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    };
    let handle = Local.wait_container("job").unwrap();
    let pid = handle.pid();
    handle.cancel().unwrap();
    assert!(!alive(pid));
    assert!(matches!(handle.wait(), Err(crate::Error::Cancelled)));
    let handle = Local.wait_container("job").unwrap();
    let pid = handle.pid();
    let clone = handle.clone();
    drop(handle);
    assert!(alive(pid));
    drop(clone);
    assert!(!alive(pid));
}

#[test]
fn wait_drains_large_diagnostics_and_caps_them() {
    use crate::docker::{Docker, Local};
    use std::{sync::mpsc, time::Duration};
    let _shim = docker_shim("#!/bin/sh\nhead -c 262144 /dev/zero | tr '\\000' x >&2\nhead -c 262144 /dev/zero | tr '\\000' x\nexit 1\n");
    let handle = Local.wait_container("job").unwrap();
    let (send, receive) = mpsc::channel();
    let thread = std::thread::spawn(move || send.send(handle.wait()).unwrap());
    let error = receive
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .unwrap_err()
        .to_string();
    thread.join().unwrap();
    assert!(error.contains("docker wait job"));
    assert!(error.len() <= 65_600, "{}", error.len());
    assert!(error.len() >= 65_536);
}

#[test]
fn wait_container_observes_fake_delay_code_and_failure() {
    use crate::docker::{Docker, Local};
    use std::time::{Duration, Instant};
    {
        let _shim = docker_shim("#!/bin/sh\nsleep 0.06\nprintf '7\\n'\n");
        let start = Instant::now();
        let handle = Local.wait_container("job").unwrap();
        assert_eq!(handle.wait().unwrap(), 7);
        handle.cancel().unwrap();
        assert!(start.elapsed() >= Duration::from_millis(60));
    }
    {
        let _shim = docker_shim("#!/bin/sh\necho 'configured wait failure' >&2\nexit 1\n");
        assert!(Local
            .wait_container("job")
            .unwrap()
            .wait()
            .unwrap_err()
            .to_string()
            .contains("configured wait failure"));
    }
    {
        let _shim = docker_shim("#!/bin/sh\nprintf 'not-a-code\\n'\n");
        assert!(Local
            .wait_container("job")
            .unwrap()
            .wait()
            .unwrap_err()
            .to_string()
            .contains("invalid exit code"));
    }
}
