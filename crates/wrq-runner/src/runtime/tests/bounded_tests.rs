use crate::bounded::{output, output_reaped, wait_for_reap, OverLimit};
use std::{
    io::ErrorKind,
    process::Command,
    time::{Duration, Instant},
};

pub(crate) struct DockerDelayGuard {
    old_path: Option<std::ffi::OsString>,
}

impl Drop for DockerDelayGuard {
    fn drop(&mut self) {
        if let Some(old) = self.old_path.take() {
            std::env::set_var("PATH", old);
        }
    }
}

pub(crate) fn delay_docker_calls(
    root: &std::path::Path,
    command_and_target: &str,
    twice: bool,
) -> DockerDelayGuard {
    use std::{fs, os::unix::fs::PermissionsExt};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let bin = root.join("delay-bin");
    fs::create_dir_all(&bin).unwrap();
    let shim = bin.join("docker");
    let calls = root.join("calls");
    fs::write(
        &shim,
        format!(
            "#!/bin/sh\nfor last do :; done\nif [ \"$1 $2 $last\" = '{command_and_target}' ]; then\n  if [ ! -e '{calls}' ] || [ {twice} = true ]; then\n    echo delayed >> '{calls}'; exec sleep 3\n  fi\n  echo completed >> '{calls}'\nfi\nif [ \"$1 $2\" = 'volume inspect' ]; then\n  printf '[{{\"Name\":\"%s\",\"Labels\":{{\"wrq.runner\":\"0123456789abcdef\",\"wrq.job\":\"0ba85a579dedd2a7a5e36538178aeac2a8f0e5a2f6866a76e487f66070338a76\"}}}}]\\n' \"$last\"\n  exit 0\nfi\nif [ \"$1 $2\" = 'volume create' ]; then\n  printf '%s\\n' \"$last\"\n  exit 0\nfi\nexit 0\n",
            calls = calls.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![bin];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let target = command_and_target.to_owned();
    let mut delayed = usize::from(twice) + 1;
    crate::bounded::TEST_BOUND.set(Some(Box::new(move |command| {
        if delayed == 0 || command.get_program() != "docker" {
            return None;
        }
        let mut args = command.get_args().map(std::ffi::OsStr::to_string_lossy);
        if format!("{} {} {}", args.next()?, args.next()?, args.last()?) != target {
            return None;
        }
        delayed -= 1;
        Some(Duration::from_millis(300))
    })));
    DockerDelayGuard { old_path }
}

pub(crate) fn assert_docker_retry(root: &std::path::Path, job: &str, twice: bool) {
    let expected = if twice {
        "delayed\ndelayed\n"
    } else {
        "delayed\ncompleted\n"
    };
    assert_eq!(
        std::fs::read_to_string(root.join("calls")).unwrap(),
        expected
    );
    assert_eq!(
        crate::runner::take_phase_events()
            .iter()
            .filter(|(id, name, _)| id == job && *name == "docker_prepare_retry")
            .count(),
        1
    );
}

#[test]
fn preparation_docker_timeout_fixture_does_not_shorten_other_calls() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let _guard = delay_docker_calls(root.path(), "volume inspect target", false);
    let result = output(&mut sh("exec sleep 0.5"), Duration::from_secs(2));
    crate::bounded::TEST_BOUND.set(None);
    assert!(result.unwrap().status.success());
}

#[test]
fn grouped_timeout_kills_descendants() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let marker = dir.path().join("survived");
    for parent in ["wait", "exit 0"] {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            &format!("(sleep 0.4; touch '{}') & {parent}", marker.display()),
        ]);
        assert_eq!(
            crate::bounded::output_group(&mut command, Duration::from_millis(100))
                .unwrap_err()
                .kind(),
            ErrorKind::TimedOut
        );
        crate::clock::sleep_blocking(Duration::from_millis(600));
        assert!(
            !marker.exists(),
            "a descendant survived when parent did {parent}"
        );
    }
}

#[test]
fn call_deadline_returns_value() {
    assert_eq!(
        crate::bounded::call_with_deadline(Duration::from_millis(100), || Ok(42)).unwrap(),
        42
    );
}

#[test]
fn call_deadline_times_out() {
    let start = Instant::now();
    let result = crate::bounded::call_with_deadline(Duration::from_millis(100), || {
        crate::clock::sleep_blocking(Duration::from_millis(300));
        Ok(())
    });
    assert!(matches!(result, Err(crate::bounded::CallFailed::TimedOut)));
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn call_deadline_returns_error() {
    let result: Result<(), _> =
        crate::bounded::call_with_deadline(Duration::from_millis(100), || {
            Err(std::io::Error::other("failed"))
        });
    assert!(
        matches!(result, Err(crate::bounded::CallFailed::Failed(error)) if error.to_string() == "failed")
    );
}

#[test]
fn reap_wait_returns_when_child_remains_alive_at_its_bound() {
    assert!(!wait_for_reap(Duration::from_millis(1), || Ok(false)).unwrap());
    assert!(wait_for_reap(Duration::from_millis(10), || Ok(true)).unwrap());
    assert!(wait_for_reap(Duration::ZERO, || Err(std::io::Error::other("failed"))).is_err());
    assert_eq!(
        crate::bounded::Unreaped.to_string(),
        "copy process has not exited"
    );
}

#[test]
fn a_size_observation_error_kills_the_copy_and_is_reported() {
    let error = output_reaped(
        &mut sh("exec sleep 300"),
        Duration::from_secs(1),
        Duration::ZERO,
        &mut || Err(std::io::Error::other("cannot measure state")),
    )
    .unwrap_err();
    assert!(error.to_string().contains("cannot measure state"));
    assert_eq!(
        OverLimit { unreaped: false }.to_string(),
        "state copy exceeded its size cap"
    );
}

#[test]
fn a_copy_still_running_after_kill_is_reaped_elsewhere() {
    crate::bounded::FORCE_UNREAPED.set(true);
    let size = output_reaped(
        &mut sh("exec sleep 300"),
        Duration::from_secs(1),
        Duration::ZERO,
        &mut || Ok(true),
    )
    .unwrap_err();
    assert_eq!(size.kind(), ErrorKind::FileTooLarge);
    assert!(
        size.get_ref()
            .unwrap()
            .downcast_ref::<OverLimit>()
            .unwrap()
            .unreaped
    );
    let deadline = output_reaped(
        &mut sh("exec sleep 300"),
        Duration::ZERO,
        Duration::from_secs(1),
        &mut || Ok(false),
    )
    .unwrap_err();
    assert_eq!(deadline.kind(), ErrorKind::TimedOut);
    assert!(deadline.get_ref().unwrap().is::<crate::bounded::Unreaped>());
    crate::bounded::FORCE_UNREAPED.set(false);
}

fn sh(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[test]
fn a_child_that_ends_in_time_gives_its_output_and_status() {
    let done = output(
        &mut sh("echo out; echo err >&2; exit 3"),
        Duration::from_secs(10),
    )
    .unwrap();
    assert_eq!(done.status.code(), Some(3));
    assert_eq!(done.stdout, b"out\n");
    assert_eq!(done.stderr, b"err\n");
}

#[test]
fn a_child_that_ignores_term_is_killed_at_the_bound_and_waited_for() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pid_file = dir.path().join("pid");
    let script = format!(
        "echo $$ > {}; trap '' TERM; exec sleep 86412",
        pid_file.display()
    );
    let started = Instant::now();
    let error = output(&mut sh(&script), Duration::from_millis(300)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // Killed and waited for: no process, and no zombie, is left under its pid.
    let pid = std::fs::read_to_string(pid_file).unwrap();
    let proc = std::path::PathBuf::from(format!("/proc/{}", pid.trim()));
    let gone = Instant::now();
    while proc.exists() {
        assert!(gone.elapsed() < Duration::from_secs(5), "{proc:?} is left");
        crate::clock::sleep_blocking(Duration::from_millis(10));
    }
}

#[test]
fn a_child_that_cannot_start_is_an_error() {
    let error = output(
        &mut Command::new("/nonexistent/wrq-test"),
        Duration::from_secs(1),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[test]
fn output_held_open_past_the_bound_by_a_grandchild_is_a_timeout() {
    let error = output(
        &mut sh("echo hi; sleep 3 & exit 0"),
        Duration::from_millis(300),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
}
