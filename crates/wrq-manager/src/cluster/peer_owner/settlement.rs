//! Verifies peer completion and commits the owner job and final log.
//! Validates the final report and log before saving the owner's terminal state.

use super::{
    ensure, sha256_bytes, CompleteReply, CompleteRequest, CompleteStatus, Context, EndpointId,
    JobId, Manager, Outcome, PeerBlobRegistry, PeerOutcome, Phase, Result, Store,
    DEFAULT_MAX_PEER_LOG_BYTES,
};

/// Atomically verify an inbound `complete` push, validate and persist its bounded final job log
/// blob, transition `coordinator.state.peer_owner` to `Finished`, settle the local `Manager`
/// job and pool state, and save once to durable storage.
pub fn accept_peer_complete<S: Store>(
    coordinator: &mut Manager<S>,
    blob_registry: &PeerBlobRegistry,
    caller: EndpointId,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
    now_ms: u64,
) -> Result<CompleteReply> {
    let Some(job_id) = coordinator.state.peer_owner.match_complete(caller, req) else {
        return Ok(CompleteReply {
            status: CompleteStatus::Rejected,
        });
    };
    validate_owner_settlement(coordinator, &job_id, req, log_bytes)?;
    write_peer_log_atomic(&coordinator.root, &job_id, log_bytes)?;
    let (reply, _) = coordinator
        .state
        .peer_owner
        .commit_complete(blob_registry, caller, req);
    apply_local_settlement(coordinator, &job_id, req, now_ms)?;
    Ok(reply)
}

/// Settle a stolen job in the owner's local coordinator state and store its verified final job log
/// blob as if it ran locally.
pub fn settle_stolen_job_on_owner<S: Store>(
    coordinator: &mut Manager<S>,
    job_id: &str,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
    now_ms: u64,
) -> Result<()> {
    validate_owner_settlement(coordinator, job_id, req, log_bytes)?;
    write_peer_log_atomic(&coordinator.root, job_id, log_bytes)?;
    apply_local_settlement(coordinator, job_id, req, now_ms)
}

fn validate_owner_settlement<S: Store>(
    coordinator: &Manager<S>,
    job_id: &str,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
) -> Result<()> {
    ensure!(
        is_safe_job_id(job_id),
        "invalid owner job id `{job_id}` for peer completion"
    );
    ensure!(
        coordinator.state.jobs.contains_key(job_id),
        "unknown owner job `{job_id}` for peer completion"
    );
    if let Some(expected_hash) = &req.log_blob_hash {
        let bytes = log_bytes.context("missing peer log blob for advertised log_blob_hash")?;
        let actual_len = bytes.len() as u64;
        ensure!(
            actual_len <= DEFAULT_MAX_PEER_LOG_BYTES,
            "peer log blob exceeds cap ({actual_len} > {DEFAULT_MAX_PEER_LOG_BYTES})"
        );
        if let Some(expected_bytes) = req.log_blob_bytes {
            ensure!(
                actual_len == expected_bytes,
                "peer log blob length mismatch ({actual_len} != {expected_bytes})"
            );
        }
        ensure!(
            sha256_bytes(bytes) == *expected_hash,
            "peer log blob sha256 mismatch"
        );
    } else if let Some(bytes) = log_bytes {
        ensure!(
            (bytes.len() as u64) <= DEFAULT_MAX_PEER_LOG_BYTES,
            "peer log blob exceeds cap"
        );
    }
    Ok(())
}

fn write_peer_log_atomic(
    root: &std::path::Path,
    job_id: &str,
    log_bytes: Option<&[u8]>,
) -> Result<()> {
    let Some(bytes) = log_bytes else {
        return Ok(());
    };
    let log_dir = root.join("peer-logs");
    std::fs::create_dir_all(&log_dir)?;
    let tmp_path = log_dir.join(format!("{job_id}.log.tmp"));
    let final_path = log_dir.join(format!("{job_id}.log"));
    std::fs::write(&tmp_path, bytes)?;
    std::fs::rename(&tmp_path, &final_path)?;
    Ok(())
}

fn apply_local_settlement<S: Store>(
    coordinator: &mut Manager<S>,
    job_id: &str,
    req: &CompleteRequest,
    now_ms: u64,
) -> Result<()> {
    let outcome = map_peer_outcome(&req.outcome, req.exit_code);
    if let Some(pool) = coordinator.state.pool.as_mut() {
        let id = JobId::new(job_id);
        let _ = pool.withdraw(&id);
        let _ = pool.finish(&id);
    }
    let job = coordinator
        .state
        .jobs
        .get_mut(job_id)
        .with_context(|| format!("unknown owner job `{job_id}` for peer completion"))?;
    job.phase = Phase::Ended;
    job.outcome = Some(outcome);
    job.ended_ms = Some(now_ms);
    coordinator
        .store
        .save_as(&coordinator.state, "peer_complete")?;
    coordinator.unsaved = false;
    Ok(())
}

fn is_safe_job_id(job_id: &str) -> bool {
    !job_id.is_empty()
        && job_id != "."
        && job_id != ".."
        && !job_id.contains(['/', '\\', '\0'])
        && !job_id.contains("..")
}

fn map_peer_outcome(outcome: &PeerOutcome, exit_code: Option<i32>) -> Outcome {
    match outcome {
        PeerOutcome::Passed => Outcome::Passed,
        PeerOutcome::Failed => Outcome::Failed(exit_code.unwrap_or(1)),
        PeerOutcome::Oom => Outcome::Oom,
        PeerOutcome::Timeout => Outcome::Timeout,
        PeerOutcome::Cancelled => Outcome::Cancelled,
        PeerOutcome::Error => Outcome::Error("peer execution error".into()),
        PeerOutcome::Paused => Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Requested,
            "paused on peer",
        )),
        PeerOutcome::Unexpected => Outcome::Unexpected,
    }
}
