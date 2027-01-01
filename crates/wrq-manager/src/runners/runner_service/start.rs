//! Fences and records attempt starts before launching admitted jobs.
//! Validates placement identity and recovers accepted starts without launching twice.

use super::{
    attempt_lock, ensure, ArchiveLimits, AttemptLocks, Context, Path, Phase, Result, Runner,
    RunnerReply, RunnerRequest, CLOSE_START,
};
use crate::image_fence::journal;
use rusqlite::{params, OptionalExtension};

const STARTS: &str = "start-fences.sqlite";
const SCHEMA: &str = "
    CREATE TABLE closed_start (attempt TEXT PRIMARY KEY) STRICT;
    CREATE TABLE model_dispatch (
        attempt TEXT PRIMARY KEY,
        accepted INTEGER NOT NULL CHECK(accepted IN (0,1))
    ) STRICT;
    CREATE TABLE preparation_refusal (
        attempt TEXT PRIMARY KEY,
        message TEXT NOT NULL
    ) STRICT;";

pub(super) fn check_start_confirmation_request(
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<()> {
    use crate::runner_transport::{
        CLAIMED_START, FENCED_CLAIMED_START, FENCED_START, MODEL_START, PLACEMENT_LAUNCH,
        PLACEMENT_PREPARE,
    };
    let has_window = request.start_confirm_window_secs.is_some();
    ensure!(
        request.verb != PLACEMENT_LAUNCH
            || (!has_window && request.start_confirm_deadline_ms.is_none()),
        "start confirmation window and deadline belong on placement prepare"
    );
    if has_window {
        ensure!(
            matches!(
                request.verb.as_str(),
                "runner-start"
                    | CLAIMED_START
                    | FENCED_START
                    | FENCED_CLAIMED_START
                    | MODEL_START
                    | PLACEMENT_PREPARE
            ),
            "start confirmation window requires a start or placement prepare"
        );
    }
    if has_window || request.verb == CLOSE_START || request.start_confirmation_instance.is_some() {
        ensure!(
            request.start_confirmation_instance.as_deref() == Some(runner.instance()),
            "start confirmation runner instance mismatch"
        );
    }
    Ok(())
}

pub(crate) fn start_closed(root: &Path, id: &str) -> Result<bool> {
    let Some(db) = journal::existing(&root.join(STARTS))? else {
        return Ok(false);
    };
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM closed_start WHERE attempt=?1)",
        [id],
        |row| row.get(0),
    )?)
}

// The attempt lock excludes all start verbs, recovery that mutates state, and polling.
// The fence outlives retained attempt facts; it must be durable before returning proof.
pub(crate) fn close_start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<RunnerReply> {
    use crate::runner_transport::ClosedStart;

    let id = &request.id;
    journal::open(&root.join(STARTS), SCHEMA)?.execute(
        "INSERT INTO closed_start(attempt) VALUES(?1) ON CONFLICT(attempt) DO NOTHING",
        [id],
    )?;
    let (state, attempt) = if recorded_attempt(&root.join("attempts"), id)? {
        let mut attempt = runner.recover_attempt(id)?;
        ensure!(attempt.id == *id, "attempt snapshot identity mismatch");
        if attempt.phase == Phase::Queued {
            settle_lent_create(runner, id)?;
            ensure!(
                runner.discard_unlaunched_placement(id)?,
                "placement cleanup not confirmed"
            );
            attempt = runner.recover_attempt(id)?;
        }
        if matches!(attempt.phase, Phase::Running | Phase::Stopping) {
            ensure!(
                runner.start_is_live(&attempt)?,
                "attempt execution not confirmed"
            );
            (ClosedStart::Running, Some(attempt))
        } else {
            ensure!(
                attempt.cleaned && matches!(attempt.phase, Phase::Ended | Phase::Paused),
                "attempt cleanup not confirmed"
            );
            (ClosedStart::FinishedAndCleanedUp, Some(attempt))
        }
    } else if runner.lent_create_cleaned(id)? {
        (ClosedStart::FinishedAndCleanedUp, None)
    } else {
        // A durable pre-launch refusal resolves a prior acceptance. Missing facts alone
        // do not; the final inventory and unsettled-create checks still apply to both.
        ensure!(
            saved_preparation_refusal(root, id)?.is_some()
                || !replay_recorded_start(root, runner, request, true)?,
            "attempt state changed during close; retry"
        );
        (ClosedStart::NotStarted, None)
    };
    if !matches!(state, ClosedStart::Running) {
        ensure!(
            !runner.lent_create_pending(id)? && runner.resources(id)?.is_empty(),
            "attempt cleanup not confirmed"
        );
    }
    Ok(RunnerReply {
        closed_start: Some(state),
        attempt,
        ..Default::default()
    })
}

fn model_dispatch(root: &Path, id: &str) -> Result<Option<bool>> {
    let Some(db) = journal::existing(&root.join(STARTS))? else {
        return Ok(None);
    };
    Ok(db
        .query_row(
            "SELECT accepted FROM model_dispatch WHERE attempt=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

fn record_model_dispatch(root: &Path, id: &str, accepted: bool) -> Result<()> {
    let written = journal::open(&root.join(STARTS), SCHEMA)?.execute(
        "INSERT INTO model_dispatch(attempt,accepted) VALUES(?1,?2)
         ON CONFLICT(attempt) DO UPDATE SET accepted=excluded.accepted WHERE accepted=excluded.accepted",
        params![id, accepted],
    )?;
    ensure!(written == 1, "conflicting model dispatch decision");
    Ok(())
}

// The same attempt lock covers recovery and every start verb.
pub(super) fn close_model_start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<bool> {
    if model_dispatch(root, &request.id)? == Some(true)
        || replay_recorded_start(root, runner, request, true)?
        || !runner.resources(&request.id)?.is_empty()
    {
        return Ok(false);
    }
    record_model_dispatch(root, &request.id, false)?;
    Ok(true)
}

fn model_start_already_recorded(
    root: &Path,
    request: &RunnerRequest,
    job: &crate::Job,
) -> Result<bool> {
    let bound = request.verb == crate::runner_transport::MODEL_START;
    ensure!(
        !bound || job.tla.is_some(),
        "model start requires a model attempt"
    );
    match model_dispatch(root, &request.id)? {
        Some(false) => anyhow::bail!("model attempt fenced against start"),
        Some(true) => Ok(bound),
        None => {
            if !bound && job.tla.is_some() {
                record_model_dispatch(root, &request.id, true)?;
            }
            Ok(false)
        }
    }
}

fn claimed_start(request: &RunnerRequest) -> bool {
    use crate::runner_transport::{CLAIMED_START, FENCED_CLAIMED_START};
    matches!(request.verb.as_str(), CLAIMED_START | FENCED_CLAIMED_START)
}

/// Under the attempt lock, settle any uncertain create. True means there is a durable
/// cleanup proof in place of an attempt snapshot.
pub(crate) fn settle_lent_create(runner: &Runner, id: &str) -> Result<bool> {
    if runner.lent_create_pending(id)? {
        let mut attempt = runner.recover_attempt(id).ok();
        ensure!(
            runner.settle_lent_create(id, attempt.as_mut())?,
            "lent CPU reservation held: Compose create settlement unknown"
        );
    }
    Ok(runner.lent_create_cleaned(id)?)
}

fn preparation_refusal(message: String) -> RunnerReply {
    RunnerReply {
        error: Some(message),
        safe_to_release: true,
        lent_create_settled: true,
        ..Default::default()
    }
}

pub(super) fn saved_preparation_refusal(root: &Path, id: &str) -> Result<Option<RunnerReply>> {
    let Some(db) = journal::existing(&root.join(STARTS))? else {
        return Ok(None);
    };
    Ok(db
        .query_row(
            "SELECT message FROM preparation_refusal WHERE attempt=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?
        .map(preparation_refusal))
}

pub(crate) fn start_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    run: impl FnOnce() -> Result<wrq_runner::Attempt>,
) -> Result<RunnerReply> {
    if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
        if claimed_start(request) {
            ensure!(
                claim_token(request).is_none_or(|token| token.instance() == runner.instance()),
                ForeignClaim
            );
        }
        return Ok(reply);
    }
    let result = run();
    // These timeouts happen before any launch if there is no attempt or unsettled
    // create. Keep the terminal refusal even when the client has already gone away.
    if let Err(error) = &result {
        if matches!(
            error.downcast_ref::<wrq_runner::Error>(),
            Some(wrq_runner::Error::Io(io))
                if io.kind() == std::io::ErrorKind::TimedOut && io.to_string().starts_with("docker ")
        ) && !error.is::<UncertainAttemptRecord>()
            && !recorded_attempt(&root.join("attempts"), &request.id)?
            && !runner.lent_create_pending(&request.id)?
        {
            let message = format!("{error:#}");
            journal::open(&root.join(STARTS), SCHEMA)?.execute(
                "INSERT INTO preparation_refusal(attempt,message) VALUES(?1,?2)",
                [&request.id, &message],
            )?;
            return Ok(preparation_refusal(message));
        }
    }
    let mut reply = RunnerReply::default();
    let fenced = request
        .job
        .as_ref()
        .is_some_and(crate::Job::checks_launch_settlement);
    match result {
        Ok(attempt) => {
            runner.confirm_launch_receipt(&attempt)?;
            let check = request
                .admission
                .as_ref()
                .and_then(|admission| admission.tests_pool.as_ref())
                .is_some_and(|share| share.lent);
            reply.lent_create_settled =
                (check || fenced) && !runner.lent_create_pending(&request.id)?;
            reply.attempt = Some(attempt);
        }
        Err(error)
            if (claimed_start(request) || request.prepared_start_owner().is_some())
                && matches!(
                    error.downcast_ref(),
                    Some(wrq_runner::Error::StalePreparedClaim)
                ) =>
        {
            reply.not_accepted = true;
        }
        Err(error) if fenced || request.verb == crate::runner_transport::PLACEMENT_PREPARE => {
            // The start owns the attempt lock. A probe cannot launch before attempt state is
            // saved; account for expired state and an unresolved launch marker as well.
            reply.safe_to_release = !error.is::<ForeignClaim>()
                && !error.is::<UncertainAttemptRecord>()
                && recorded_attempt(&root.join("attempts"), &request.id).is_ok_and(|found| !found)
                && !runner.lent_create_pending(&request.id).unwrap_or(true)
                && runner
                    .resources(&request.id)
                    .is_ok_and(|ids| ids.is_empty());
            reply.lent_create_settled = reply.safe_to_release;
            reply.error = Some(format!("{error:#}"));
        }
        Err(error) => return Err(error),
    }
    Ok(reply)
}

pub(super) fn start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    mark_start: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<wrq_runner::Attempt> {
    let archives = attempt_lock(locks, "@archives")?;
    let _archive = archives
        .lock()
        .map_err(|_poison| anyhow::anyhow!("archive lock poisoned"))?;
    crate::manager::valid_id(&request.id)?;
    let mut job = request.job.clone().context("runner-start requires job")?;
    ensure!(job.attempt_id() == request.id, "runner attempt id mismatch");
    validate_placement_job(request, &job, runner.config().scratch_dir.is_some())?;
    if model_start_already_recorded(root, request, &job)? {
        return runner
            .recover_attempt(&request.id)
            .context(UncertainAttemptRecord);
    }
    ensure!(
        !runner.lent_create_cleaned(&request.id)?,
        "attempt was already settled by lent create cleanup"
    );
    let preparing = request.verb == crate::runner_transport::PLACEMENT_PREPARE;
    let claimed = claimed_start(request);
    let bound = request.verb == crate::runner_transport::MODEL_START;
    let prepared_owner = request.prepared_start_owner();
    let prepare_claim = prepared_owner.is_some();
    if let Some(attempt) = start_acceptance(root, runner, request, &job, bound, prepared_owner)? {
        return Ok(attempt);
    }
    ensure!(
        runner.resources(&request.id)?.is_empty(),
        "attempt resources exist without state; refusing another start"
    );
    // A missing token proves non-acceptance only after checking for a recorded attempt.
    if claimed && claim_token(request).is_none() {
        return Err(wrq_runner::Error::StalePreparedClaim.into());
    }
    use crate::runner_transport::{FENCED_CLAIMED_START, FENCED_START};
    job.tree = crate::store_archive(
        root,
        request
            .archive
            .as_deref()
            .context("runner-start requires archive")?,
        limits,
    )?;
    let admission = request
        .admission
        .as_ref()
        .context("runner-start requires admission")?;
    ensure!(
        admission.id == wrq_core::JobId::new(&job.id) && admission.cpus == job.cpu_ids,
        "runner admission does not match job"
    );
    ensure!(
        admission
            .tests_pool
            .as_ref()
            .filter(|share| share.lent)
            .is_none_or(|share| {
                request.expected_host.as_deref() == Some(&runner.config().host)
                    && share
                        .ids
                        .iter()
                        .all(|cpu| runner.config().tla_cpus.contains(cpu))
            }),
        "lent launch does not match runner host or TLA CPUs"
    );
    if preparing {
        let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
        let declared = crate::service::admitted_container_job(file.job(&job.name)?, admission);
        let until = request
            .placement_prepare_until_ms
            .context("missing preparation deadline")?;
        runner.observe_attempt_images(
            &job.id,
            &request.id,
            &job.source.project,
            &job.tree,
            wrq_runner::ImageUseSource::Compose(&declared, None, false),
        );
        return Ok(runner.prepare_placement(
            wrq_runner::RunRequest {
                id: &request.id,
                tree: &job.tree,
                job: &declared,
                cpu_ids: &job.cpu_ids,
                tests_pool: admission.tests_pool.as_ref(),
                args: &job.args,
                project: &job.source.project,
                worktree: &job.source.worktree,
                owner: job.source.owner.as_deref(),
            },
            until,
        )?);
    }
    let project_claimed = request
        .images
        .as_ref()
        .map(|images| runner.claim_prepared_project(&request.id, images))
        .transpose()?;
    ensure!(
        project_claimed.unwrap_or(true),
        "prepared Compose project name is no longer available"
    );
    let mut prepared = request.images.as_ref().filter(|_| prepare_claim).cloned();
    if let Some(images) = prepared.as_mut().filter(|images| images.claim.is_none()) {
        // Claim before saving the attempt; a stale prepared image has not been accepted yet.
        runner.claim_prepared_images(&request.id, images)?;
    }
    let no_build = wrq_runner::PreparedImages::default();
    let images = prepared.as_ref().or(request.images.as_ref()).or_else(|| {
        (matches!(request.verb.as_str(), FENCED_START | FENCED_CLAIMED_START)).then_some(&no_build)
    });
    crate::service::observe_start_images(runner, &job, admission, request.size.as_ref(), images);
    crate::forge::bootstrap::receive(&mut job, request);
    let forge = &crate::forge_adapter::Forgejo;
    if claimed || bound || prepare_claim {
        let mut mark_start = mark_start;
        let mut accept = || {
            if bound {
                record_model_dispatch(root, &request.id, true).map_err(std::io::Error::other)?;
            }
            runner
                .retention_store()
                .and_then(|store| store.number_start(&request.id))
                .map_err(std::io::Error::other)?;
            mark_start.as_mut().map_or(Ok(()), |mark| mark())
        };
        return crate::service::start_job(
            forge,
            runner,
            &job,
            admission,
            request.size.as_ref(),
            images,
            Some(&mut accept),
        );
    }
    crate::service::start_job(
        forge,
        runner,
        &job,
        admission,
        request.size.as_ref(),
        images,
        mark_start,
    )
}

/// Recover prior acceptance before checking a claim; keep legacy acceptance ordering otherwise.
fn start_acceptance(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    job: &crate::Job,
    bound: bool,
    prepared_owner: Option<&str>,
) -> Result<Option<wrq_runner::Attempt>> {
    if let Some(owner) = prepared_owner {
        ensure!(owner == runner.instance(), ForeignClaim);
    }
    let claim_checked = claimed_start(request) || prepared_owner.is_some();
    if claim_checked {
        validate_claimed_dispatch(runner, request, job)?;
    } else if !bound {
        runner.retention_store()?.number_start(&request.id)?;
    }
    if replay_recorded_start(root, runner, request, claim_checked || bound)? {
        return recover_recorded_start(runner, &request.id, claim_checked).map(Some);
    }
    Ok(None)
}

fn recover_recorded_start(runner: &Runner, id: &str, claimed: bool) -> Result<wrq_runner::Attempt> {
    if claimed {
        runner.retention_store()?.number_start(id)?;
    }
    runner.recover_attempt(id).context(UncertainAttemptRecord)
}

fn validate_placement_job(
    request: &RunnerRequest,
    job: &crate::Job,
    has_scratch: bool,
) -> Result<()> {
    if request.verb != crate::runner_transport::PLACEMENT_PREPARE {
        ensure!(
            !job.placement_successor,
            "fenced successor requires placement preparation"
        );
        return Ok(());
    }
    ensure!(
        request.images.is_none() && request.image_reservation.is_none(),
        "placement preparation does not support image claims"
    );
    ensure!(
        job.tla.is_none() && !job.is_ci() && !job.id.starts_with(crate::version_build::PREFIX),
        "leased start requires an ordinary container job"
    );
    ensure!(
        crate::pool_placement_lease::fenced_attempt_number(job),
        "leased starts require the first attempt or a fenced-loss successor"
    );
    let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
    let declared = file.job(&job.name)?;
    ensure!(
        !declared.freeze,
        "leased start does not support freeze-ready jobs"
    );
    ensure!(
        !(declared.tools && declared.image.is_some()),
        "leased start does not support a foreign-tools probe"
    );
    ensure!(
        declared.outputs.is_empty() && !(has_scratch && declared.scratch),
        "leased start does not support declared outputs or scratch cleanup"
    );
    Ok(())
}

fn replay_recorded_start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    claimed: bool,
) -> Result<bool> {
    if claimed {
        let attempts = root.join("attempts");
        let found = recorded_attempt(&attempts, &request.id).context(UncertainAttemptRecord)?;
        if !found {
            // The acceptance record outlives the attempt facts and containers. Losing those
            // facts cannot turn a previously accepted start into a proven refusal.
            let accepted = runner
                .retention_store()
                .and_then(|store| store.accepted_start(&request.id))
                .context(UncertainAttemptRecord)?;
            ensure!(!accepted, UncertainAttemptRecord);
        }
        return Ok(found);
    }
    Ok(runner.has_attempt(&request.id).unwrap_or(false)
        || runner.recover_attempt(&request.id).is_ok())
}

pub(super) fn attempt_error_safe_to_release(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    error: &anyhow::Error,
) -> bool {
    if error.is::<ForeignClaim>() || error.is::<UncertainAttemptRecord>() {
        return false;
    }
    let is_cancel = request.verb == "runner-cancel";
    let no_record = if claimed_start(request) || is_cancel {
        recorded_attempt(&root.join("attempts"), &request.id).is_ok_and(|found| !found)
    } else {
        !runner.has_attempt(&request.id).unwrap_or(true)
    };
    let is_not_found = error.downcast_ref::<wrq_runner::Error>().is_some_and(
        |err| matches!(err, wrq_runner::Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
    );
    let record = if !no_record {
        wrq_core::AttemptRecordPresence::Present
    } else if is_not_found {
        wrq_core::AttemptRecordPresence::Missing
    } else {
        wrq_core::AttemptRecordPresence::Corrupt
    };
    if is_cancel {
        if wrq_core::decide_recordless_cancel(true, record, false)
            != wrq_core::RecordlessCancelAction::TeardownRecordless
        {
            return false;
        }
        let teardown_complete = runner.cleanup_recordless(&request.id).unwrap_or(false);
        let resources_empty = runner
            .resources(&request.id)
            .is_ok_and(|ids| ids.is_empty());
        return wrq_core::recordless_safe_to_release(record, resources_empty, teardown_complete);
    }
    no_record
        && runner
            .resources(&request.id)
            .is_ok_and(|ids| ids.is_empty())
}

pub(crate) fn recorded_attempt(attempts: &Path, id: &str) -> Result<bool> {
    if wrq_runner::attempt_version_readonly(attempts, id).is_some() {
        return Ok(true);
    }
    wrq_runner::expired::contains(attempts, id)
        .with_context(|| format!("check attempt record {id}"))
}

fn validate_claimed_dispatch(
    runner: &Runner,
    request: &RunnerRequest,
    job: &crate::Job,
) -> Result<()> {
    ensure!(
        job.tla.is_none() && !job.is_ci(),
        "claimed starts are for ordinary container jobs"
    );
    ensure!(
        claim_token(request).is_none_or(|token| token.instance() == runner.instance()),
        ForeignClaim
    );
    Ok(())
}

fn claim_token(request: &RunnerRequest) -> Option<&wrq_runner::ClaimToken> {
    request.images.as_ref()?.claim.as_ref()
}

#[derive(Debug, thiserror::Error)]
#[error("claimed start belongs to a different runner instance")]
struct ForeignClaim;

#[derive(Debug, thiserror::Error)]
#[error("cannot recover the recorded attempt")]
struct UncertainAttemptRecord;
