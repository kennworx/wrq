//! Validates model submissions and reuses their saved outcomes.
//! Checks TLA and Quint inputs, checkpoint compatibility and the selected start size.

use super::{
    ensure, Context, Engine, Job, JobFile, Kind, Manager, Outcome, Phase, Read, Result, Size,
    Store, Submission, SubmissionTime, TlaContents, TlaFile, TlaLimits, UnixMillis, STANDARD,
};
use std::time::Duration;

impl<S: Store> Manager<S> {
    // Resubmission can update the cached job's references or replace its current attempt.
    pub(super) fn load_previous_model_job(&mut self, id: &str) -> Result<()> {
        let Some(job) = self.job_by_id(id)? else {
            return Ok(());
        };
        if !self
            .state
            .jobs
            .shared(id)
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, &job))
        {
            self.state
                .jobs
                .insert(id.to_owned(), std::sync::Arc::unwrap_or_clone(job));
        }
        Ok(())
    }

    /// Reuse a live job or a cacheable result, keeping each submitting source's reference.
    pub(super) fn reusable(
        &mut self,
        submission: &Submission,
        kind: Kind,
        time: &SubmissionTime,
        job_file: &str,
        rerun_on_loss: bool,
        unseeded_simulate: bool,
    ) -> Result<Option<(Job, bool)>> {
        if let Some(job) = self.state.jobs.get_mut(&submission.id) {
            if matches!(kind, Kind::Tla | Kind::Quint) {
                let mut changed = false;
                ensure!(job.tla.is_some(), "content id belongs to a container job");
                ensure!(
                    !job.host_lost_cpu_hold,
                    "host lost: waiting for the runner's cleanup proof before resubmission"
                );
                if let Some(reference) = job.references.iter_mut().find(|reference| {
                    reference.source == submission.source && reference.name == submission.name
                }) {
                    changed |= reference.submitted_ms.map(UnixMillis::from_millis)
                        != Some(time.received_at);
                    reference.submitted_ms = Some(time.received_at.as_millis());
                } else {
                    changed = true;
                    job.references.push(crate::JobReference {
                        source: submission.source.clone(),
                        name: submission.name.clone(),
                        submitted_ms: Some(time.received_at.as_millis()),
                    });
                }
                let reusable_ended = !unseeded_simulate
                    && !submission.no_cache
                    && (matches!(job.outcome, Some(Outcome::Passed | Outcome::Unexpected))
                        || matches!(
                            job.outcome,
                            Some(Outcome::Failed(code)) if code != wrq_runner::TLA_PARSE_ERROR_EXIT
                        ));
                if job.phase != Phase::Ended || reusable_ended {
                    if job.phase != Phase::Ended && submission.lease.is_some() {
                        ensure!(
                            job.lease.is_none() || job.lease == submission.lease,
                            "job already has a foreground owner; use wait"
                        );
                        let stored_window = job.lease_window_ms.map(Duration::from_millis);
                        let window = stored_window.max(time.lease_window);
                        let deadline = time.lease_deadline(window);
                        changed |= job.lease != submission.lease
                            || UnixMillis::from_millis(job.lease_until) != deadline
                            || stored_window != window;
                        job.lease.clone_from(&submission.lease);
                        if stored_window != window {
                            job.lease_window_ms = submission.lease_window_ms;
                        }
                        job.lease_until = deadline.as_millis();
                    }
                    return Ok(Some((job.clone(), changed)));
                }
            } else {
                ensure!(
                    job.lease == submission.lease
                        && job.source == submission.source
                        && job.job_file == job_file
                        && job.rerun_on_loss == rerun_on_loss
                        && job.name == submission.name
                        && job.args == submission.args,
                    "submission id already exists with different inputs"
                );
                return Ok(Some((job.clone(), false)));
            }
        }
        Ok(None)
    }

    pub(super) fn check_tla(
        &self,
        submission: &Submission,
        file: &JobFile,
    ) -> Result<(Size, wrq_core::Expectation, crate::history::RunTrack)> {
        let policy = &self.state.ledger.config().tla;
        ensure!(
            !policy.refuse_run || submission.lease.is_none(),
            "TLA jobs must use submit and wait"
        );
        ensure!(
            submission.args.is_empty(),
            "TLA jobs do not accept command arguments after --"
        );
        let input = submission
            .tla
            .as_ref()
            .context("TLA submission requires its configuration and engine identity")?;
        let job = file
            .tla(&submission.name)?
            .context("missing TLA declaration")?;
        let cfg = job
            .cfgs
            .iter()
            .find(|cfg| cfg.name() == input.configuration)
            .context("configuration is not declared in the job file")?;
        let resolved = cfg.resolved_settings(job);
        ensure!(
            policy.identity(resolved.engine).as_deref() == Some(input.identity.as_str()),
            "engine identity differs from the host; refresh capabilities and resubmit"
        );
        let contents = contents(
            &submission.archive,
            self.limits,
            TlaLimits {
                bytes: policy.max_bytes,
                entries: policy.max_entries,
            },
        )?;
        let spec_path = format!("model/{}.tla", job.spec);
        ensure!(
            contents.files().iter().any(|f| f.path == spec_path),
            "spec module is missing from the package"
        );
        let declared_extra: std::collections::BTreeSet<String> = resolved
            .extra_files
            .iter()
            .map(|rel| format!("model/{}", rel.to_string_lossy()))
            .collect();
        for expected_extra in &declared_extra {
            ensure!(
                contents.files().iter().any(|f| &f.path == expected_extra),
                "declared extra_file is missing from the package: {expected_extra}"
            );
        }
        for file in contents.files() {
            let valid = file.path == "model/job.cfg"
                || declared_extra.contains(&file.path)
                || (std::path::Path::new(&file.path)
                    .extension()
                    .is_some_and(|ext| ext == "tla")
                    && (file
                        .path
                        .strip_prefix("model/")
                        .is_some_and(|p| !p.contains('/'))
                        || (0..job.extends.len()).any(|i| {
                            file.path
                                .strip_prefix(&format!("lib/{i}/"))
                                .is_some_and(|p| !p.contains('/'))
                        })));
            ensure!(valid, "unexpected TLA package path {}", file.path);
        }
        let configuration = contents
            .files()
            .iter()
            .find(|f| f.path == "model/job.cfg")
            .context("package has no configuration")?;
        let expectation = wrq_core::tla_expectation(std::str::from_utf8(&configuration.bytes)?);
        let identity_options = resolved.identity_options(&job.tlc_opts);
        let expected_id = wrq_core::tla_id(&wrq_core::tla_manifest(
            &job.spec,
            &contents,
            &identity_options,
            &input.identity,
        ));
        ensure!(
            expected_id == submission.id,
            "content id does not match TLA inputs"
        );
        Ok((
            match input.size.or(resolved.size) {
                Some(size) => size,
                None => self.start_size(submission)?,
            },
            expectation,
            crate::history::RunTrack::of_package(&contents, &identity_options),
        ))
    }

    pub(super) fn check_quint(
        &self,
        submission: &Submission,
        file: &JobFile,
    ) -> Result<(Size, wrq_core::Expectation, crate::history::RunTrack)> {
        let policy = &self.state.ledger.config().tla;
        ensure!(
            !policy.refuse_run || submission.lease.is_none(),
            "Quint jobs must use submit and wait"
        );
        ensure!(
            submission.args.is_empty(),
            "Quint jobs do not accept command arguments after --"
        );
        let input = submission
            .tla
            .as_ref()
            .context("Quint submission requires its model and engine identity")?;
        let job = file
            .quint(&submission.name)?
            .context("missing Quint declaration")?;
        let model = &input.configuration;
        ensure!(
            wrq_core::is_safe_model_path(model)
                && std::path::Path::new(model).ends_with(&job.model),
            "invalid Quint model path"
        );
        let identity = policy
            .quint_identity(job.engine)
            .context("host has no engine identity configured")?;
        ensure!(
            input.identity == identity,
            "engine identity differs from the host; refresh capabilities and resubmit"
        );
        let contents = contents(
            &submission.archive,
            self.limits,
            TlaLimits {
                bytes: policy.max_bytes,
                entries: policy.max_entries,
            },
        )?;
        ensure!(
            contents
                .files()
                .iter()
                .any(|f| f.path == format!("model/{model}")),
            "Quint model is missing from the package"
        );
        for entry in contents.files() {
            ensure!(
                entry.path.starts_with("model/")
                    && std::path::Path::new(&entry.path)
                        .extension()
                        .is_some_and(|ext| ext == "qnt"),
                "unexpected Quint package path {}",
                entry.path
            );
        }
        let id = wrq_core::tla_id(&wrq_core::tla_manifest(
            &job.module,
            &contents,
            &job.identity_options(model),
            &identity,
        ));
        ensure!(
            id == submission.id,
            "content id does not match Quint inputs"
        );
        Ok((
            match input.size.or(job.size) {
                Some(size) => size,
                None => self.start_size(submission)?,
            },
            job.checker_expectation(),
            crate::history::RunTrack::of_package(&contents, &job.identity_options(model)),
        ))
    }

    /// The size an undeclared TLA or Quint job starts at: what the running time of the last
    /// complete run of its key in the history needs (see `HostConfig::start_size`). The history
    /// holds a resumed run once, with its whole running time.
    pub(crate) fn start_size(&self, submission: &Submission) -> Result<Size> {
        let input = submission
            .tla
            .as_ref()
            .context("a start size needs the TLA input")?;
        let key = crate::RunKey {
            project: submission.source.project.clone(),
            job: submission.name.clone(),
            configuration: input.configuration.clone(),
        };
        let last = self
            .store
            .runs(&key)?
            .into_iter()
            .filter(|run| run.complete)
            .max_by_key(|run| UnixMillis::from_millis(run.ended_ms))
            .map(|run| run.running_ms);
        Ok(self.state.ledger.config().start_size(last))
    }
}

pub(crate) fn contents(
    encoded: &str,
    archive_limits: crate::ArchiveLimits,
    limits: TlaLimits,
) -> Result<TlaContents> {
    ensure!(
        encoded.len() as u64 <= archive_limits.compressed.saturating_mul(4).div_ceil(3) + 4,
        "archive exceeds compressed size cap"
    );
    let bytes = STANDARD.decode(encoded)?;
    ensure!(
        bytes.len() as u64 <= archive_limits.compressed,
        "archive exceeds compressed size cap"
    );
    let mut stream = crate::archive::expanded(&bytes, archive_limits);
    let mut files = Vec::new();
    let read = (|| -> Result<()> {
        for entry in tar::Archive::new(&mut stream).entries()? {
            let mut entry = entry?;
            ensure!(
                entry.header().entry_type().is_file(),
                "TLA inputs must be regular files"
            );
            let path = entry
                .path()?
                .to_str()
                .context("TLA path is not UTF-8")?
                .to_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            files.push(TlaFile { path, bytes });
        }
        Ok(())
    })();
    crate::archive::drain(&mut stream)?;
    read?;
    Ok(TlaContents::new(files, limits)?)
}
