//! Handles runner controls, image operations and retained history replies.
//! Applies controls and image work while preserving attempt and retention evidence.

use super::{
    attempt_lock, ensure, fs, inventory, retain_with_inputs, start, start_reply, Arc,
    ArchiveLimits, AttemptLocks, Context, Path, PathBuf, Result, Runner, RunnerReply,
    RunnerRequest, RwLock, Weak,
};
use wrq_core::UnixMillis;

pub(super) fn placement_report(
    runner: &Runner,
    id: &str,
    reply: &mut RunnerReply,
    logs_only: bool,
) -> Result<()> {
    if let Some((held, stop)) = runner.placement_settlement(id)? {
        if logs_only {
            return Ok(());
        }
        let attempt = reply
            .attempt
            .as_ref()
            .filter(|a| a.phase == wrq_runner::Phase::Ended)
            .context("placement settlement is not cleaned")?;
        if !attempt.cleaned {
            ensure!(
                attempt.id == id && attempt.host == runner.config().host,
                "placement cleanup attempt identity mismatch"
            );
            // Send stop evidence for the display, not an unclean terminal attempt.
            reply.placement_cleaning_up = Some(id.into());
            reply.attempt = None;
        }
        reply.placement_deadline_ms = Some(held);
        reply.placement_stop_ms = Some(stop);
    } else {
        reply.placement_deadline_ms = runner.placement_deadline(id)?;
    }
    Ok(())
}

// Sample before recovery so a concurrent save can only cause an extra refresh.
// Live recovery still works without a stamp, but only a successful read can prove absence.
pub(super) fn recovery_version(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<Option<crate::runner_transport::AttemptVersion>> {
    if request.verb != "runner-recover" {
        return Ok(None);
    }
    let attempts = root.join("attempts");
    let stamp = if request.retention_refresh {
        wrq_runner::try_attempt_version_readonly(&attempts, &request.id)?
    } else {
        wrq_runner::attempt_version_readonly(&attempts, &request.id)
    };
    Ok(stamp.map(
        |(updated_ms, log_count)| crate::runner_transport::AttemptVersion {
            instance: runner.instance().into(),
            stamp: Some(crate::runner_transport::AttemptStamp {
                updated_ms,
                log_count,
            }),
        },
    ))
}

pub(super) fn settled_history(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    version: Option<crate::runner_transport::AttemptVersion>,
) -> Result<RunnerReply> {
    let attempt = runner.recover_attempt(&request.id)?;
    ensure!(
        attempt.cleaned
            && matches!(
                attempt.phase,
                wrq_runner::Phase::Ended | wrq_runner::Phase::Paused
            ),
        "placement history is not settled"
    );
    let mut reply = RunnerReply {
        expired: wrq_runner::expired::contains(&root.join("attempts"), &request.id)?,
        ..Default::default()
    };
    match request.verb.as_str() {
        "runner-recover" => {
            reply.attempt_version = version;
            reply.attempt = Some(attempt);
        }
        "runner-logs" => {
            let page = runner.log_page(&request.id, request.after)?;
            reply.logs = page.lines;
            reply.cursor = page.cursor;
        }
        _ => anyhow::bail!("settled history requires runner-recover or runner-logs"),
    }
    Ok(reply)
}

pub(super) fn move_cpuset(runner: &Runner, request: &RunnerRequest) -> Result<RunnerReply> {
    let placement = request
        .placement_move
        .as_ref()
        .context("missing placement move")?;
    ensure!(
        placement.instance == runner.instance(),
        "runner instance mismatch"
    );
    // respond holds the same attempt lock as all runner start verbs, through Compose create.
    let id = &request.id;
    runner.move_placement(id, placement.generation, &placement.cpus, placement.lent)?;
    Ok(RunnerReply::default())
}

pub(crate) fn quarantine_reason(runner: &Runner, id: &str) -> Option<String> {
    let directory = runner.directory(id);
    // A live directory can belong to a later use of the id, not this evidence.
    if directory.exists() {
        return None;
    }
    let parent = directory.parent()?;
    let prefix = format!("{id}.unreadable");
    let expected = parent.join("attempts.sqlite");
    let entry = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let suffix = name.to_str()?.strip_prefix(&prefix)?;
            let number = if suffix.is_empty() {
                0
            } else {
                suffix.strip_prefix('.')?.parse::<u64>().ok()?
            };
            Some((number, entry))
        })
        .max_by_key(|(number, _)| *number)?
        .1;
    if !entry.file_type().ok()?.is_dir() {
        return None;
    }
    let path = expected.to_str()?;
    let error: String = wrq_runner::snapshot_db::load(&entry.path().join("unreadable-error.sqlite"), |db| {
        db.query_row(
            "SELECT error FROM unreadable_attempt
             WHERE id = 1 AND path = ?1 AND typeof(observed_at_ms) = 'integer' AND observed_at_ms >= 0",
            [path],
            |row| row.get(0),
        )
    }).ok()?;
    Some(format!("unreadable attempt at {path}: {error}"))
}

pub(crate) fn protected_image_names(mut names: Vec<String>) -> Vec<String> {
    names.push("wrq-job:current".into());
    names.push(format!(
        "ghcr.io/martynovs/wrq-model-check:{}",
        include_str!("../../../../../docker.compose/model-check-image-tag").trim()
    ));
    names
}

pub(crate) fn answer_runner_info(
    runner: &Runner,
    request: &RunnerRequest,
    reply: &mut RunnerReply,
) -> Result<()> {
    if request.verb == "runner-info" {
        runner.note_remote_sweep_keys(request.sweep_build_keys.clone());
        match inventory(&runner.config().host) {
            Ok(volumes) => reply.volumes = volumes,
            Err(error) => {
                eprintln!(
                    "wrq: runner {}: volume inventory failed: {error}",
                    runner.config().host
                );
                reply.volumes_error = Some(error.to_string());
            }
        }
        reply.disk = runner.disk_space();
        reply.state_volume = runner.state_volume_size();
        reply.image_report = runner.image_report();
        reply.disk_writes = runner.disk_write_reading();
        reply.cpu_pressure = runner.cpu_pressure();
        reply.topology = runner.config().topology.clone();
        reply.retention_policy = Some(runner.config().into());
        reply.model_dispatch_fence = true;
        reply.start_confirmation_fence = true;
        reply.placement_settlement =
            !crate::runner_image_fence::enabled() && runner.placement_lease_ready();
        reply.placement_lease = reply.placement_settlement;
        reply.placement_prepare_launch = reply.placement_settlement;
        reply.placement_successors = reply.placement_prepare_launch;
        reply.host = Some(runner.config().host.clone());
        reply.runner_version = Some(crate::switch::running_version());
    } else {
        let protected = protected_image_names(request.protected_images.clone());
        reply.image_plan = Some(wrq_runner::preview_images(
            &crate::switch::running_version(),
            &protected,
        )?);
    }
    Ok(())
}

pub(crate) fn check_log(root: &Path, id: &str) -> Result<crate::historical_cache::Remote> {
    check_log_with(root, id, wrq_runner::expired::contains)
}

pub(crate) fn check_log_with(
    root: &Path,
    id: &str,
    mut expired: impl FnMut(&Path, &str) -> Result<bool, wrq_runner::Error>,
) -> Result<crate::historical_cache::Remote> {
    crate::manager::valid_id(id)?;
    let attempts = root.join("attempts");
    if expired(&attempts, id)? {
        return Ok(crate::historical_cache::Remote::Expired);
    }
    if wrq_runner::attempt_version_readonly(&attempts, id).is_some() {
        Ok(crate::historical_cache::Remote::Kept)
    } else if expired(&attempts, id)? {
        Ok(crate::historical_cache::Remote::Expired)
    } else {
        Ok(crate::historical_cache::Remote::Missing)
    }
}

pub(super) fn operation(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    builds: &mut Vec<wrq_runner::Build>,
) -> Result<RunnerReply> {
    if matches!(
        request.verb.as_str(),
        "runner-adopt-unlabelled" | "runner-adopt-unlabelled-host"
    ) {
        return adopt_images(runner, request, maintenance);
    }
    if request.verb == crate::base_prune::CLEAR_INTAKE {
        let _guard = maintenance
            .try_write()
            .map_err(|_| anyhow::anyhow!("runner work is in flight; retry"))?;
        ensure!(!runner.builds.in_flight(), "image build is in flight");
        let report = crate::image_fence::Fence::lock()?
            .clear_intake(&request.id, Some(runner.instance()))?;
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            image_plan: Some(report),
            ..RunnerReply::default()
        });
    }
    if crate::base_prune::runner_verb(&request.verb) {
        let mut reply = crate::base_prune::runner_operation(
            request,
            runner.config().image_keep_base_versions,
            &protected_image_names(runner.configured_images()?.clone()),
        )?;
        reply.host = Some(runner.config().host.clone());
        return Ok(reply);
    }
    if request.verb == "runner-images-inventory" {
        return Ok(RunnerReply {
            image_inventory: Some(wrq_runner::image_inventory()?),
            ..RunnerReply::default()
        });
    }
    if request.verb == "runner-log-check" {
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            log_state: Some(check_log(root, &request.id)?),
            ..RunnerReply::default()
        });
    }
    if matches!(
        request.verb.as_str(),
        "runner-image-check" | crate::runner_transport::FENCED_CHECK
    ) {
        let (checked, build_records, _) =
            check_images(root, runner, request, limits, locks, builds)?;
        return Ok(RunnerReply {
            image_check: Some(checked),
            build_records,
            build_retention_age_secs: Some(runner.config().build_retention_age.as_secs()),
            ..RunnerReply::default()
        });
    }
    if request.verb == crate::runner_transport::CPU_LOAD {
        let (cpu_loads, end) = runner.cpu_load_sample();
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            cpu_loads,
            cpu_load_age: end.map(|end| end.elapsed()),
            ..RunnerReply::default()
        });
    }
    operation_other(root, runner, request, limits, locks)
}

fn adopt_images(
    runner: &Runner,
    request: &RunnerRequest,
    maintenance: &RwLock<()>,
) -> Result<RunnerReply> {
    let min_age = request
        .min_age_s
        .checked_mul(1000)
        .context("minimum age is too large")?;
    Ok(RunnerReply {
        adopt_report: Some(wrq_runner::adopt_unlabelled(
            &request.image_ids,
            crate::service::now(),
            min_age,
            request.dangling,
            maintenance,
            &protected_image_names(runner.configured_images()?.clone()),
        )?),
        ..RunnerReply::default()
    })
}

fn stage_update_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<RunnerReply> {
    let version = request
        .update_version
        .as_deref()
        .context("runner-stage-update requires update_version")?;
    let encoded = request
        .update_bundle
        .as_deref()
        .context("runner-stage-update requires update_bundle")?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
        .context("invalid base64 in runner-stage-update")?;
    crate::github_release::install_verified_bundle(root, version, &bytes)?;
    Ok(RunnerReply {
        host: Some(runner.config().host.clone()),
        ..RunnerReply::default()
    })
}

pub(crate) fn operation_other(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
) -> Result<RunnerReply> {
    let mut reply = RunnerReply::default();
    match request.verb.as_str() {
        "runner-retain" => return retain_reply(root, runner, request, locks),
        "runner-discard-image-claim" => {
            let token = request
                .images
                .as_ref()
                .and_then(|images| images.claim.as_ref())
                .context("discard requires a prepared image claim token")?;
            runner
                .image_claims()
                .release(&request.id, token, wrq_runner::ClaimPhase::Ready)?;
            reply.host = Some(runner.config().host.clone());
        }
        "runner-checkpoint" => {
            ensure!(
                root.join("attempts/checkpoints").join(&request.id).is_dir(),
                "kept checkpoint is missing on its host"
            );
            reply.host = Some(runner.config().host.clone());
        }
        crate::runner_transport::STAGE_UPDATE => return stage_update_reply(root, runner, request),
        crate::runner_transport::RUNNER_RESTART => {
            reply.host = Some(runner.config().host.clone());
        }
        "runner-info" | "runner-images-plan" => answer_runner_info(runner, request, &mut reply)?,
        "runner-start"
        | crate::runner_transport::MODEL_START
        | crate::runner_transport::PLACEMENT_PREPARE
        | crate::runner_transport::CLAIMED_START => {
            reply = start_reply(root, runner, request, || {
                start(root, runner, request, limits, locks, None)
            })?;
        }
        crate::runner_transport::PLACEMENT_LAUNCH => {
            let grant = request
                .placement_grant
                .as_ref()
                .context("missing placement grant")?;
            reply.attempt =
                Some(runner.launch_placement(&request.id, &grant.instance, grant.deadline_ms)?);
        }
        "runner-recover" => reply.attempt = Some(runner.recover_attempt(&request.id)?),
        "runner-poll" => reply.attempt = Some(runner.poll_snapshot(&request.id)?),
        "runner-cancel" => reply.attempt = Some(runner.cancel(&request.id)?),
        "runner-freeze" | "runner-unfreeze" | "runner-pause" => {
            reply.attempt = Some(control(runner, request)?);
        }
        crate::runner_transport::LOAD_FREEZE | crate::runner_transport::LOAD_THAW => {
            let revision = request
                .freeze_revision
                .context("missing load control revision")?;
            let attempt = runner.set_load_frozen(
                &request.id,
                request.verb == crate::runner_transport::LOAD_FREEZE,
                revision,
            )?;
            reply.unfreeze_ack = attempt.unfreeze_ack;
            reply.attempt = Some(attempt);
        }
        "runner-logs" => {
            let page = runner.log_page(&request.id, request.after)?;
            reply.logs = page.lines;
            reply.cursor = page.cursor;
        }
        _ => anyhow::bail!("unknown runner verb {}", request.verb),
    }
    complete_attempt_reply(root, runner, request, reply)
}

fn complete_attempt_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    mut reply: RunnerReply,
) -> Result<RunnerReply> {
    reply.expired = wrq_runner::expired::contains(&root.join("attempts"), &request.id)?;
    if reply.expired && reply.attempt.is_some() {
        reply.attempt = Some(runner.recover_attempt(&request.id)?);
    }
    if let Some(attempt) = &mut reply.attempt {
        reply.placement_prepared = Runner::placement_prepared(attempt);
        report_frozen_duration(&mut attempt.overload_freeze, crate::service::now_unix());
        attempt.usage.samples = runner.take_samples(&request.id);
        attempt.retain_facts_after(request.acknowledged);
    }
    Ok(reply)
}

pub(crate) fn report_frozen_duration(clock: &mut wrq_runner::FreezeTime, now: UnixMillis) {
    if clock.since_ms.is_some() || clock.total_ms != 0 {
        clock.observed_elapsed_ms = Some(clock.elapsed_ms(now.as_millis()));
    }
}

fn retain_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    locks: &AttemptLocks,
) -> Result<RunnerReply> {
    let archives = attempt_lock(locks, "@archives")?;
    let _archive = archives
        .lock()
        .map_err(|_| anyhow::anyhow!("archive lock poisoned"))?;
    let highest = runner.retention_store()?.save_retention(
        &request.checkpoint_refs,
        &request.live_attempts,
        &request.retired_attempts,
        request.coverage.as_ref(),
    )?;
    let removed = retain_with_inputs(root, runner, image_inputs(locks)?)?;
    if let Some(line) = crate::archive::report_sweep(None, removed) {
        eprintln!("{line}");
    }
    let claims = runner.image_claims();
    if let Some(coverage) = &request.claim_coverage {
        claims.reconcile(coverage, &request.retained_claims)?;
    }
    let changed_attempts = if request.cached_attempts.is_empty() {
        Vec::new()
    } else {
        let mut changed = wrq_runner::changed_attempts(
            &root.join("attempts"),
            request
                .cached_attempts
                .iter()
                .filter(|(_, version)| version.instance == runner.instance())
                .map(|(id, version)| {
                    let stamp = version.stamp.as_ref().map(|s| (s.updated_ms, s.log_count));
                    (id.as_str(), stamp)
                }),
        )?;
        changed.extend(
            request
                .cached_attempts
                .iter()
                .filter(|(_, version)| version.instance != runner.instance())
                .map(|(id, _)| id.clone()),
        );
        changed
    };
    Ok(RunnerReply {
        changed_attempts,
        // Measured under the lock every start takes.
        coverage: Some(wrq_runner::Coverage {
            instance: runner.instance().into(),
            number: highest,
        }),
        claim_coverage: Some(claims.coverage()?),
        host: Some(runner.config().host.clone()),
        ..RunnerReply::default()
    })
}

/// An operator control on one attempt; each call is idempotent.
pub(super) fn control(runner: &Runner, request: &RunnerRequest) -> Result<wrq_runner::Attempt> {
    Ok(match request.verb.as_str() {
        "runner-freeze" => runner.set_frozen(&request.id, true)?,
        "runner-unfreeze" => runner.set_frozen(&request.id, false)?,
        _ => runner.request_pause(&request.id)?,
    })
}

pub(super) fn image_inputs(locks: &AttemptLocks) -> Result<std::collections::BTreeSet<PathBuf>> {
    let pins = locks
        .image_inputs
        .lock()
        .map_err(|_| anyhow::anyhow!("image input lock poisoned"))?;
    Ok(pins
        .iter()
        .filter_map(Weak::upgrade)
        .flat_map(|path| [path.with_extension("tar.gz"), (*path).clone()])
        .collect())
}

fn check_images(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    builds: &mut Vec<wrq_runner::Build>,
) -> Result<crate::image_admission::Probe> {
    use crate::image_admission::{check, claim, probe};
    let (checked, batches, age) = if let Some(images) = &request.images {
        probe(runner, &request.id, images.clone(), &request.build_cursors)?
    } else {
        let archives = attempt_lock(locks, "@archives")?;
        let archive_guard = archives
            .lock()
            .map_err(|_| anyhow::anyhow!("archive lock poisoned"))?;
        let mut job = request.image_probe_job()?;
        job.tree = crate::store_archive(
            root,
            request
                .archive
                .as_deref()
                .context("runner-image-check requires archive")?,
            limits,
        )?;
        // Pin the tree before allowing runner-retain to prune. Periodic maintenance excludes
        // the probe with its maintenance read lock. Builds takes a private copy before returning.
        let pin = Arc::new(job.tree.clone());
        {
            let mut pins = locks
                .image_inputs
                .lock()
                .map_err(|_| anyhow::anyhow!("image input lock poisoned"))?;
            pins.retain(|pin| pin.strong_count() != 0);
            pins.push(Arc::downgrade(&pin));
        }
        drop(archive_guard);
        let checked = check(runner, &job, &request.id, &request.build_cursors, builds);
        drop(pin);
        checked?
    };
    Ok((claim(runner, &request.id, checked)?, batches, age))
}
