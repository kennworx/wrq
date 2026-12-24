//! The runner update commands use HTTP only; only progress reads are replayed.
use crate::{
    cli::UpdateCommand,
    config,
    follow::sleep_interruptibly,
    http_transport::UreqTransport,
    transport::{self, ConnectionFault, HttpFault, RemoteFault},
};
use anyhow::{ensure, Result};
use std::{
    fmt::Debug,
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use wrq_api::{
    client::{wrq, Error},
    types::{Anon1, UpdateProgress, UpdateReply, UpdateRequest},
};

#[cfg(test)]
#[path = "tests/update_tests.rs"]
mod tests;

// Update actions can verify a Forge candidate or wait for switch preparation.
// Status and progress reads do not wait for the build or the switch.
const UPDATE_ACTION_SECONDS: u64 = 30;

struct Update<'a> {
    base: &'a str,
    transport: UreqTransport,
    action_timeout: Duration,
}

pub(crate) fn run(
    command: Option<&UpdateCommand>,
    build_only: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let settings = config::effective()?;
    let base = &settings.url.value;
    ensure!(
        !base.is_empty(),
        "runner updates require an HTTP URL (wrq config set url)"
    );
    let update = Update {
        base,
        transport: UreqTransport::new(Duration::from_secs(transport::call_seconds()?)),
        action_timeout: Duration::from_secs(transport::number(
            "WRQ_CALL_SECS",
            UPDATE_ACTION_SECONDS,
        )?),
    };
    match command {
        Some(command) => update.single(command, out),
        None => update.wait(build_only, out, stop),
    }
}

impl Update<'_> {
    fn single(&self, command: &UpdateCommand, out: &mut impl Write) -> Result<u8> {
        let mut confirm_schema = None;
        let (verb, commit, allow_unverified, version) = match command {
            UpdateCommand::Check => ("check", None, None, None),
            UpdateCommand::Build {
                commit,
                allow_unverified,
            } => (
                "build",
                commit.clone(),
                allow_unverified.then_some(true),
                None,
            ),
            UpdateCommand::Hold => ("hold", None, None, None),
            UpdateCommand::Unhold => ("unhold", None, None, None),
            UpdateCommand::Apply {
                version,
                confirm_schema: confirm,
            } => {
                confirm_schema = confirm.then_some(true);
                ("apply", None, None, version.clone())
            }
            UpdateCommand::Rollback => ("rollback", None, None, None),
            UpdateCommand::Status => return self.status(out),
        };
        let body = UpdateRequest {
            verb: verb.into(),
            commit,
            allow_unverified,
            version,
            confirm_schema,
            expected_commit: None,
        };
        writeln!(out, "{}", self.post(body)?.message)?;
        Ok(0)
    }

    fn post(&self, body: UpdateRequest) -> Result<UpdateReply> {
        let mutating = body.verb != "check";
        pollster::block_on(wrq::client_update::send(
            &UreqTransport::new(self.action_timeout),
            self.base,
            &wrq::client_update::Request { body },
        ))
        .map_err(|error| call_error(error, mutating, false))
    }

    fn status(&self, out: &mut impl Write) -> Result<u8> {
        let status = pollster::block_on(wrq::client_update_status::send(
            &self.transport,
            self.base,
            &wrq::client_update_status::Request {},
        ))
        .map_err(|error| call_error(error, false, false))?;
        writeln!(out, "runner {}", status.current)?;
        let hold = if status.held { "held" } else { "not held" };
        writeln!(out, "scheduled update checks: {hold}")?;
        writeln!(
            out,
            "last check: {}",
            status.check.as_deref().unwrap_or("none")
        )?;
        if let Some(reason) = status.autoupdate_status {
            writeln!(out, "autoupdate: {reason}")?;
        }
        if let Some(restart) = status.restart {
            writeln!(
                out,
                "restart: {} ({} running, {})",
                restart.state, restart.running_jobs, restart.reason
            )?;
        }
        if let Some(hosts) = status.hosts {
            for host in hosts {
                let ver = host.version.as_deref().unwrap_or("unknown");
                let state = if host.available { "up" } else { "down" };
                writeln!(
                    out,
                    "host: {} ({}) {} [{}]",
                    host.host, host.role, ver, state
                )?;
            }
        }
        for build in status.builds {
            writeln!(out, "{}: {}", build.version, progress_line(&build))?;
        }
        for record in status.history {
            let outcome = match record.applied_outcome {
                Anon1::String(outcome) => outcome,
                Anon1::Anon2(reason) => format!("rolled back: {}", reason.rolled_back),
            };
            let detail = record
                .apply_failure
                .as_deref()
                .or(record.build_failure.as_deref())
                .unwrap_or(&outcome);
            writeln!(out, "history: {}: {detail}", record.version)?;
        }
        Ok(0)
    }

    fn wait(&self, build_only: bool, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
        let poll = Duration::from_millis(transport::number("WRQ_POLL_MS", 500)?);
        let reconnect = transport::number("WRQ_RECONNECT_SECS", transport::RECONNECT_SECONDS)?;
        check_interrupt(stop)?;
        let mut body = UpdateRequest {
            verb: "build".into(),
            version: None,
            commit: None,
            allow_unverified: None,
            confirm_schema: None,
            expected_commit: None,
        };
        let reply = self.post(body.clone())?;
        let version = reply
            .version
            .ok_or_else(|| fault("build reply has no version"))?;
        eprintln!("wrq: {}", reply.message);
        let input = wrq::client_update_progress::Request {
            version: Some(version.clone()),
        };
        let mut previous = String::new();
        loop {
            let progress = self.progress(&input, poll, reconnect, stop)?;
            if progress.version != version {
                return Err(fault("progress reply names a different build"));
            }
            if report(&progress, &mut previous)? {
                if !build_only {
                    check_interrupt(stop)?;
                    body.verb = "apply".into();
                    body.version = Some(version);
                    let reply = self.post(body)?;
                    writeln!(out, "{}", reply.message)?;
                }
                return Ok(0);
            }
            sleep_interruptibly(poll, stop, &mut std::thread::sleep);
        }
    }

    fn progress(
        &self,
        input: &wrq::client_update_progress::Request,
        poll: Duration,
        reconnect: u64,
        stop: &AtomicBool,
    ) -> Result<UpdateProgress> {
        let mut lost = None;
        let mut failures = 0_u64;
        loop {
            check_interrupt(stop)?;
            let result = pollster::block_on(wrq::client_update_progress::send(
                &self.transport,
                self.base,
                input,
            ))
            .map_err(|error| call_error(error, false, true));
            check_interrupt(stop)?;
            let error = match result {
                Err(error) if error.is::<HttpFault>() => error,
                result => return result,
            };
            let start = lost.get_or_insert_with(|| {
                let now = Instant::now();
                eprintln!("{}", transport::reconnecting(reconnect));
                now
            });
            failures = failures.saturating_add(1);
            let window = Duration::from_secs(reconnect);
            sleep_interruptibly(
                poll.min(window.saturating_sub(start.elapsed())),
                stop,
                &mut std::thread::sleep,
            );
            check_interrupt(stop)?;
            if start.elapsed() >= window {
                return Err(ConnectionFault(transport::exhausted(
                    &error.to_string(),
                    reconnect,
                    failures,
                ))
                .into());
            }
        }
    }
}

fn check_interrupt(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(RemoteFault {
            code: 130,
            message: "update wait interrupted; the build was not cancelled".into(),
        }
        .into());
    }
    Ok(())
}

fn report(progress: &UpdateProgress, previous: &mut String) -> Result<bool> {
    let line = progress_line(progress);
    match progress.state.as_str() {
        "failed" | "superseded" | "unknown" | "recorded" => {
            return Err(fault(format!("{}: {line}", progress.version)));
        }
        "staged" | "passed" | "pending" | "Queued" | "Running" | "Stopping" | "Ended" => {}
        state => return Err(fault(format!("unrecognized build state: {state}"))),
    }
    if *previous != line {
        eprintln!("wrq: {}: {line}", progress.version);
        *previous = line;
    }
    Ok(progress.state == "staged")
}

fn progress_line(progress: &UpdateProgress) -> String {
    let detail = progress.detail.as_deref().unwrap_or("no reason recorded");
    let job = &progress.job_id;
    match progress.state.as_str() {
        "pending" => "build request pending".into(),
        "passed" => format!("build Job passed ({job}); waiting for publication"),
        "staged" => "version staged".into(),
        // The API derives job_id even for a source fetch that never creates a Job.
        "failed" if detail == "runner version source: fetch failed" => {
            "fetch failed before a Job was created".into()
        }
        "failed" => format!("build failed: {detail}"),
        "superseded" => "pending request superseded".into(),
        "unknown" => "unknown build".into(),
        "recorded" => "build recorded but version is not staged".into(),
        state => format!("build Job {job}: {state}"),
    }
}

fn fault(message: impl Into<String>) -> anyhow::Error {
    RemoteFault {
        code: 70,
        message: message.into(),
    }
    .into()
}

fn call_error<R: Debug>(error: Error<R>, mutating: bool, retry_read: bool) -> anyhow::Error {
    let message = match error {
        Error::Request(message) => return anyhow::anyhow!("{message}"),
        Error::Decode {
            status, message, ..
        } if status.is_success() => {
            let error = transport::decode_fault("HTTP update response", status, &message);
            return if mutating {
                fault(format!("{error}; operation outcome unknown"))
            } else {
                error
            };
        }
        Error::Unlisted { status, body } => {
            let message = format!("HTTP {status}: {}", String::from_utf8_lossy(&body));
            if !matches!(status.as_u16(), 502..=504) {
                let reply = serde_json::from_slice::<wrq_coordinator::Response>(&body).ok();
                return reply
                    .and_then(|r| {
                        Some(
                            RemoteFault {
                                code: r.code,
                                message: r.error?,
                            }
                            .into(),
                        )
                    })
                    .unwrap_or_else(|| fault(message));
            }
            message
        }
        error => error.to_string(),
    };
    if mutating {
        fault(format!("{message}; operation outcome unknown"))
    } else if retry_read {
        HttpFault(message).into()
    } else {
        ConnectionFault(message).into()
    }
}
