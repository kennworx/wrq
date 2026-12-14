//! A child process with a deadline the runner enforces itself. `timeout N docker …` sends
//! TERM at the deadline and then waits for the child for ever when it ignores it, as a Docker CLI
//! stuck on its daemon does. Here the runner kills the child with KILL, and every child is waited
//! for, so none is left `<defunct>`.

use std::{
    io::{self, Read},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(crate) enum CallFailed {
    TimedOut,
    Failed(io::Error),
}

pub(crate) fn call_with_deadline<T: Send + 'static>(
    deadline: Duration,
    call: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, CallFailed> {
    let (send, receive) = mpsc::channel();
    #[cfg(test)]
    let finished = CALL_FINISHED.with(|finished| finished.borrow().clone());
    #[cfg(test)]
    let before_kill = BEFORE_KILL.take();
    crate::spawn_named("docker-deadline", move || {
        #[cfg(test)]
        BEFORE_KILL.set(before_kill);
        let result = call();
        #[cfg(test)]
        if let Some(finished) = finished {
            let _gone = finished.send(());
        }
        let _gone = send.send(result);
    });
    match receive.recv_timeout(deadline) {
        Ok(result) => result.map_err(CallFailed::Failed),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(CallFailed::TimedOut),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(CallFailed::Failed(io::Error::other("call thread stopped")))
        }
    }
}

#[cfg(test)]
type TestBound = Box<dyn FnMut(&Command) -> Option<Duration>>;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_BOUND: std::cell::RefCell<Option<TestBound>> = const { std::cell::RefCell::new(None) };
    pub(crate) static FORCE_UNREAPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static CALL_FINISHED: std::cell::RefCell<Option<mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static BEFORE_KILL: std::cell::RefCell<Option<(mpsc::Sender<u32>, mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
}

/// What `command` printed, or [`io::ErrorKind::TimedOut`] if it was still running `bound` after it
/// began: it is killed then, and a thread of its own waits for it, so a child that cannot be killed
/// at once (one stuck in the kernel) holds that thread and nothing else.
pub(crate) fn output(command: &mut Command, bound: Duration) -> io::Result<Output> {
    output_inner(command, bound, false, false, Duration::MAX, &mut || {
        Ok(false)
    })
}

pub(crate) fn output_group(command: &mut Command, bound: Duration) -> io::Result<Output> {
    output_group_checked(command, bound, Duration::MAX, &mut || Ok(false))
}

pub(crate) fn output_group_checked(
    command: &mut Command,
    bound: Duration,
    poll: Duration,
    check: &mut dyn FnMut() -> io::Result<bool>,
) -> io::Result<Output> {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
    output_inner(command, bound, true, true, poll, check)
}

/// Kill and wait briefly for reaping. A child still stuck is reaped on a separate thread;
/// its timeout carries [`Unreaped`] so the caller leaves its partial copy alone.
#[cfg(test)]
pub(crate) fn output_reaped(
    command: &mut Command,
    bound: Duration,
    poll: Duration,
    over_limit: &mut dyn FnMut() -> io::Result<bool>,
) -> io::Result<Output> {
    output_inner(command, bound, true, false, poll, over_limit)
}

fn output_inner(
    command: &mut Command,
    bound: Duration,
    wait_for_child: bool,
    group: bool,
    poll: Duration,
    over_limit: &mut dyn FnMut() -> io::Result<bool>,
) -> io::Result<Output> {
    #[cfg(test)]
    let bound = TEST_BOUND
        .with_borrow_mut(|override_bound| override_bound.as_mut().and_then(|pick| pick(command)))
        .unwrap_or(bound);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let start = Instant::now();
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let mut pause = Duration::from_millis(1);
    let mut checked = Instant::now();
    let status = loop {
        let result = child.try_wait();
        let check = if result.as_ref().is_ok_and(Option::is_some) || checked.elapsed() >= poll {
            checked = Instant::now();
            over_limit()
        } else {
            Ok(false)
        };
        let failure = match (result, check) {
            (Ok(Some(_)), Ok(true)) => {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    OverLimit { unreaped: false },
                ))
            }
            (Ok(Some(status)), Ok(false)) => break status,
            (Ok(None), Ok(false)) if start.elapsed() < bound => None,
            (result, check) => Some(match check {
                Ok(true) => {
                    io::Error::new(io::ErrorKind::FileTooLarge, OverLimit { unreaped: false })
                }
                Err(error) => error,
                Ok(false) => result.err().unwrap_or_else(|| timed_out(bound)),
            }),
        };
        if let Some(failure) = failure {
            #[cfg(test)]
            if let Some((started, proceed)) = BEFORE_KILL.take() {
                let _sent = started.send(child.id());
                let _released = proceed.recv();
            }
            if group {
                kill_group(child.id());
            }
            let _killed = child.kill();
            if wait_for_child {
                #[cfg(test)]
                let forced = FORCE_UNREAPED.get();
                #[cfg(not(test))]
                let forced = false;
                let reaped = !forced
                    && wait_for_reap(Duration::from_secs(2), || {
                        child.try_wait().map(|status| status.is_some())
                    })
                    .unwrap_or(false);
                if !reaped {
                    crate::spawn_named("child-reap", move || child.wait());
                    if failure.kind() == io::ErrorKind::FileTooLarge {
                        return Err(io::Error::new(
                            io::ErrorKind::FileTooLarge,
                            OverLimit { unreaped: true },
                        ));
                    }
                    return Err(io::Error::new(io::ErrorKind::TimedOut, Unreaped));
                }
            } else {
                crate::spawn_named("child-reap", move || child.wait());
            }
            return Err(failure);
        }
        thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    };
    // The pipes close when the child ends, unless something it started holds them.
    let rest = bound.saturating_sub(start.elapsed());
    let read = |pipe: mpsc::Receiver<Vec<u8>>| {
        pipe.recv_timeout(rest).map_err(|_missed| {
            if group {
                kill_group(child.id());
            }
            timed_out(bound)
        })
    };
    Ok(Output {
        status,
        stdout: read(out)?,
        stderr: read(err)?,
    })
}

fn kill_group(id: u32) {
    if let Ok(pid) = i32::try_from(id) {
        #[expect(unsafe_code, reason = "signal the process group created for this call")]
        // SAFETY: this group belongs to the child or its pipe-holding descendants.
        let _signalled = unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
}

/// The copy exceeded the size cap; its process may still be awaiting reaping.
#[derive(Debug)]
pub(crate) struct OverLimit {
    pub unreaped: bool,
}
impl std::fmt::Display for OverLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("state copy exceeded its size cap")
    }
}
impl std::error::Error for OverLimit {}

/// The killed process is still alive and a separate thread will reap it.
#[derive(Debug)]
pub(crate) struct Unreaped;

impl std::fmt::Display for Unreaped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("copy process has not exited")
    }
}
impl std::error::Error for Unreaped {}

pub(crate) fn wait_for_reap(
    bound: Duration,
    mut done: impl FnMut() -> io::Result<bool>,
) -> io::Result<bool> {
    let start = Instant::now();
    loop {
        if done()? {
            return Ok(true);
        }
        if start.elapsed() >= bound {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(10).min(bound.saturating_sub(start.elapsed())));
    }
}

fn timed_out(bound: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("still running after {bound:?}"),
    )
}

/// What `pipe` yields until it closes, sent from a thread of its own.
fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    crate::spawn_named("docker-pipe", move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ended = pipe.read_to_end(&mut bytes);
        }
        let _gone = send.send(bytes);
    });
    receive
}
