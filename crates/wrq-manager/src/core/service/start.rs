//! Starts admitted container, model and forge jobs and observes their results.
//! Expands model inputs, records image use and settles asynchronous runner calls.

use super::{
    admission_guard, now, requeue_prepared_start, thread, Attempt, Context, Duration,
    ForgeLifecycle, ForgePolling, Forgejo, Instant, JobFile, Manager, Result, RetryPreparedStart,
    RunRequest, Runner, StartFence, Store,
};

pub(crate) fn poll_due(round_due: bool, decision: wrq_runner::FastSettle) -> bool {
    if decision == wrq_runner::FastSettle::UseRound(wrq_runner::Reason::PollInFlight) {
        return false;
    }
    decision == wrq_runner::FastSettle::FromNote || round_due
}

pub(crate) fn admitted_container_job(
    declared: &wrq_core::ContainerJob,
    admission: &wrq_core::Admission,
) -> wrq_core::ContainerJob {
    let memory = wrq_core::Memory::from_bytes(admission.memory_mib.saturating_mul(1 << 20));
    let mut capped = declared
        .capped_to(memory)
        .unwrap_or_else(|| declared.clone());
    if admission.tmpfs_mib != 0 {
        capped.resources.memory = memory;
    }
    capped.tools_max_bytes = admission.tools_max_bytes;
    capped
}

pub(crate) fn observe_start_images(
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    images: Option<&wrq_runner::PreparedImages>,
) {
    use wrq_runner::ImageUseSource;
    let Ok(file) = JobFile::parse_saved(&job.job_file) else {
        return;
    };
    if let Some(input) = &job.tla {
        if let Some(expansion) =
            size.and_then(|size| model_expansion(job, &file, input, admission, size).ok())
        {
            runner.observe_attempt_images(
                &job.id,
                &job.attempt_id(),
                &job.source.project,
                &job.tree,
                ImageUseSource::Model(&expansion.compose),
            );
        }
    } else if let Ok(declared) = file.job(&job.name) {
        runner.observe_attempt_images(
            &job.id,
            &job.launch_id(),
            &job.source.project,
            &job.tree,
            ImageUseSource::Compose(declared, images, images.is_none() && !job.is_ci()),
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "sample images before locking, then stage the launch budget under the lock"
)]
pub(super) fn start_local_job(
    forge: &dyn ForgeLifecycle,
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    mut images: Option<wrq_runner::PreparedImages>,
    lock: &std::sync::RwLock<()>,
    deadline: Option<wrq_core::UnixMillis>,
) -> Result<Attempt> {
    observe_start_images(runner, job, admission, size, images.as_ref());
    let _guard = admission_guard(lock)?;
    if let Some(deadline) = deadline {
        let remaining = deadline.saturating_duration_since(super::now_unix());
        let seconds = remaining.as_secs();
        anyhow::ensure!(seconds > 0, "start confirmation window elapsed");
        runner.stage_start_confirmation(&job.attempt_id(), Instant::now(), seconds)?;
    }
    // Resolve a tokenless local preparation before the runner saves any attempt state.
    // The runner checks the exact claim again at the point it persists that state.
    let launch_id = job.launch_id();
    if let Some(images) = images.as_mut().filter(|images| images.claim.is_none()) {
        runner.claim_prepared_images(&launch_id, images)?;
    }
    let result = start_job(forge, runner, job, admission, size, images.as_ref(), None);
    let Some(token) = images
        .and_then(|images| images.claim)
        .filter(|_| result.is_err())
    else {
        return result;
    };
    // A claim already handed to an attempt (Starting) still needs create settlement.
    if let Err(error) =
        runner
            .image_claims()
            .release(&launch_id, &token, wrq_runner::ClaimPhase::Ready)
    {
        eprintln!(
            "wrq: job {}: could not release Ready image claim: {error}",
            job.id
        );
    }
    result
}

pub(crate) fn start_job(
    forge: &dyn ForgeLifecycle,
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    images: Option<&wrq_runner::PreparedImages>,
    mark: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<Attempt> {
    let file = JobFile::parse_saved(&job.job_file)?;
    if let Some(input) = &job.tla {
        let attempt_id = job.attempt_id();
        let size = size.context("model-checking admission missing size")?;
        let mut expansion = model_expansion(job, &file, input, admission, size)?;
        if let Some(timeout) = job.resume.as_ref().and_then(|resume| resume.timeout_secs) {
            expansion.exec.cap_secs = timeout;
            expansion.job.timeout = Duration::from_secs(timeout);
        }
        expansion.exec.prior_running_ms = job.prior_running_ms;
        expansion
            .exec
            .prior_levels
            .clone_from(&job.prior_level_series);
        return Ok(runner.start_tla_from_marked(
            RunRequest {
                id: &attempt_id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &job.cpu_ids,
                tests_pool: admission.tests_pool.as_ref(),
                args: &[],
                project: &job.source.project,
                worktree: &job.source.worktree,
                owner: job.source.owner.as_deref(),
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation
                .as_ref()
                .context("TLA admission missing expectation")?,
            job.checkpoint.as_ref(),
            || mark.map_or(Ok(()), |mark| mark()),
        )?);
    }
    // The ledger held the job at the host's container cap when it was above it: run it within that.
    let declared = file.job(&job.name)?;
    let capped = admitted_container_job(declared, admission);
    let launch_id = job.launch_id();
    let request = RunRequest {
        id: &launch_id,
        tree: &job.tree,
        job: &capped,
        cpu_ids: &job.cpu_ids,
        tests_pool: admission.tests_pool.as_ref(),
        args: &job.args,
        project: &job.source.project,
        worktree: &job.source.worktree,
        owner: job.source.owner.as_deref(),
    };
    if job.is_ci() {
        return forge.start(runner, job, request, admission, images.zip(mark));
    }
    start_container_job(runner, job, request, admission, images, mark)
}

impl ForgeLifecycle for Forgejo {
    fn poller(&self) -> Box<dyn ForgePolling> {
        Box::new(crate::forgejo_ci::NamedPollers::default())
    }

    fn start(
        &self,
        runner: &Runner,
        job: &crate::Job,
        request: RunRequest<'_>,
        admission: &wrq_core::Admission,
        fence: StartFence<'_, '_>,
    ) -> Result<Attempt> {
        struct TempFileGuard(Option<std::path::PathBuf>);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _gone = std::fs::remove_file(path);
                }
            }
        }
        if job.github_ci.is_some() {
            return crate::github_launch::start(runner, job, request, admission, fence);
        }
        if job.gitlab_ci.is_some() {
            return crate::gitlab_launch::start(runner, job, request, admission, fence);
        }
        if job.gitea_ci.is_some() {
            return crate::gitea::launch::start(runner, job, request, admission, fence);
        }
        let mut ci = job.ci.clone().context("missing CI launch request")?;
        let registration = crate::forgejo_ci::resolve_registration(&mut ci, &job.tree)?;
        let _inline_runner_cleanup = TempFileGuard(
            (ci.registration_bytes.is_some()
                && registration.format != crate::forgejo_registration::Format::Connections)
                .then(|| ci.registration_file.clone()),
        );
        let started = (|| -> Result<Attempt> {
            if let Some(pem) = &ci.ca_cert_pem {
                let host_ca = runner.write_ci_ca_cert(&job.id, pem)?;
                ci.set_ca_file_path(&host_ca);
            }
            let network = runner.default_network(&job.id)?;
            // The workflow's containers stay inside the CPUs the one-job's own container runs on.
            let cpuset = match &admission.tests_pool {
                Some(share) => &share.ids,
                None => &job.cpu_ids,
            };
            ci.set_admitted_memory(admission.memory_mib);
            ci.reach.tools_max_bytes = Some(admission.tools_max_bytes);
            let prepared = crate::forgejo_ci::prepare_with_source(
                &ci,
                &registration,
                &[],
                &network,
                (&job.id, runner.instance(), &runner.config().host),
                job.forgejo
                    .as_ref()
                    .map(|source| (source, job.name.as_str())),
                admission.tests_pool.as_ref().map(|share| share.cpus),
            )?;
            let _config_cleanup =
                TempFileGuard(prepared.config_has_token.then(|| ci.config_file.clone()));
            let filter = runner.start_container_api_proxy(&job.id, ci.docker_socket()?, cpuset)?;
            std::fs::write(
                job.tree.join(&request.job.compose),
                ci.compose_with_filter(Some(&filter), Some(&registration)),
            )
            .context("cannot write the filtering socket mount for Forgejo one-job")?;
            Ok(if let Some((images, mark)) = fence {
                runner.start_fenced(request, Some(&prepared.files), images, mark)?
            } else {
                runner.start_forgejo_with_files(request, &prepared.files)?
            })
        })();
        if started.is_err() {
            runner.stop_container_api_proxy(&job.id);
        }
        started
    }

    fn read_outcome(
        &self,
        state: &crate::State,
        job: &crate::Job,
        attempt: Attempt,
    ) -> thread::JoinHandle<Result<Attempt>> {
        if job.github_ci.is_some() {
            return crate::github_launch::read_outcome(job, attempt);
        }
        if job.gitlab_ci.is_some() {
            return crate::gitlab_launch::read_outcome(job, attempt);
        }
        if job.gitea_ci.is_some() {
            return crate::gitea::launch::read_outcome(job, attempt);
        }
        let settings = Self::job_config(state, job).cloned();
        crate::forgejo_conclusion::read_outcome(settings, job, attempt)
    }

    fn cancel_queued(&self, state: &mut crate::State, id: &wrq_core::JobId) {
        // Before one-job claims the handle, only the local reservation can be cancelled.
        state.withdraw(id);
    }

    fn cancel_running(&self, job: &mut crate::Job, now: u64) {
        // Both services deliver a stopping job to the runner's existing cancel path.
        job.phase = wrq_runner::Phase::Stopping;
        job.stopping_ms.get_or_insert(now);
    }
}

fn start_container_job(
    runner: &Runner,
    job: &crate::Job,
    request: RunRequest<'_>,
    admission: &wrq_core::Admission,
    images: Option<&wrq_runner::PreparedImages>,
    mark: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<Attempt> {
    if job.id.starts_with(crate::version_build::PREFIX)
        && job
            .tree
            .file_name()
            .is_some_and(|name| name == job.id.as_str())
    {
        let mut build_job = request.job.clone();
        build_job.resources.cpus = build_job
            .resources
            .cpus
            .min(u32::try_from(admission.cpu_count())?);
        return Ok(runner.start_version_build(
            RunRequest {
                job: &build_job,
                ..request
            },
            job.tree.join(crate::version_build_service::SOURCE),
            images,
            || mark.map_or(Ok(()), |mark| mark()),
        )?);
    }
    if let Some((images, mark)) = images.zip(mark) {
        return Ok(runner.start_fenced(request, None, images, mark)?);
    }
    Ok(match images {
        Some(images) => runner.start_prepared(request, images)?,
        None => runner.start(request)?,
    })
}

pub(crate) fn model_expansion(
    job: &crate::Job,
    file: &JobFile,
    input: &wrq_core::TlaInput,
    admission: &wrq_core::Admission,
    size: &wrq_core::SizeSpec,
) -> Result<wrq_runner::TlaExpansion> {
    if let Some(declaration) = file.quint(&job.name)? {
        Ok(wrq_runner::expand_quint(
            &job.name,
            declaration,
            input,
            admission,
            size,
        )?)
    } else {
        Ok(wrq_runner::expand_tla(
            &job.name,
            file.tla(&job.name)?.context("missing TLA declaration")?,
            input,
            admission,
            size,
        )?)
    }
}

pub(crate) fn observe_running<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Runner,
    id: &str,
    result: Result<Attempt>,
) -> Result<()> {
    if result
        .as_ref()
        .is_ok_and(|attempt| coordinator.rejects_start_observation(id, attempt))
    {
        return Ok(());
    }
    if coordinator
        .state
        .jobs
        .get(id)
        .is_some_and(|job| coordinator.start_proof_due(job, now()))
    {
        return Ok(());
    }
    let result = match result {
        Err(error) => match error.downcast::<RetryPreparedStart>() {
            Ok(retry) => return requeue_prepared_start(coordinator, id, retry.0),
            Err(error) => Err(error),
        },
        result => result,
    };
    let started = Instant::now();
    wrq_runner::log_sample_copy(format_args!("stage=observe job={id} start ms={}", now()));
    let result = match observe(coordinator, runner, id, result) {
        Err(error) if crate::docker_retry::is_docker(&error) => {
            // The absence check failed; keep the reservation and check on the next poll.
            coordinator.observed(id, Err(error), false)
        }
        result => result,
    };
    wrq_runner::log_sample_copy(format_args!(
        "stage=observe job={id} end elapsed_ms={}",
        started.elapsed().as_millis()
    ));
    result
}

pub(super) fn observe<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Runner,
    id: &str,
    mut result: Result<Attempt>,
) -> Result<()> {
    // A missing state file alone does not prove that the labelled containers are gone. Keep
    // the reservation until orphan maintenance removes them or an attempt can be settled.
    let job = coordinator
        .state
        .jobs
        .get(id)
        .context("observation without job")?;
    let attempt_id = job.attempt_id();
    if runner.lent_create_pending(&attempt_id)? {
        if result.is_err() {
            result = runner.recover_attempt(&attempt_id).or(result);
        }
        if runner.settle_lent_create(&attempt_id, result.as_mut().ok())? {
            return coordinator.receive_observation(id, result, true);
        }
        return coordinator.observed(
            id,
            Err(anyhow::anyhow!(
                "CPU reservation held: fenced launch settlement unknown"
            )),
            false,
        );
    }
    let missing_state = result.is_err() && !runner.has_attempt(&attempt_id).unwrap_or(false);
    // Periodic maintenance can settle and expire an attempt between poll rounds. It publishes
    // the final facts before removing the attempt record, just as during startup recovery.
    let result = if missing_state {
        runner.recover_attempt(&attempt_id).or(result)
    } else {
        result
    };
    let safe_to_release =
        missing_state && result.is_err() && runner.resources(&attempt_id)?.is_empty();
    let result = if safe_to_release {
        result.map_err(|error| {
            crate::runner_service::quarantine_reason(runner, &attempt_id)
                .map_or(error, |reason| anyhow::anyhow!(reason))
        })
    } else {
        result
    };
    coordinator.receive_observation(id, result, safe_to_release)
}
