use super::{
    drain_pipe, exec_args, exec_deadline, exhausted, failure, refusal_message, CALL_TIMEOUT,
    RECONNECT_WINDOW,
};
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::time::Duration;

#[test]
fn production_timeouts_leave_room_for_reconnection() {
    assert_eq!(CALL_TIMEOUT, Duration::from_secs(10));
    assert_eq!(RECONNECT_WINDOW, Duration::from_secs(600));
}

#[test]
fn silent_exec_reaches_the_default_deadline_at_ten_seconds() {
    use std::{cell::Cell, os::unix::process::CommandExt, process::Command};

    let mut child = Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let polls = Cell::new(0);
    let elapsed = || {
        let poll = polls.get();
        polls.set(poll + 1);
        Duration::from_millis(
            [9_999, 10_000, 10_999, 11_000]
                .get(poll)
                .copied()
                .unwrap_or(60_000 + 1_000 * u64::try_from(poll).unwrap()),
        )
    };
    // An unanswered call has not drained its pipes. Sample both deadline edges:
    // TERM at 10 s and KILL after another second if the pipes are still held.
    let (_, expired) = super::wait_exec(&mut child, CALL_TIMEOUT, || false, elapsed).unwrap();
    assert!(expired);
    assert_eq!(polls.get(), 4);
}

#[test]
fn zero_exec_timeout_does_not_expire() {
    use std::{cell::Cell, os::unix::process::CommandExt, process::Command};

    let mut child = Command::new("true").process_group(0).spawn().unwrap();
    let checked = Cell::new(false);
    let (status, expired) = super::wait_exec(
        &mut child,
        Duration::ZERO,
        || checked.replace(true),
        || Duration::MAX,
    )
    .unwrap();
    assert!(status.success());
    assert!(!expired);
}

#[test]
fn call_bound_accepts_the_previous_thirty_second_override() {
    std::env::remove_var("WRQ_CALL_SECS");
    assert_eq!(super::call_timeout().unwrap(), Duration::from_secs(10));
    std::env::set_var("WRQ_CALL_SECS", "30");
    assert_eq!(super::call_timeout().unwrap(), Duration::from_secs(30));
    std::env::set_var("WRQ_CALL_SECS", u64::MAX.to_string());
    assert_eq!(
        super::call_timeout().unwrap(),
        Duration::from_secs(u64::MAX)
    );
    std::env::set_var("WRQ_CALL_SECS", "1.5");
    assert_eq!(
        super::call_timeout().unwrap_err().to_string(),
        "WRQ_CALL_SECS must be an unsigned integer"
    );
}

#[test]
fn request_deadlines_preserve_slow_calls_and_keep_http_lists_short() {
    use wrq_manager::Request;

    std::env::remove_var("WRQ_CALL_SECS");
    for verb in ["submit", "submit-from"] {
        for exec in [false, true] {
            assert_eq!(
                super::request_timeout(&Request::new(verb), exec).unwrap(),
                Duration::from_secs(630)
            );
        }
    }
    for verb in [
        "status",
        "runs",
        "series",
        "reload",
        "cancel-all",
        "resume",
        "wait",
        "images-plan",
        "images-inventory",
        "images-adopt-host",
        "images-build-stop",
    ] {
        assert_eq!(
            super::request_timeout(&Request::new(verb), true).unwrap(),
            Duration::from_secs(30),
            "{verb}"
        );
    }
    let mut list = Request::new("ls");
    assert_eq!(
        super::request_timeout(&list, false).unwrap(),
        Duration::from_secs(10)
    );
    assert_eq!(
        super::request_timeout(&list, true).unwrap(),
        Duration::from_secs(30)
    );
    list.id = Some("job".into());
    assert_eq!(
        super::request_timeout(&list, true).unwrap(),
        Duration::from_secs(10)
    );
    std::env::set_var("WRQ_CALL_SECS", "2");
    assert_eq!(
        super::request_timeout(&list, false).unwrap(),
        Duration::from_secs(2)
    );
    assert_eq!(
        super::request_timeout(&Request::new("status"), false).unwrap(),
        Duration::from_secs(2)
    );
    std::env::set_var("WRQ_CALL_SECS", "900");
    assert_eq!(
        super::request_timeout(&Request::new("submit"), false).unwrap(),
        Duration::from_mins(15)
    );
}

#[test]
fn exhausted_reports_last_timeout_and_failure_count() {
    let wait = Duration::from_millis(120_999);
    assert_eq!(
        exhausted("the coordinator did not answer within 10 s", wait, 3),
        "the coordinator did not answer within 10 s\nwrq: gave up after waiting 120 s for the coordinator (WRQ_RECONNECT_SECS); 3 failed calls"
    );
    assert_eq!(
        super::reconnecting(wait),
        "wrq: lost the coordinator, reconnecting (up to 120 s)"
    );
}

#[test]
fn refusal_counts_only_connection_failures() {
    assert_eq!(refusal_message("refused", 0), "refused");
    assert_eq!(refusal_message("refused", 1), "refused; 1 failed call");
    assert_eq!(refusal_message("refused", 2), "refused; 2 failed calls");
    assert!(exhausted("timeout", Duration::from_secs(1), 1).contains("1 failed call"));
    assert!(!exhausted("timeout", Duration::from_secs(1), 1).contains("1 failed calls"));
}

#[test]
fn the_transport_execs_in_the_given_container() {
    assert_eq!(
        exec_args("host", "wrq-acceptance", "ls"),
        [
            "docker",
            "--context",
            "host",
            "exec",
            "-i",
            "wrq-acceptance",
            "wrq",
            "vm",
            "ls"
        ]
    );
}

#[test]
fn drain_pipe_reports_a_read_failure() {
    use std::{
        io,
        sync::{atomic::AtomicBool, Arc},
    };

    struct BrokenPipe;
    impl io::Read for BrokenPipe {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    let error = drain_pipe(BrokenPipe, Arc::new(AtomicBool::new(false)))
        .join()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
}

#[test]
fn exec_deadline_keeps_docker_diagnostics_on_one_line() {
    assert_eq!(
        exec_deadline(b"ssh warning\nmore detail\n", Duration::from_secs(10)).0,
        "Docker exec did not answer within 10 s: ssh warning more detail"
    );
}

#[test]
fn an_empty_reply_is_an_error_with_a_message() {
    let ended = |code: i32| ExitStatus::from_raw(code << 8);
    assert_eq!(
        failure(ended(124), b""),
        "docker exec ended with status 124 and no message"
    );
    assert_eq!(
        failure(ended(1), b"  \n"),
        "docker exec ended with status 1 and no message"
    );
    assert_eq!(
        failure(ExitStatus::from_raw(9), b""),
        "docker exec was ended by a signal and left no message"
    );
    assert_eq!(
        failure(ended(1), b"no such container\n"),
        "no such container\n"
    );
}
