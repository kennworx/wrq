//! Accepts bounded local requests and writes protocol replies.
//! Serves published reads directly and forwards mutations to the manager loop.

use super::{
    mpsc, now, thread, Arc, AtomicBool, BufRead, BufReader, Context, Duration, Instant, JoinHandle,
    Manager, Ordering, Path, Read, Request, Response, Result, Shutdown, Store, UnixListener,
    UnixStream, Write,
};

/// Proxy one JSON line to the local coordinator. The verb argument must match the JSON verb.
pub fn proxy(
    root: &Path,
    verb: &str,
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<()> {
    let mut socket = UnixStream::connect(root.join(if verb.starts_with("runner-") {
        "runner.sock"
    } else {
        "coordinator.sock"
    }))?;
    let mut reply_timeout = Duration::from_secs(wrq_core::INTAKE_REPLY_SECS);
    if verb == "submit" {
        reply_timeout += Duration::from_secs(15);
    }
    socket.set_read_timeout(Some(reply_timeout))?;
    socket.write_all(verb.as_bytes())?;
    socket.write_all(b"\n")?;
    // The service enforces its configured cap while reading. Forward an early refusal even if
    // it closes the upload side before the client's oversized JSON has finished writing.
    let _uploaded = std::io::copy(&mut input, &mut socket);
    let _closed = socket.shutdown(Shutdown::Write);
    std::io::copy(&mut socket, &mut output)?;
    Ok(())
}

pub(crate) fn read_line(mut input: impl BufRead, cap: u64) -> Result<String> {
    let mut text = String::new();
    std::io::Read::take(&mut input, cap + 1).read_line(&mut text)?;
    anyhow::ensure!(
        text.len() as u64 <= cap && !text.is_empty(),
        "JSON request missing or exceeds size cap"
    );
    Ok(text)
}

struct DeadlineReader<'a> {
    socket: &'a UnixStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "request timed out")
            })?;
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buffer)
    }
}

pub(crate) struct SocketAcceptor {
    pub(crate) receive: mpsc::Receiver<(UnixStream, Request)>,
    #[cfg(test)]
    pub(crate) parsed_count: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<UnixListener>>,
}

impl SocketAcceptor {
    #[cfg(test)]
    pub(crate) fn new(listener: UnixListener, cap: u64, timeout: Duration) -> Self {
        Self::with_snapshots(
            listener,
            cap,
            timeout,
            &crate::http::ListSnapshots::shared("fixture"),
        )
    }

    pub(crate) fn with_snapshots(
        listener: UnixListener,
        cap: u64,
        timeout: Duration,
        snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    ) -> Self {
        let (wake, _) = mpsc::channel();
        Self::with_wake(listener, cap, timeout, snapshots, wake)
    }

    pub(crate) fn with_wake(
        listener: UnixListener,
        cap: u64,
        timeout: Duration,
        snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
        wake: mpsc::Sender<()>,
    ) -> Self {
        let snapshot = Arc::clone(
            &snapshots
                .lock()
                .expect("list snapshot lock poisoned")
                .snapshot,
        );
        let (send, receive) = mpsc::sync_channel(32);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        #[cfg(test)]
        let parsed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let parsed = Arc::clone(&parsed_count);
        let thread = wrq_runner::spawn_named("client-socket", move || {
            while !stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let mut peer_version = wrq_core::PROTOCOL_VERSION;
                        let result = (|| -> Result<Request> {
                            // macOS inherits the listener's nonblocking mode. Peer I/O uses deadlines.
                            socket.set_nonblocking(false)?;
                            socket.set_read_timeout(Some(timeout))?;
                            socket.set_write_timeout(Some(timeout))?;
                            let mut input = BufReader::new(DeadlineReader {
                                socket: &socket,
                                deadline: Instant::now() + timeout,
                            });
                            let verb = read_line(&mut input, 128)?;
                            let request: Request = serde_json::from_str(&read_line(input, cap)?)?;
                            if wrq_core::accepts(request.version) {
                                peer_version = request.version;
                            }
                            anyhow::ensure!(
                                request.verb == verb.trim_end(),
                                "vm verb does not match request"
                            );
                            Ok(request)
                        })();
                        match result {
                            Ok(request) => {
                                #[cfg(test)]
                                parsed.fetch_add(1, Ordering::Release);
                                if matches!(
                                    request.verb.as_str(),
                                    "queue-status" | "ls" | "ls-active"
                                ) {
                                    let result = crate::manager::check_protocol(request.version)
                                        .and_then(|()| {
                                            let snapshot = snapshot
                                                .load_full()
                                                .context("job snapshot not yet available")?;
                                            let mut response = if request.verb != "queue-status" {
                                                crate::manager::snapshot_ls(&snapshot, &request)?
                                            } else {
                                                crate::drain_view::queue_status_from_snapshot(
                                                    &snapshot,
                                                    &request,
                                                    now(),
                                                )?
                                            };
                                            response.recovering = snapshot.recovering;
                                            response.recovery_checked = snapshot.recovery_checked;
                                            Ok(response)
                                        });
                                    let response = result.unwrap_or_else(|error| {
                                        error_response(&error, peer_version)
                                    });
                                    let _reply = serde_json::to_writer(&socket, &response);
                                    let _newline = socket.write_all(b"\n");
                                    let _closed = socket.shutdown(Shutdown::Both);
                                } else {
                                    if send.send((socket, request)).is_err() {
                                        break;
                                    }
                                    let _sent = wake.send(());
                                }
                            }
                            Err(error) => {
                                let response = error_response(&error, peer_version);
                                let _reply = serde_json::to_writer(&socket, &response);
                                let _newline = socket.write_all(b"\n");
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            listener
        });
        Self {
            receive,
            #[cfg(test)]
            parsed_count,
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn stop(
        mut self,
        mut pending: impl FnMut(UnixStream, Request),
    ) -> Result<UnixListener> {
        self.stop.store(true, Ordering::Release);
        while let Ok((socket, request)) = self.receive.recv() {
            pending(socket, request);
        }
        self.thread
            .take()
            .context("socket acceptor already stopped")?
            .join()
            .map_err(|_panic| anyhow::anyhow!("socket acceptor panicked"))
    }
}

impl Drop for SocketAcceptor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let (_, empty) = mpsc::channel();
            drop(std::mem::replace(&mut self.receive, empty));
            let _finished = thread.join();
        }
    }
}

pub(crate) fn slow_verb(verb: &str, id: Option<&str>, elapsed: Duration) -> Option<String> {
    (elapsed > Duration::from_secs(2)).then(|| {
        format!(
            "wrq: slow vm verb={verb} job={} elapsed_ms={}",
            id.unwrap_or("-"),
            elapsed.as_millis()
        )
    })
}

pub(crate) fn timed_verb<T>(
    verb: &str,
    id: Option<&str>,
    mut log: impl Write,
    f: impl FnOnce() -> T,
) -> T {
    let started = Instant::now();
    let result = f();
    if let Some(message) = slow_verb(verb, id, started.elapsed()) {
        let _logged = writeln!(log, "{message}");
    }
    result
}

fn handle_parsed<S: Store>(
    coordinator: &mut Manager<S>,
    log_page: &dyn Fn(&crate::Job, u64) -> Result<wrq_runner::LogPage>,
    request: &Request,
) -> Result<Response> {
    timed_verb(
        &request.verb,
        request.id.as_deref(),
        std::io::stderr(),
        || {
            let mut response = coordinator.handle_at(request, super::now_unix())?;
            response.recovering = coordinator.recovering;
            response.recovery_checked = coordinator.recovery_checked;
            if request.verb == "wait" {
                // A recovered job may not yet have an observed attempt. Do not reset the
                // client's acknowledged cursor while there is no log page to read.
                response.cursor = request.after;
                if let Some(job) = response.jobs.first() {
                    if request.verdict_only
                        && job.phase == wrq_runner::Phase::Ended
                        && job.outcome.is_some()
                    {
                        if job.attempt.is_some() {
                            response.logs = log_page(job, wrq_runner::CHECK_LOG_RETENTION)?.lines;
                        }
                    } else if request.build_feed {
                        let page = crate::build_log::wait_page(
                            &coordinator.root,
                            job,
                            request.after,
                            log_page,
                        )?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    } else if job.attempt.is_some() {
                        let page = log_page(job, request.after)?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    } else if crate::image_admission::failed(job) {
                        let page = crate::image_admission::failure_page(
                            &coordinator.root,
                            job,
                            request.after,
                        )?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    }
                }
            }
            Ok(response)
        },
    )
}

pub(crate) fn respond_parsed<S: Store>(
    coordinator: &mut Manager<S>,
    log_page: &dyn Fn(&crate::Job, u64) -> Result<wrq_runner::LogPage>,
    socket: UnixStream,
    request: &Request,
    publish: &dyn Fn(&mut Manager<S>),
) -> String {
    if matches!(
        request.verb.as_str(),
        "images-base-plan"
            | "images-base-prune"
            | "images-base-clear"
            | crate::base_prune::CLEAR_INTAKE_REQUEST
    ) {
        crate::base_prune::dispatch(coordinator, request, socket);
        return format!("verb={}", request.verb);
    }
    let version = if wrq_core::accepts(request.version) {
        request.version
    } else {
        wrq_core::PROTOCOL_VERSION
    };
    if matches!(
        request.verb.as_str(),
        "images-clean-job" | "images-apply-job-clean"
    ) {
        crate::image_sweep::dispatch(coordinator, request, socket);
        return format!("verb={}", request.verb);
    }
    if matches!(
        request.verb.as_str(),
        crate::image_build_stop::STATUS | crate::image_build_stop::STOP
    ) {
        crate::image_build_stop::dispatch(coordinator, request, socket, version);
        return format!("verb={}", request.verb);
    }
    let result = handle_parsed(coordinator, log_page, request);
    // Publish before acknowledging so a subsequent read sees the write.
    publish(coordinator);
    write_response(socket, result, version);
    format!(
        "verb={}{}",
        request.verb,
        request
            .id
            .as_deref()
            .map_or_else(String::new, |id| format!(" job={id}"))
    )
}

pub(crate) fn write_response(mut socket: UnixStream, result: Result<Response>, version: u32) {
    let response = result.unwrap_or_else(|error| error_response(&error, version));
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _reply = socket.write_all(&bytes);
    }
    let _closed = socket.shutdown(Shutdown::Both);
}

/// The exec and HTTP interfaces classify coordinator errors identically.
pub(crate) fn error_response(error: &anyhow::Error, version: u32) -> Response {
    let code = if error.is::<crate::pool_image_fence::RetryIntake>() {
        75
    } else if error.downcast_ref::<std::io::Error>().is_some()
        || error.downcast_ref::<rusqlite::Error>().is_some()
        || error.downcast_ref::<wrq_runner::Error>().is_some()
        || error
            .downcast_ref::<crate::runner_transport::RunnerFault>()
            .is_some()
    {
        70
    } else {
        64
    };
    Response {
        version,
        error: Some(error.to_string()),
        code,
        ..Response::default()
    }
}
