//! Explicit recovery decisions; checkpoint bytes and validation stay on the owning host.
use crate::{
    controls::{refuse, require},
    Coordinator, Job, Request, Store,
};
use anyhow::{ensure, Context, Result};
use wrq_core::{Engine, HostConfig, JobFile, JobId, JobKind, JobRequest, Kind, Size};
use wrq_runner::{Outcome, Phase};

impl<S: Store> Coordinator<S> {
    pub(crate) fn resume_tla(&mut self, request: &Request, now: u64) -> Result<Job> {
        let id = request.id.as_ref().context("resume requires a job id")?;
        let job = self.state.jobs.get(id).context("unknown job id")?;
        require(job.tla.is_some(), "resume requires a TLA job")?;
        require(
            job.phase == Phase::Paused || job.outcome == Some(Outcome::Oom),
            "only a paused or OOM TLA job can resume",
        )?;
        let Some(checkpoint) = job.checkpoint.clone() else {
            return refuse("job has no kept checkpoint; submit it again with a larger size");
        };
        self.check_checkpoint(id, &checkpoint)?;
        let job = self.state.jobs.get(id).context("unknown job id")?;
        let mut overrides = job.resume.clone().unwrap_or_default();
        let requested = request.resume.clone().unwrap_or_default();
        let prior_level_series = job
            .attempt
            .as_ref()
            .map(|attempt| &attempt.level_series)
            .filter(|series| !series.is_empty())
            .unwrap_or(&job.prior_level_series)
            .clone();
        let prior_running_ms = job
            .prior_running_ms
            .saturating_add(
                job.attempt
                    .as_ref()
                    .and_then(|attempt| attempt.facts.as_ref())
                    .map_or(0, |facts| facts.elapsed_ms),
            )
            .max(
                prior_level_series
                    .last()
                    .map_or(0, |sample| sample.running_ms),
            );
        if let Some(timeout) = requested.timeout_secs {
            require(
                timeout.saturating_mul(1000) > prior_running_ms,
                format!(
                    "job has already run {}s; give it a --timeout above that",
                    prior_running_ms / 1000
                ),
            )?;
        }
        let config = self.host_config(job)?;
        if let (Some(cpus), Some(size)) = (job.tlc_checkpoint_cpus()?, requested.size) {
            check_tlc_size(config, cpus, size)?;
        }
        overrides.size = requested.size.or(overrides.size).or(job.size);
        overrides.timeout_secs = requested.timeout_secs.or(overrides.timeout_secs);
        overrides.memory_mib = requested.memory_mib.or(overrides.memory_mib);
        require(
            overrides.timeout_secs != Some(0),
            "timeout must be above zero",
        )?;
        let number = job
            .attempt_number
            .checked_add(1)
            .context("attempt number exhausted")?;
        let admission = resume_request(job, &overrides)?;
        if let Some(pool) = &mut self.state.pool {
            pool.submit_first(wrq_core::PoolJob {
                name: Some(job.name.clone()),
                source: Some(job.source.for_pool(None)),
                request: admission,
                platforms: None,
                volumes: std::collections::BTreeSet::new(),
                pinned: Some(job.host.clone().context("resume job has no host")?),
                requires_privileged: false,
                tmpfs_mib: 0,
                log_reserve_mib: wrq_core::ENGINE_LOG_CAP_MIB,
                ci: false,
            })?;
        } else {
            self.state
                .ledger
                .submit_first_named(admission, Some(&job.name))?;
        }
        let job = self.state.jobs.get_mut(id).expect("validated job");
        job.track_resume(now);
        job.prior_level_series = prior_level_series;
        job.attempt_number = number;
        job.attempt_lines = None;
        job.prior_running_ms = prior_running_ms;
        job.size = overrides.size;
        job.resume = Some(overrides);
        job.phase = Phase::Queued;
        job.outcome = None;
        job.ended_ms = None;
        job.attempt = None;
        job.cpu_ids.clear();
        job.admitted = None;
        job.admitted_ms = None;
        job.fault = None;
        job.cleaning_up = false;
        job.lease_expired = false;
        job.lease = None;
        job.lease_window_ms = None;
        Ok(job.clone())
    }

    /// The config of the host that keeps the job's checkpoint.
    fn host_config(&self, job: &Job) -> Result<&HostConfig> {
        let Some(pool) = &self.state.pool else {
            return Ok(self.state.ledger.config());
        };
        let name = job.host.as_ref().context("resume job has no host")?;
        Ok(pool
            .hosts
            .get(name)
            .context("resume host is absent from pool")?
            .ledger
            .config())
    }

    fn check_checkpoint(&mut self, id: &str, checkpoint: &wrq_runner::Checkpoint) -> Result<()> {
        crate::coordinator::valid_id(&checkpoint.attempt)?;
        if let Some(pool) = &self.state.pool {
            let name = self
                .state
                .jobs
                .get(id)
                .and_then(|job| job.host.clone())
                .context("resume job has no host")?;
            let host = pool
                .hosts
                .get(&name)
                .context("resume host is absent from pool")?;
            let client = self.runners.get(&name).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(host))
            });
            let result = client.call(&crate::runner_transport::RunnerRequest::new(
                "runner-checkpoint",
                &checkpoint.attempt,
            ));
            if crate::pool_contact::replied(&name, &result) {
                self.answered.push((name.clone(), crate::service::now()));
            }
            ensure!(
                result?.host.as_ref() == Some(&name),
                "runner host does not match checkpoint owner"
            );
        } else {
            require(
                self.root
                    .join("attempts/checkpoints")
                    .join(&checkpoint.attempt)
                    .is_dir(),
                "kept checkpoint is missing on its host",
            )?;
        }
        Ok(())
    }
}

pub(crate) fn resume_request(job: &Job, overrides: &crate::Resume) -> Result<JobRequest> {
    let kind = match JobFile::parse_saved(&job.job_file)?.kind(&job.name)? {
        Kind::Tla => JobKind::Tla,
        Kind::Quint => JobKind::Quint,
        Kind::Container => anyhow::bail!("resume requires a model job"),
    };
    Ok(JobRequest {
        id: JobId::new(&job.id),
        kind,
        priority: job.priority,
        cpus: job.tlc_checkpoint_cpus()?,
        memory_mib: overrides.memory_mib,
        size: overrides.size,
    })
}

impl Job {
    /// The CPUs a TLC checkpoint fixes: TLC recovers only with the threads that wrote it, refusing
    /// more and miscounting with fewer. None for tlx, which takes the size's, or with no
    /// checkpoint.
    pub(crate) fn tlc_checkpoint_cpus(&self) -> Result<Option<u32>> {
        let Some(checkpoint) = &self.checkpoint else {
            return Ok(None);
        };
        let file = JobFile::parse_saved(&self.job_file)?;
        let engine = if let Some(quint) = file.quint(&self.name)? {
            quint.engine
        } else {
            let tla = file.tla(&self.name)?.context("missing TLA declaration")?;
            let input = self.tla.as_ref().context("TLA job without input")?;
            let cfg = tla
                .cfgs
                .iter()
                .find(|cfg| cfg.name() == input.configuration)
                .context("configuration is not declared in the job file")?;
            cfg.settings(tla).1
        };
        Ok((engine == Engine::Tlc).then_some(checkpoint.recovery.cpus))
    }

    /// The threads the engine runs on `cpus`, the same rule the supervisor's `-workers` follows.
    pub(crate) fn workers(&self, cpus: u32) -> Result<crate::Workers> {
        Ok(crate::Workers {
            workers: self.tlc_checkpoint_cpus()?.unwrap_or(cpus),
            cpus,
        })
    }
}

/// Refuse a size whose CPU count differs from the TLC checkpoint's, naming the one that fits.
fn check_tlc_size(config: &HostConfig, cpus: u32, size: Size) -> Result<()> {
    if config.size(size).cpus == cpus {
        return Ok(());
    }
    let fitting = Size::ALL
        .into_iter()
        .find(|size| config.size(*size).cpus == cpus)
        .map_or_else(
            || "without --size".into(),
            |size| format!("with --size {}", size.name()),
        );
    refuse(format!(
        "this TLC checkpoint can only continue with {cpus} workers; resume {fitting}, \
         and --timeout for a longer cap or --memory for more memory"
    ))
}
