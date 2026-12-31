//! JSON over Docker exec, without shell interpolation. Each call is bounded so wait can reconnect.
use anyhow::{Context, Result};
use std::{
    io::{self, BufReader, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use wrq_manager::{Request, Response};
use wrq_runner::clock;

#[derive(Debug)]
pub(crate) struct ConnectionFault(pub String);
impl std::fmt::Display for ConnectionFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ConnectionFault {}

#[derive(Debug)]
pub(crate) struct ExecDeadline(pub String);
impl std::fmt::Display for ExecDeadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ExecDeadline {}

#[derive(Debug)]
pub(crate) struct HttpFault(pub String);
impl std::fmt::Display for HttpFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for HttpFault {}

/// A successful response with an incompatible body is not a lost connection.
pub(crate) fn decode_fault(
    response: &str,
    status: http::StatusCode,
    message: &str,
) -> anyhow::Error {
    let detail = format!("{response} {status} could not be decoded: {message}");
    if status.is_success() {
        anyhow::anyhow!("{detail}; the client may be older than the runner. Check `wrq version --runner` and update from source with `just install`.")
    } else {
        HttpFault(detail).into()
    }
}

#[derive(Debug)]
pub(crate) struct RemoteFault {
    pub code: u8,
    pub message: String,
}
impl std::fmt::Display for RemoteFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for RemoteFault {}

pub(crate) fn root() -> PathBuf {
    std::env::var_os("WRQ_ROOT").map_or_else(|| PathBuf::from("/var/lib/wrq"), PathBuf::from)
}

pub(crate) fn number(name: &str, default: u64) -> Result<u64> {
    std::env::var(name).map_or(Ok(default), |value| {
        value
            .parse()
            .with_context(|| format!("{name} must be an unsigned integer"))
    })
}

/// Docker executes `wrq vm VERB` in the container.
fn exec_args(context: &str, container: &str, verb: &str) -> Vec<String> {
    [
        "docker",
        "--context",
        context,
        "exec",
        "-i",
        container,
        "wrq",
        "vm",
        verb,
    ]
    .map(String::from)
    .into()
}

/// Default deadline for an ordinary coordinator call.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Version replies may read and hash the runner executable before answering.
const VERSION_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Keep the existing allowance for status detail, unpaged exec lists and history reads.
const HISTORY_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Reload may spend 10 seconds probing a candidate binary before replying.
const RELOAD_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Bulk cancellation can update and report many jobs in one durable decision.
const BULK_CANCEL_TIMEOUT: Duration = Duration::from_secs(30);
/// Resume checks the owning host's checkpoint; exec wait can fetch logs from that host.
const RUNNER_READ_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Inventory, planning, adoption and stopping a build can wait on Docker on the runner.
const IMAGE_CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// A pool inventory may consume the runner RPC's full timeout plus reply time.
const IMAGE_PREVIEW_TIMEOUT: Duration = Duration::from_secs(605);
/// Preserve the advertised lease window even when its individual calls fail sooner.
pub(crate) const LEASE_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Default client reconnect window.
const RECONNECT_WINDOW: Duration = Duration::from_secs(600);
pub(crate) fn call_timeout() -> Result<Duration> {
    configured_call_timeout(CALL_TIMEOUT)
}

pub(crate) fn configured_call_timeout(default: Duration) -> Result<Duration> {
    number("WRQ_CALL_SECS", default.as_secs()).map(Duration::from_secs)
}

pub(crate) fn reconnect_window() -> Result<Duration> {
    number("WRQ_RECONNECT_SECS", RECONNECT_WINDOW.as_secs()).map(Duration::from_secs)
}

pub(crate) fn poll_interval() -> Result<Duration> {
    number("WRQ_POLL_MS", 500).map(Duration::from_millis)
}

fn default_request_timeout(request: &Request, exec: bool) -> Duration {
    match request.verb.as_str() {
        "version" | "versions" => VERSION_CALL_TIMEOUT,
        "status" | "runs" | "series" => HISTORY_CALL_TIMEOUT,
        "ls" if exec && request.id.is_none() => HISTORY_CALL_TIMEOUT,
        "reload" => RELOAD_CALL_TIMEOUT,
        "cancel-all" => BULK_CANCEL_TIMEOUT,
        "resume" | "wait" => RUNNER_READ_CALL_TIMEOUT,
        "images-plan" | "images-inventory" | "images-adopt-host" | "images-build-stop" => {
            IMAGE_CALL_TIMEOUT
        }
        _ => CALL_TIMEOUT,
    }
}

pub(crate) fn request_timeout(request: &Request, exec: bool) -> Result<Duration> {
    let timeout = configured_call_timeout(default_request_timeout(request, exec))?;
    Ok(
        if matches!(request.verb.as_str(), "submit" | "submit-from") {
            submit_timeout(timeout)
        } else {
            timeout
        },
    )
}

fn exec_deadline(stderr: &[u8], timeout: Duration) -> ExecDeadline {
    let detail = String::from_utf8_lossy(stderr)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut message = format!("Docker exec did not answer within {} s", timeout.as_secs());
    if !detail.is_empty() {
        message.push_str(": ");
        message.push_str(&detail);
    }
    ExecDeadline(message)
}

/// Why a call failed: Docker's words, or, when it said none, what the status says.
fn failure(status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    if !said.trim().is_empty() {
        return said.into_owned();
    }
    match status.code() {
        Some(code) => format!("docker exec ended with status {code} and no message"),
        None => "docker exec was ended by a signal and left no message".into(),
    }
}

/// Set by SIGINT and SIGTERM (the client registers them on it): ends a wait for the coordinator.
pub(crate) fn interrupt() -> &'static Arc<AtomicBool> {
    static FLAG: LazyLock<Arc<AtomicBool>> = LazyLock::new(Arc::default);
    &FLAG
}

/// Describe connection failures without counting a runner's response as a failure.
fn refusal_message(message: &str, failures: u64) -> String {
    if failures == 0 {
        return message.to_owned();
    }
    let plural = if failures == 1 { "" } else { "s" };
    format!("{message}; {failures} failed call{plural}")
}

/// Describe the last failure after the reconnect window expires.
pub(crate) fn exhausted(error: &str, wait: Duration, failures: u64) -> String {
    let wait = wait.as_secs();
    refusal_message(
        &format!(
            "{error}\nwrq: gave up after waiting {wait} s for the coordinator (WRQ_RECONNECT_SECS)"
        ),
        failures,
    )
}

pub(crate) fn reconnecting(wait: Duration) -> String {
    format!(
        "wrq: lost the coordinator, reconnecting (up to {} s)",
        wait.as_secs()
    )
}

/// One call, retried while the coordinator is not there (it is starting, or reconciling): a
/// connection fault is tried again every `WRQ_POLL_MS` for `WRQ_RECONNECT_SECS` (600), and only
/// then does the fault end the call, saying how long it waited. A refusal is never retried.
pub(crate) fn call(request: &Request) -> Result<Response> {
    call_with_transport(request, None)
}

pub(crate) fn call_with_transport(
    request: &Request,
    http: Option<&crate::http_transport::UreqTransport>,
) -> Result<Response> {
    let action = match request.verb.as_str() {
        "cancel-all" => Some("bulk cancellation"),
        "submit-from" => Some("replacement"),
        _ => None,
    };
    if let Some(action) = action {
        // A replay could act on a job that changed after the first request.
        return call_once(request, false, http, None).map_err(|error| {
            if error.is::<RemoteFault>() {
                error
            } else {
                ConnectionFault(format!("{action} outcome unknown: {error}; not retrying")).into()
            }
        });
    }
    retry(|http_failed| call_once(request, http_failed, http, None))
}

/// Retry a transport operation with the shared lost-contact rules.
pub(crate) fn retry<T>(mut operation: impl FnMut(bool) -> Result<T>) -> Result<T> {
    let start = clock::instant();
    let wait = reconnect_window()?;
    let mut announced = false;
    let mut failures = 0_u64;
    let mut http_failed = false;
    loop {
        match operation(http_failed) {
            Err(error)
                if error.downcast_ref::<ConnectionFault>().is_some()
                    || error.downcast_ref::<HttpFault>().is_some() =>
            {
                http_failed |= error.downcast_ref::<HttpFault>().is_some();
                failures = failures.saturating_add(1);
                if !announced {
                    eprintln!("{}", reconnecting(wait));
                    announced = true;
                }
                if start.elapsed() >= wait || interrupt().load(Ordering::Relaxed) {
                    return Err(
                        ConnectionFault(exhausted(&error.to_string(), wait, failures)).into(),
                    );
                }
                thread::sleep(poll_interval()?);
            }
            Err(error) => {
                if let Some(remote) = error.downcast_ref::<RemoteFault>() {
                    return Err(RemoteFault {
                        code: remote.code,
                        message: refusal_message(&remote.message, failures),
                    }
                    .into());
                }
                return Err(error);
            }
            Ok(response) => return Ok(response),
        }
    }
}

pub(crate) fn image_preview(request: &Request) -> Result<Response> {
    call_once(request, false, None, Some(IMAGE_PREVIEW_TIMEOUT))
}

pub(crate) fn image_cleanup(request: &Request) -> Result<Response> {
    if request.verb != "images-apply-job-clean" {
        return image_preview(request);
    }
    call_once(request, false, None, Some(CALL_TIMEOUT)).map_err(|error| {
        if error.is::<RemoteFault>() {
            error
        } else {
            ConnectionFault(format!("job image cleanup outcome unknown: {error}; keep the queue held and the engine quiescent until the apply and any pending deletes are settled; not retrying")).into()
        }
    })
}

pub(crate) fn image_build(request: &Request, target: &str) -> Result<String> {
    let (context, container) = target
        .split_once('/')
        .context("--target must be CONTEXT/CONTAINER")?;
    crate::config::check_name("target context", context)?;
    crate::config::check_name("target container", container)?;
    let timeout = request_timeout(request, true)?;
    // Discovery and stop both bypass HTTP and configuration. Never replay stop by key.
    let stop = request.verb == "images-build-stop";
    let response = exec_call(request, context, container, timeout, || {
        format!("no container {container} on explicit Docker context {context}")
    })
    .map_err(|error| {
        if stop && !error.is::<RemoteFault>() {
            ConnectionFault(format!(
                "image build stop outcome unknown: {error}; not retrying"
            ))
            .into()
        } else {
            error
        }
    })?;
    anyhow::ensure!(
        !response.progress.is_empty(),
        "runner did not return an image build report"
    );
    Ok(response.progress)
}

pub(crate) fn cancel_once(request: &Request) -> Result<Response> {
    // Only an HTTP connection-open failure may fall back: no mutation was sent.
    call_once(request, false, None, Some(Duration::from_secs(2)))
}

/// Submit may wait for the coordinator's full intake deadline plus reply time.
pub(crate) fn submit_timeout(timeout: Duration) -> Duration {
    timeout.max(Duration::from_secs(wrq_core::INTAKE_REPLY_SECS) + Duration::from_secs(30))
}

fn call_once(
    request: &Request,
    http_failed: bool,
    http: Option<&crate::http_transport::UreqTransport>,
    timeout: Option<Duration>,
) -> Result<Response> {
    let settings = crate::config::effective()?;
    let apply = request.verb == "images-apply-job-clean";
    if !apply && !settings.url.value.is_empty() {
        // The replay transport is reused only for its short, paged listing lookup.
        let response =
            if let Some(http) = http.filter(|_| request.verb == "ls" && timeout.is_none()) {
                crate::http_reads::read_with_transport(
                    &settings.url.value,
                    request,
                    http,
                    !http_failed,
                )?
            } else {
                crate::http_reads::read(
                    &settings.url.value,
                    request,
                    attempt_timeout(request, false, timeout)?,
                    !http_failed,
                )?
            };
        if let Some(response) = response {
            return Ok(response);
        }
    }
    anyhow::ensure!(
        request.limit.is_none() && request.before.is_none(),
        "job-list pagination requires an available HTTP runner"
    );
    match exec_call(
        request,
        &settings.context.value,
        &settings.runner.value,
        attempt_timeout(request, true, timeout)?,
        || crate::config::explain_missing_runner(&settings),
    ) {
        Err(error) if error.is::<ExecDeadline>() => {
            retry_read_over_http(request, &settings.url.value, timeout, error)
        }
        result => result,
    }
}

fn attempt_timeout(request: &Request, exec: bool, timeout: Option<Duration>) -> Result<Duration> {
    timeout.map_or_else(|| request_timeout(request, exec), Ok)
}

fn retry_read_over_http(
    request: &Request,
    url: &str,
    timeout: Option<Duration>,
    deadline: anyhow::Error,
) -> Result<Response> {
    // A missing exec reply does not prove a mutation wasn't applied.
    const READS: &[&str] = &[
        "version",
        "versions",
        "status",
        "ls",
        "queue-status",
        "capabilities",
        "runs",
        "series",
    ];
    if url.is_empty() || !READS.contains(&request.verb.as_str()) {
        return Err(deadline);
    }
    eprintln!("wrq: {deadline}; trying HTTP once");
    let timeout = attempt_timeout(request, false, timeout)?;
    crate::http_reads::read(url, request, timeout, false)
        .and_then(|response| response.context("HTTP fallback not available for this request"))
        .map_err(|error| {
            if error.is::<RemoteFault>() {
                error
            } else {
                ExecDeadline(format!("HTTP fallback failed: {error}")).into()
            }
        })
}

fn exec_call(
    request: &Request,
    context: &str,
    container: &str,
    timeout: Duration,
    explain_missing: impl FnOnce() -> String,
) -> Result<Response> {
    let apply = request.verb == "images-apply-job-clean";
    let args = exec_args(context, container, &request.verb);
    let bytes = serde_json::to_vec(request)?;
    let mut command = Command::new("docker");
    command.args(args.into_iter().skip(1));
    if !apply {
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if apply {
            Stdio::inherit()
        } else {
            Stdio::piped()
        })
        .spawn()
        .map_err(|error| ConnectionFault(error.to_string()))?;
    let mut stdin = child.stdin.take().context("Docker stdin was not piped")?;
    // Drain output while uploading, so an early protocol refusal cannot deadlock a large upload.
    let upload = std::thread::spawn(move || -> std::io::Result<()> {
        stdin.write_all(&bytes)?;
        stdin.write_all(b"\n")
    });
    let output = if apply {
        observe_cleanup(child)?
    } else {
        bounded_exec_output(child, &upload, timeout)?
    };
    let sent = upload
        .join()
        .map_err(|_panic| ConnectionFault("upload panicked".into()))?;
    if !output.status.success() {
        let said = failure(output.status, &output.stderr);
        let said = if crate::config::is_missing_container(&said) {
            explain_missing()
        } else {
            said
        };
        return Err(ConnectionFault(said).into());
    }
    sent.map_err(|error| ConnectionFault(error.to_string()))?;
    decode_exec_reply(&output.stdout, apply || request.verb == "images-base-prune")
}

fn bounded_exec_output(
    mut child: Child,
    upload: &JoinHandle<std::io::Result<()>>,
    timeout: Duration,
) -> Result<Output> {
    let stdout = child.stdout.take().context("Docker stdout was not piped")?;
    let stderr = child.stderr.take().context("Docker stderr was not piped")?;
    for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
        crate::launcher::nonblocking(fd).map_err(|error| ConnectionFault(error.to_string()))?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stdout = drain_pipe(stdout, Arc::clone(&stop));
    let stderr = drain_pipe(stderr, Arc::clone(&stop));
    let start = clock::instant();
    let ending = wait_exec(
        &mut child,
        timeout,
        || stdout.is_finished() && stderr.is_finished() && upload.is_finished(),
        || start.elapsed(),
    );
    // A descendant in another session may still hold a pipe. Return only bytes already read.
    stop.store(true, Ordering::Relaxed);
    let (status, expired) = ending.map_err(|error| ConnectionFault(error.to_string()))?;
    let stderr = collect_pipe(stderr)?;
    if expired {
        return Err(exec_deadline(&stderr, timeout).into());
    }
    Ok(Output {
        status,
        stdout: collect_pipe(stdout)?,
        stderr,
    })
}

fn drain_pipe(
    mut pipe: impl Read + Send + 'static,
    stop: Arc<AtomicBool>,
) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        while !stop.load(Ordering::Relaxed) {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    thread::sleep(Duration::from_millis(5))
                }
                Err(error) => return Err(error),
            }
        }
        Ok(bytes)
    })
}

fn collect_pipe(pipe: JoinHandle<std::io::Result<Vec<u8>>>) -> Result<Vec<u8>> {
    pipe.join()
        .map_err(|_panic| ConnectionFault("Docker output reader panicked".into()))?
        .map_err(|error| ConnectionFault(error.to_string()).into())
}

fn wait_exec(
    child: &mut Child,
    timeout: Duration,
    drained: impl Fn() -> bool,
    elapsed: impl Fn() -> Duration,
) -> std::io::Result<(ExitStatus, bool)> {
    let mut term = None;
    loop {
        // Do not reap the group leader until all pipes are done. An exited Docker can
        // leave descendants holding those pipes; an unreaped leader reserves the PGID.
        if drained() {
            if let Some(status) = child.try_wait()? {
                return Ok((status, term.is_some()));
            }
        }
        let now = elapsed();
        if let Some(sent) = term {
            if now.saturating_sub(sent) >= Duration::from_secs(1) {
                signal_group(child, libc::SIGKILL);
                return child.wait().map(|status| (status, true));
            }
        } else if !timeout.is_zero() && now >= timeout {
            signal_group(child, libc::SIGTERM);
            term = Some(now);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[expect(unsafe_code, reason = "std cannot signal a child process group")]
fn signal_group(child: &Child, signal: libc::c_int) {
    let pid = i32::try_from(child.id()).expect("Unix process ID fits pid_t");
    // SAFETY: the child was spawned in its own process group and has not been reaped.
    let _sent = unsafe { libc::kill(-pid, signal) };
}

fn decode_exec_reply(bytes: &[u8], partial_report: bool) -> Result<Response> {
    let response: Response = serde_json::from_slice(bytes)
        .map_err(|error| ConnectionFault(format!("invalid coordinator reply: {error}")))?;
    anyhow::ensure!(
        wrq_core::accepts(response.version),
        "protocol mismatch: update the client to protocol {}",
        response.version
    );
    if let Some(error) = &response.error {
        if partial_report && response.image_plan.is_some() {
            return Ok(response);
        }
        return Err(RemoteFault {
            code: response.code,
            message: error.clone(),
        }
        .into());
    }
    Ok(response)
}

fn wait_cleanup(child: &mut std::process::Child, stop: &AtomicBool) -> Result<()> {
    while child.try_wait()?.is_none() {
        if stop.load(Ordering::Relaxed) {
            // Kill only the local Docker exec client, not the runner's apply task.
            let _killed = child.kill();
            let _reaped = child.wait();
            anyhow::bail!("cleanup observation interrupted");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn observe_cleanup(mut child: Child) -> Result<Output> {
    // Apply bounds individual engine calls on the runner, not the whole request.
    let stdout = child.stdout.take().context("Docker stdout was not piped")?;
    let streamed = thread::spawn(move || read_cleanup_reply(BufReader::new(stdout)));
    wait_cleanup(&mut child, interrupt())?;
    let mut output = child
        .wait_with_output()
        .map_err(|error| ConnectionFault(error.to_string()))?;
    output.stdout = streamed
        .join()
        .map_err(|_panic| ConnectionFault("cleanup reply reader panicked".into()))??;
    Ok(output)
}

fn read_cleanup_reply(reader: impl std::io::BufRead) -> std::io::Result<Vec<u8>> {
    let mut response = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.starts_with("wrq: ") {
            eprintln!("{line}");
        } else {
            response.extend_from_slice(line.as_bytes());
            response.push(b'\n');
        }
    }
    Ok(response)
}

#[cfg(test)]
#[path = "tests/transport_tests.rs"]
mod tests;
