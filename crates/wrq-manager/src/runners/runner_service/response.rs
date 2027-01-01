//! Answers runner protocol requests and reports retained attempt facts.
//! Dispatches socket requests under the appropriate admission and attempt locks.

use super::{
    attempt_error_safe_to_release, attempt_lock, check_start_confirmation_request,
    close_model_start, close_start, ensure, move_cpuset, operation, placement_report,
    quarantine_reason, saved_preparation_refusal, settle_lent_create, settled_history, start,
    start_closed, start_reply, ArchiveLimits, AtomicBool, AttemptLocks, BufReader, Context,
    Duration, Instant, Ordering, Path, Result, Runner, RunnerReply, RunnerRequest, RwLock,
    Shutdown, UnixStream, Write, CLOSE_START, RUNNER_STATUS, RUNNER_STOP,
};
use wrq_core::UnixMillis;

#[cfg(test)]
pub(crate) fn respond(
    root: &Path,
    runner: &Runner,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    socket: UnixStream,
    limits: ArchiveLimits,
) {
    respond_with_wake(root, runner, locks, maintenance, socket, limits, None);
}

pub(crate) fn respond_with_wake(
    root: &Path,
    runner: &Runner,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    socket: UnixStream,
    limits: ArchiveLimits,
    wake: Option<(&AtomicBool, &std::sync::mpsc::Sender<()>)>,
) {
    let received = Instant::now();
    let mut peer_version = wrq_core::PROTOCOL_VERSION;
    let mut report_id = None;
    let mut restart_after_reply = false;
    let mut starting = false;
    let mut fail_if_engine_stalled = false;
    let result = (|| -> Result<RunnerReply> {
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut input = BufReader::new(&socket);
        let verb = crate::service::read_line(&mut input, 128)?;
        let line_limit = if verb.trim_end() == crate::runner_transport::STAGE_UPDATE {
            socket.set_read_timeout(Some(Duration::from_secs(60)))?;
            96 * 1024 * 1024
        } else {
            limits.compressed.saturating_mul(4).div_ceil(3) + 1024 * 1024
        };
        let request: RunnerRequest =
            serde_json::from_str(&crate::service::read_line(input, line_limit)?)?;
        ensure!(
            request.verb == verb.trim_end(),
            "vm verb does not match request"
        );
        ensure!(
            wrq_core::accepts(request.version),
            "protocol mismatch: coordinator {}, runner {}; update the {} to protocol {}",
            request.version,
            wrq_core::PROTOCOL_VERSION,
            if request.version > wrq_core::PROTOCOL_VERSION {
                "runner"
            } else {
                "coordinator"
            },
            request.version.max(wrq_core::PROTOCOL_VERSION)
        );
        peer_version = request.version;
        fail_if_engine_stalled = matches!(
            request.verb.as_str(),
            "runner-info" | "runner-image-check" | crate::runner_transport::FENCED_CHECK
        );
        if matches!(
            request.verb.as_str(),
            "runner-adopt-unlabelled" | "runner-adopt-unlabelled-host"
        ) {
            ensure!(
                request.id == crate::runner_transport::ADOPT_IMAGE_ID,
                "adoption requires image sentinel id"
            );
        }
        use crate::runner_transport::{
            CLAIMED_START, FENCED_CHECK, FENCED_CLAIMED_START, FENCED_START, LEASED_START,
            MODEL_START, MOVE_CPUSET, PLACEMENT_LAUNCH, PLACEMENT_PREPARE, PLACEMENT_RENEW,
        };
        let preparing = request.verb == PLACEMENT_PREPARE;
        ensure!(
            request.verb != LEASED_START,
            "leased start requires placement preparation and launch authorization"
        );
        let lease_operation = matches!(request.verb.as_str(), PLACEMENT_LAUNCH | PLACEMENT_RENEW);
        ensure!(
            !preparing || request.placement_prepare_instance.as_deref() == Some(runner.instance()),
            "placement preparation runner instance mismatch"
        );
        ensure!(
            lease_operation == request.placement_grant.is_some(),
            "placement grant requires a lease verb and vice versa"
        );
        if let Some(grant) = request
            .placement_grant
            .as_ref()
            .or(request.placement_cleanup.as_ref())
        {
            ensure!(
                grant.instance == runner.instance(),
                "placement grant runner instance mismatch"
            );
        }
        let fenced_start = matches!(request.verb.as_str(), FENCED_START | FENCED_CLAIMED_START);
        let fenced = fenced_start || request.verb == FENCED_CHECK;
        let fence_control = crate::runner_image_fence::control(&request.verb);
        let base_prune = crate::base_prune::runner_verb(&request.verb);
        let moving = request.verb == MOVE_CPUSET;
        let model_fence = request.verb == MODEL_START || request.model_dispatch_instance.is_some();
        let closing_start = request.verb == CLOSE_START;
        use crate::runner_transport::{LOAD_FREEZE, LOAD_THAW};
        let load_control = matches!(request.verb.as_str(), LOAD_FREEZE | LOAD_THAW);
        let build_control = matches!(request.verb.as_str(), RUNNER_STATUS | RUNNER_STOP);
        if request.check_lent_create
            || request
                .job
                .as_ref()
                .and_then(|job| job.github_ci.as_ref())
                .is_some_and(|ci| ci.kvm)
            || request.placement_cleanup.is_some()
            || request.prepared_start_owner().is_some()
            || build_control
            || model_fence
            || closing_start
            || request.start_confirm_window_secs.is_some()
            || request.start_confirmation_instance.is_some()
            || load_control
            || fence_control
            || fenced
            || base_prune
            || moving
            || preparing
            || lease_operation
            || matches!(
                request.verb.as_str(),
                "runner-adopt-unlabelled-host"
                    | "runner-image-check"
                    | "runner-discard-image-claim"
            )
        {
            ensure!(
                request.expected_host.as_deref() == Some(runner.config().host.as_str()),
                "runner host mismatch: expected {:?}, actual {}",
                request.expected_host,
                runner.config().host
            );
        }
        if build_control {
            let key = (request.verb == RUNNER_STOP).then_some(request.id.as_str());
            return Ok(RunnerReply {
                build_report: Some(crate::image_build_stop::report(runner, key)?),
                ..Default::default()
            });
        }
        if !matches!(
            request.verb.as_str(),
            "runner-info"
                | "runner-retain"
                | "runner-images-plan"
                | crate::runner_transport::CPU_LOAD
                | crate::runner_transport::STAGE_UPDATE
                | crate::runner_transport::RUNNER_RESTART
        ) {
            crate::manager::valid_id(&request.id)?;
        }
        if request.verb == crate::runner_transport::RUNNER_RESTART {
            restart_after_reply = true;
        }
        let version = super::operations::recovery_version(root, runner, &request)?;
        // Expiry publishes a marker before removing the row. A history-only
        // miss neither needs nor provides placement or resource cleanup proof.
        if request.retention_refresh
            && request.verb == "runner-recover"
            && version.is_none()
            && !wrq_runner::expired::contains(&root.join("attempts"), &request.id)?
        {
            return Ok(RunnerReply {
                missing_attempt: Some(request.id.clone()),
                ..Default::default()
            });
        }
        if request.settled_history {
            return settled_history(root, runner, &request, version);
        }
        let observation = matches!(
            request.verb.as_str(),
            "runner-poll" | "runner-recover" | "runner-logs"
        );
        if observation
            && request.placement_cleanup.is_none()
            && runner.placement_settlement(&request.id)?.is_none()
        {
            runner.placement_deadline(&request.id)?;
        }
        report_id = Some((
            request.id.clone(),
            observation && request.placement_cleanup.is_none(),
            request.verb == "runner-logs",
        ));
        let mutating = lease_operation
            || preparing
            || request.placement_cleanup.is_some()
            || request.check_lent_create
            || model_fence
            || closing_start
            || load_control
            || fenced
            || fence_control
            || moving
            || matches!(
                request.verb.as_str(),
                "runner-start"
                    | CLAIMED_START
                    | "runner-image-check"
                    | "runner-discard-image-claim"
                    | "runner-cancel"
                    | "runner-retain"
                    | "runner-freeze"
                    | "runner-unfreeze"
                    | "runner-pause"
            );
        let _maintenance = if mutating {
            Some(
                if fence_control {
                    maintenance.try_read()
                } else {
                    maintenance.read().map_err(Into::into)
                }
                .map_err(|error| {
                    anyhow::anyhow!("runner maintenance lock busy or poisoned: {error}; retry")
                })?,
            )
        } else {
            None
        };
        let lock = attempt_lock(locks, &request.id)?;
        // Saved snapshots are atomic. Readers must not wait behind a build or stop grace period.
        let _operation = if mutating {
            Some(
                if fence_control || moving || closing_start || request.check_lent_create {
                    lock.try_lock()
                } else {
                    lock.lock().map_err(Into::into)
                }
                .map_err(|error| {
                    anyhow::anyhow!("runner attempt lock busy or poisoned: {error}; retry")
                })?,
            )
        } else {
            None
        };
        if let Some(grant) = &request.placement_cleanup {
            ensure!(
                request.verb == "runner-recover",
                "placement cleanup requires runner-recover"
            );
            runner.check_placement_cleanup(&request.id, grant.deadline_ms)?;
            // No pending start can pass its local deadline after this check under the attempt lock.
            settle_lent_create(runner, &request.id)?;
            return Ok(RunnerReply {
                placement_cleaned: runner.discard_unlaunched_placement(&request.id)?
                    && runner.resources(&request.id)?.is_empty(),
                ..Default::default()
            });
        }
        if moving {
            return move_cpuset(runner, &request);
        }
        check_start_confirmation_request(runner, &request)?;
        if closing_start {
            return close_start(root, runner, &request);
        }
        if fenced_start
            || matches!(
                request.verb.as_str(),
                "runner-start" | CLAIMED_START | MODEL_START | PLACEMENT_PREPARE | PLACEMENT_LAUNCH
            )
        {
            ensure!(
                !start_closed(root, &request.id)?,
                "attempt fenced against start"
            );
            starting = true;
        }
        if preparing || request.verb == PLACEMENT_LAUNCH {
            ensure!(
                runner.placement_lease_ready(),
                "placement expiry enforcer is not ready"
            );
            ensure!(
                !crate::runner_image_fence::enabled(),
                "leased starts do not support image reservations"
            );
        }
        if request.verb == PLACEMENT_RENEW {
            let grant = request
                .placement_grant
                .as_ref()
                .context("missing placement grant")?;
            let attempt = runner.attempt_facts(&request.id)?;
            let cap = UnixMillis::from_millis(attempt.started_ms)
                .saturating_add(Duration::from_millis(attempt.timeout_ms));
            let stop_deadline = UnixMillis::from_millis(
                crate::pool_placement_lease::timeout_stop_deadline(cap.as_millis()),
            );
            let requested_deadline = UnixMillis::from_millis(grant.deadline_ms);
            ensure!(
                attempt.phase == wrq_runner::Phase::Running
                    && crate::service::now_unix() < cap
                    && requested_deadline <= stop_deadline,
                "only a running placement may renew within its timeout"
            );
            let deadline = runner.install_placement_grant(
                &request.id,
                &grant.instance,
                requested_deadline.as_millis(),
                true,
            )?;
            return Ok(RunnerReply {
                placement_deadline_ms: Some(deadline),
                ..Default::default()
            });
        }
        if model_fence {
            if request.verb == MODEL_START
                && request
                    .model_dispatch_instance
                    .as_deref()
                    .is_some_and(|owner| owner != runner.instance())
            {
                return Ok(RunnerReply {
                    not_accepted: true,
                    ..Default::default()
                });
            }
            ensure!(
                request.model_dispatch_instance.as_deref() == Some(runner.instance()),
                "model dispatch runner instance mismatch"
            );
        }
        let observing_start = matches!(request.verb.as_str(), "runner-recover" | "runner-poll");
        if observing_start {
            if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
                return Ok(reply);
            }
            if model_fence
                && request.verb == "runner-recover"
                && close_model_start(root, runner, &request)?
            {
                return Ok(RunnerReply {
                    model_never_started: Some(request.id.clone()),
                    ..Default::default()
                });
            }
        }
        anyhow::ensure!(
            fenced
                || !crate::runner_image_fence::enabled()
                || (request.verb != CLAIMED_START
                    && !crate::runner_image_fence::opaque_work(&request)),
            "missing image reservation"
        );
        if let Some(window) = request.start_confirm_window_secs.map(Duration::from_secs) {
            ensure!(
                received.elapsed() < window,
                "start confirmation window elapsed"
            );
            runner.stage_start_confirmation(&request.id, received, window.as_secs())?;
        }
        if fence_control || fenced {
            return crate::runner_image_fence::with_reservation(
                runner,
                locks,
                &request,
                |builds, mark_start| {
                    if fenced_start {
                        return start_reply(root, runner, &request, || {
                            start(root, runner, &request, limits, locks, Some(mark_start))
                        });
                    }
                    operation(root, runner, &request, limits, locks, maintenance, builds)
                },
            );
        }
        if request.check_lent_create && settle_lent_create(runner, &request.id)? {
            return Ok(RunnerReply {
                lent_create_settled: true,
                ..Default::default()
            });
        }
        let result = operation(root, runner, &request, limits, locks, maintenance, &mut Vec::new()).or_else(|error| {
            // Expiration publishes final facts before removing the live snapshot. A reader that
            // crossed that publication can safely retry the read against the final facts.
            if !mutating && error.downcast_ref::<wrq_runner::Error>().is_some_and(|error| matches!(error, wrq_runner::Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound)) {
                operation(root, runner, &request, limits, locks, maintenance, &mut Vec::new())
            } else { Err(error) }
        });
        match result {
            Ok(mut reply) => {
                if reply.attempt.is_some() {
                    reply.attempt_version = version;
                }
                reply.lent_create_settled |= request.check_lent_create && reply.attempt.is_some();
                Ok(reply)
            }
            Err(error) => {
                // A missed exec reply doesn't stop the original start. Only prove absence
                // after taking its lock, without blocking ordinary snapshot readers.
                let _proof =
                    if observing_start && !mutating {
                        Some(lock.try_lock().map_err(|_| {
                            anyhow::anyhow!("runner attempt operation still in flight")
                        })?)
                    } else {
                        None
                    };
                if observing_start {
                    if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
                        return Ok(reply);
                    }
                }
                let safe_to_release = attempt_error_safe_to_release(root, runner, &request, &error);
                let reason = if safe_to_release
                    && matches!(request.verb.as_str(), "runner-recover" | "runner-poll")
                {
                    quarantine_reason(runner, &request.id).unwrap_or_else(|| error.to_string())
                } else {
                    format!("{error:#}")
                };
                Ok(RunnerReply {
                    error: Some(reason),
                    safe_to_release,
                    ..RunnerReply::default()
                })
            }
        }
    })();
    // A failed start can still leave cleanup work. Notify after releasing the attempt lock
    // but before a slow reader can block the reply.
    if let Some((_, send)) = wake.filter(|_| starting) {
        let _notified = send.send(());
    }
    let mut reply = result.unwrap_or_else(|error| RunnerReply {
        error: Some(error.to_string()),
        ..RunnerReply::default()
    });
    if let Some((id, _, logs_only)) =
        report_id.filter(|(_, observation, _)| *observation || reply.attempt.is_some())
    {
        if let Err(error) = placement_report(runner, &id, &mut reply, logs_only) {
            reply = RunnerReply {
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    }
    reply.version = peer_version;
    // Every reply, an error reply too, names the runner that wrote it.
    reply.host = Some(runner.config().host.clone());
    reply.instance = Some(runner.instance().to_owned());
    note_engine_stall(runner, fail_if_engine_stalled, &mut reply);
    // Serde emits individual punctuation and field fragments. Flush before shutdown.
    let mut output = std::io::BufWriter::new(&socket);
    let _sent = serde_json::to_writer(&mut output, &reply);
    let _newline = output.write_all(b"\n").and_then(|()| output.flush());
    let _closed = socket.shutdown(Shutdown::Both);
    if let Some((flag, send)) = wake.filter(|_| restart_after_reply && reply.error.is_none()) {
        flag.store(true, Ordering::Relaxed);
        let _notified = send.send(());
    }
}

pub(crate) fn note_engine_stall(runner: &Runner, fail_if_stalled: bool, reply: &mut RunnerReply) {
    if let Some(stalled) = runner.engine_poll_stalled(runner.config().engine_stall_after) {
        let secs = stalled.as_secs();
        reply.engine_stalled_secs = Some(secs);
        if fail_if_stalled && reply.error.is_none() {
            reply.error = Some(format!("container engine polling stalled for {secs} s"));
        }
    }
}
