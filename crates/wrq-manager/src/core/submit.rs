//! Validate submissions and reuse only completed TLA checking results.
//! Submission timing uses the caller's clock and is converted back at numeric boundaries.
use crate::{Job, Manager, Store, Submission};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::Read;
use std::time::Duration;
use wrq_core::{
    JobFile, JobId, JobKind, JobRequest, Kind, Size, TlaContents, TlaFile, TlaLimits, UnixMillis,
};
use wrq_runner::{Outcome, Phase};

mod model_checks;
#[cfg(test)]
pub(crate) use model_checks::contents;

const MAX_CLIENT_LEASE_WINDOW: Duration = Duration::from_hours(1);

struct SubmissionTime {
    received_at: UnixMillis,
    grace: Duration,
    lease_window: Option<Duration>,
}

impl SubmissionTime {
    fn lease_deadline(&self, window: Option<Duration>) -> UnixMillis {
        self.received_at
            .saturating_add(self.grace.max(window.unwrap_or_default()))
    }
}

fn parse_declaration<'a>(
    submission: &'a Submission,
    intake: &Intake<'_>,
) -> Result<(JobFile, Kind, std::borrow::Cow<'a, str>, bool)> {
    let file = JobFile::parse(&submission.job_file)?;
    let kind = file.kind(&submission.name)?;
    validate_source_expectation(submission, kind, intake)?;
    let rerun_on_loss = submission.rerun_on_loss || file.rerun_on_loss(&submission.name)?;
    let job_file = JobFile::legacy_text(&submission.job_file)?;
    Ok((file, kind, job_file, rerun_on_loss))
}

fn validate_lease_window(submission: &Submission) -> Result<Option<Duration>> {
    let window = submission.lease_window_ms.map(Duration::from_millis);
    if let Some(window) = window {
        ensure!(
            submission.lease.is_some(),
            "a lease window requires a foreground lease"
        );
        ensure!(
            window <= MAX_CLIENT_LEASE_WINDOW,
            "client lease window longer than {} seconds",
            MAX_CLIENT_LEASE_WINDOW.as_secs()
        );
    }
    Ok(window)
}

fn validate_source_expectation(
    submission: &Submission,
    kind: Kind,
    intake: &Intake<'_>,
) -> Result<()> {
    if submission.expect_source_sha256.is_some() {
        ensure!(
            kind == Kind::Container && matches!(intake, Intake::Upload),
            "expected source SHA-256 applies only to uploaded container jobs"
        );
    }
    Ok(())
}

pub(crate) enum Intake<'a> {
    Upload,
    Local(std::path::PathBuf, &'a wrq_core::BuildQuota),
    Replacement(std::path::PathBuf),
}

impl<S: Store> Manager<S> {
    #[cfg(test)]
    pub(crate) fn submit(&mut self, submission: &Submission, now: u64) -> Result<Job> {
        self.submit_changed(submission, now).map(|(job, _)| job)
    }

    pub(crate) fn submit_changed(
        &mut self,
        submission: &Submission,
        now: u64,
    ) -> Result<(Job, bool)> {
        crate::manager::valid_id(&submission.id)?;
        ensure!(
            !submission.id.starts_with(crate::version_build::PREFIX),
            "reserved runner version job id"
        );
        self.submit_input(submission, now, Intake::Upload)
    }

    pub(crate) fn submit_input(
        &mut self,
        submission: &Submission,
        now: u64,
        intake: Intake<'_>,
    ) -> Result<(Job, bool)> {
        self.submit_input_at(submission, UnixMillis::from_millis(now), intake)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "submission validation and the durable job record form one atomic decision"
    )]
    fn submit_input_at(
        &mut self,
        submission: &Submission,
        received_at: UnixMillis,
        intake: Intake<'_>,
    ) -> Result<(Job, bool)> {
        if submission.critical {
            self.check_critical_allowed(submission)?;
        }
        let time = SubmissionTime {
            received_at,
            grace: self.lease_grace,
            lease_window: validate_lease_window(submission)?,
        };
        let (file, kind, job_file, rerun_on_loss) = parse_declaration(submission, &intake)?;
        let mut run = crate::history::RunTrack::default();
        let (mut request, expectation) = if kind == Kind::Tla {
            let (size, expectation, package) = self.check_tla(submission, &file)?;
            run = package;
            let declaration = file
                .tla(&submission.name)?
                .context("missing TLA declaration")?;
            (
                JobRequest {
                    id: JobId::new(&submission.id),
                    kind: JobKind::Tla,
                    priority: priority(declaration.priority)?,
                    cpus: None,
                    memory_mib: None,
                    size: Some(size),
                },
                Some(expectation),
            )
        } else if kind == Kind::Quint {
            let (size, expectation, package) = self.check_quint(submission, &file)?;
            run = package;
            let declaration = file
                .quint(&submission.name)?
                .context("missing Quint declaration")?;
            (
                JobRequest {
                    id: JobId::new(&submission.id),
                    kind: JobKind::Quint,
                    priority: priority(declaration.priority)?,
                    cpus: None,
                    memory_mib: None,
                    size: Some(size),
                },
                Some(expectation),
            )
        } else {
            ensure!(
                submission.tla.is_none(),
                "container submission cannot carry TLA inputs"
            );
            let declaration = file.job(&submission.name)?;
            let total = declaration.resources;
            (
                JobRequest {
                    id: JobId::new(&submission.id),
                    kind: JobKind::Container,
                    priority: priority(declaration.priority)?,
                    cpus: Some(total.cpus),
                    memory_mib: Some(total.memory.bytes().div_ceil(1 << 20)),
                    size: None,
                },
                None,
            )
        };
        let unseeded_simulate = kind == Kind::Tla
            && submission.tla.as_ref().is_some_and(|input| {
                file.tla(&submission.name)
                    .ok()
                    .flatten()
                    .and_then(|tla| {
                        tla.cfgs
                            .iter()
                            .find(|cfg| cfg.name() == input.configuration)
                            .map(|cfg| cfg.resolved_settings(tla))
                    })
                    .is_some_and(|settings| settings.simulate.is_some_and(|sim| sim.seed.is_none()))
            });
        let replacing = matches!(intake, Intake::Replacement(_));
        if let Some(result) = self.restore_or_reuse(
            submission,
            kind,
            &time,
            replacing,
            &job_file,
            rerun_on_loss,
            unseeded_simulate,
        )? {
            return Ok(result);
        }
        let trusted = matches!(intake, Intake::Local(..));
        let (tree, archive_sha256, source_tree_sha256) =
            self.intake_tree(submission, kind, &mut request, intake)?;
        let (privileged_services, tmpfs_mib, log_reserve_mib) = compose_intake(
            &file,
            &submission.name,
            &tree,
            kind == Kind::Container && !trusted,
            self.state.pool.is_some() || self.state.ledger.config().allow_privileged,
        )?;
        self.reserve_local_intake(kind)?;
        let priority = request.priority;
        let size = request.size;
        let attempt_number = self
            .state
            .jobs
            .get(&submission.id)
            .map_or(Ok(0), |previous| {
                previous
                    .attempt_number
                    .checked_add(1)
                    .context("attempt number exhausted")
            })?;
        let (platforms, pinned) = self.enqueue(
            submission,
            &file,
            kind,
            request,
            (!privileged_services.is_empty(), tmpfs_mib, log_reserve_mib),
        )?;
        let job = Job {
            admitted: None,
            admitted_ms: None,
            lent_move: None,
            lent_placement: None,
            lent_growth_pending: None,
            lent_launch_cpus: None,
            direct_lent_launch_cpus: None,
            lent_placement_unknown: false,
            pool_placement_stale: Default::default(),
            run,
            prior_level_series: Vec::new(),
            prior_running_ms: 0,
            meter: crate::meter::Meter::default(),
            checkpoint: None,
            checkpoint_bytes: None,
            resume: None,
            attempts: self
                .state
                .jobs
                .get(&submission.id)
                .map_or_else(Vec::new, |job| job.attempts.clone()),
            attempt_lines: None,
            attempt_number,
            platforms,
            host: pinned,
            id: submission.id.clone(),
            source: submission.source.clone(),
            forgejo: None,
            forgejo_log_checked: false,
            forgejo_poll_withdrawn: false,
            forgejo_job_named: false,
            ci_freeze_ready: false,
            forgejo_trigger_pending: false,
            main_service: None,
            name: submission.name.clone(),
            privileged_services,
            job_file: job_file.into_owned(),
            rerun_on_loss,
            critical: submission.critical,
            args: submission.args.clone(),
            tree,
            archive_sha256,
            source_tree_sha256,
            phase: Phase::Queued,
            outcome: None,
            written_bytes: None,
            log_bytes: None,
            submitted_ms: received_at.as_millis(),
            cpu_ids: vec![],
            attempt: None,
            fault: None,
            manager_note: None,
            start_not_confirmed_secs: None,
            start_confirmation_instance: None,
            start_reconciled: false,
            image_build_warning: None,
            priority,
            held: None,
            frozen: false,
            ci_freeze_cap_reached: false,
            pause_requested: false,
            stopping_ms: None,
            ended_ms: None,
            size,
            ci: None,
            github_ci: None,
            gitlab_ci: None,
            gitea_ci: None,
            progress: None,
            waiting: None,
            waiting_truncated: false,
            checkpoint_workers: None,
            original_selection: None,
            next_steps: None,
            cleaning_up: false,
            tla: submission.tla.clone(),
            expectation,
            references: if matches!(kind, Kind::Tla | Kind::Quint) {
                self.state.jobs.get(&submission.id).map_or_else(
                    || {
                        vec![crate::JobReference {
                            source: submission.source.clone(),
                            name: submission.name.clone(),
                            submitted_ms: Some(received_at.as_millis()),
                        }]
                    },
                    |job| job.references.clone(),
                )
            } else {
                vec![]
            },
            contact: wrq_core::JobContact::Running,
            grace_left_secs: None,
            host_lost_cpu_hold: false,
            model_dispatch_instance: None,
            prepared_start_retries: None,
            placement_preparation: None,
            placement_successor: false,
            placement_lease: None,
            host_state: None,
            lease: submission.lease.clone(),
            lease_until: time.lease_deadline(time.lease_window).as_millis(),
            lease_window_ms: submission.lease_window_ms,
            lease_expired: false,
        };
        if replacing {
            // The new attempt has a ledger entry. Retire the pause before publishing it at the
            // same id. The targeted decision saves both changes together or rolls them back.
            self.cancel(&job.id, received_at.as_millis())?;
        }
        self.state.jobs.insert(job.id.clone(), job.clone());
        self.last_sample_refresh_ms = None;
        Ok((job, true))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal submit reuse helper carrying parsed submission flags"
    )]
    fn restore_or_reuse(
        &mut self,
        submission: &Submission,
        kind: Kind,
        time: &SubmissionTime,
        replacing: bool,
        job_file: &str,
        rerun_on_loss: bool,
        unseeded_simulate: bool,
    ) -> Result<Option<(Job, bool)>> {
        if matches!(kind, Kind::Tla | Kind::Quint) {
            self.load_previous_model_job(&submission.id)?;
        }
        if replacing {
            return Ok(None);
        }
        self.reusable(
            submission,
            kind,
            time,
            job_file,
            rerun_on_loss,
            unseeded_simulate,
        )
    }

    fn intake_tree(
        &self,
        submission: &Submission,
        kind: Kind,
        request: &mut JobRequest,
        intake: Intake<'_>,
    ) -> Result<(std::path::PathBuf, Option<String>, Option<String>)> {
        match intake {
            Intake::Local(tree, quota) => {
                request.cpus = request.cpus.map(|cpus| cpus.min(quota.cpus));
                request.memory_mib = request.memory_mib.map(|mem| mem.min(quota.memory_mib));
                Ok((tree, None, None))
            }
            Intake::Upload => {
                let stored = crate::store_archive_with_receipt(
                    &self.root,
                    &submission.archive,
                    self.limits,
                    submission.expect_source_sha256.as_deref(),
                )?;
                let (archive_sha256, source_tree_sha256) = if kind == Kind::Container {
                    (Some(stored.archive_sha256), Some(stored.source_tree_sha256))
                } else {
                    (None, None)
                };
                Ok((stored.tree, archive_sha256, source_tree_sha256))
            }
            Intake::Replacement(tree) => Ok((tree, None, None)),
        }
    }

    fn reserve_local_intake(&mut self, kind: Kind) -> Result<()> {
        if kind == Kind::Container && self.state.pool.is_none() {
            crate::image_fence::intake(self, true)?;
        }
        Ok(())
    }

    fn enqueue(
        &mut self,
        submission: &Submission,
        file: &JobFile,
        kind: Kind,
        request: JobRequest,
        (requires_privileged, tmpfs_mib, log_reserve_mib): (bool, u64, u64),
    ) -> Result<(Option<Vec<String>>, Option<String>)> {
        let declaration = if kind == Kind::Container {
            Some(file.job(&submission.name)?)
        } else {
            None
        };
        let platforms = declaration.and_then(|job| job.platforms.clone());
        let pinned = if matches!(kind, Kind::Tla | Kind::Quint) {
            self.state
                .jobs
                .get(&submission.id)
                .and_then(|job| job.host.clone())
        } else {
            None
        };
        if let Some(pool) = &mut self.state.pool {
            let volumes = declaration
                .map(|job| {
                    job.volumes
                        .iter()
                        .map(|key| crate::pool_config::volume_id(&submission.source, key))
                        .collect()
                })
                .unwrap_or_default();
            let mut job = wrq_core::PoolJob {
                name: Some(submission.name.clone()),
                source: Some(submission.source.for_pool(None)),
                request,
                platforms: platforms.clone(),
                volumes,
                pinned: pinned.clone(),
                requires_privileged,
                tmpfs_mib,
                log_reserve_mib,
                ci: false,
            };
            if kind == Kind::Container {
                // Container ids are never reused for new attempts.
                self.pool_fence.require(pool, &mut job, &submission.id)?;
            }
            let id = job.request.id.clone();
            pool.submit(job)?;
            if submission.critical {
                pool.mark_critical(&id);
            }
        } else {
            let id = request.id.clone();
            self.state.ledger.submit_with_log_reserve(
                request,
                &submission.name,
                tmpfs_mib,
                log_reserve_mib,
            )?;
            if submission.critical {
                self.state.ledger.mark_critical(&id);
            }
        }
        Ok((platforms, pinned))
    }

    fn check_critical_allowed(&self, submission: &Submission) -> Result<()> {
        let project = submission.source.project.as_str();
        let owner = submission.source.owner.as_deref();
        let repo = submission.source.repository.as_deref();
        let allowed = self
            .state
            .ledger
            .config()
            .critical
            .allows(project, owner, repo)
            || self.state.pool.as_ref().is_some_and(|pool| {
                pool.hosts
                    .values()
                    .any(|host| host.ledger.config().critical.allows(project, owner, repo))
            });
        ensure!(
            allowed,
            "critical jobs are not permitted for project {project:?} (owner {owner:?}, repository {repo:?})"
        );
        Ok(())
    }
}

/// Check privilege and size tmpfs before admission; Compose reads stay inside the uploaded tree.
fn compose_intake(
    file: &JobFile,
    name: &str,
    tree: &std::path::Path,
    inspect: bool,
    allowed: bool,
) -> Result<(Vec<String>, u64, u64)> {
    if !inspect {
        // Built-in model and runner build projects each have one Compose service.
        return Ok((vec![], 0, wrq_core::ENGINE_LOG_CAP_MIB));
    }
    let job = file.job(name)?;
    wrq_runner::BuildInputs::declared(tree, job)?;
    let compose = saved_compose(tree, &job.compose)?;
    let services = compose.privileged_services(&job.service)?;
    for service in &services {
        let missing = match (job.privileged_services.contains(service), allowed) {
            (true, true) => continue,
            (false, true) => "job-file declaration",
            (true, false) => "host switch",
            (false, false) => "job-file declaration and host switch",
        };
        anyhow::bail!("service `{service}` is privileged: missing {missing}; requires `privileged = true` for this service and host `allow_privileged = true`");
    }
    let tmpfs_mib = compose.tmpfs_bytes(&job.service)?.div_ceil(1 << 20);
    let log_reserve_mib =
        compose.started_by(&job.service)?.len() as u64 * wrq_core::ENGINE_LOG_CAP_MIB;
    Ok((services.into_iter().collect(), tmpfs_mib, log_reserve_mib))
}

pub(crate) fn saved_compose(
    tree: &std::path::Path,
    path: &std::path::Path,
) -> Result<wrq_core::Compose> {
    let root = std::fs::canonicalize(tree)?;
    Ok(wrq_core::Compose::load(&root, path, &|path| {
        if !path.starts_with(&root) {
            return Err(std::io::Error::other(
                "Compose file is outside the job tree",
            ));
        }
        std::fs::read_to_string(path)
    })?)
}

fn priority(value: Option<u32>) -> Result<Option<i32>> {
    value
        .map(i32::try_from)
        .transpose()
        .context("priority exceeds i32")
}
