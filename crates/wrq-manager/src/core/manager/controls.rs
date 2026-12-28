//! Authorizes job and queue controls and expires foreground jobs.
//! Checks credentials and worktree ownership before changing queue or job state.

use super::{
    ensure, in_scope, Context, Job, JobId, Manager, Outcome, Phase, Request, Response, Result,
    Store,
};

impl<S: Store> Manager<S> {
    pub(super) fn manager_authorized(&self, request: &Request) -> bool {
        use sha2::{Digest as _, Sha256};
        use subtle::ConstantTimeEq as _;
        request.manager_credential.as_ref().is_some_and(|given| {
            self.state
                .ledger
                .config()
                .manager_credential_file
                .as_deref()
                .and_then(crate::model::ManagerCredential::read)
                .is_some_and(|expected| {
                    bool::from(
                        Sha256::digest(given.0.as_bytes())
                            .ct_eq(&Sha256::digest(expected.0.as_bytes())),
                    )
                })
        })
    }

    pub(super) fn manager_control(&mut self, request: &Request, now: u64) -> Result<Response> {
        let before = self.state.clone();
        let result = self
            .apply_manager_control(request, now)
            .and_then(|(jobs, note)| {
                if jobs.iter().any(|(_, changed)| *changed) {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                for (job, _) in jobs.iter().filter(|(_, changed)| *changed) {
                    eprintln!("audit job={:?}: {note}", job.id);
                    if request.verb.starts_with("cancel") {
                        if let Some(lease) = self
                            .state
                            .jobs
                            .get(&job.id)
                            .and_then(|job| job.lease.as_ref())
                        {
                            self.lease_deadlines.remove(&job.id, lease);
                        }
                    }
                }
                if request.verb.starts_with("cancel") {
                    self.drop_ended_inputs();
                }
                Ok(Response {
                    version: request.version,
                    jobs: jobs.into_iter().map(|(job, _)| job).collect(),
                    ..Response::default()
                })
            });
        self.end_request(before, result.is_err());
        result
    }

    pub(super) fn apply_manager_control(
        &mut self,
        request: &Request,
        now: u64,
    ) -> Result<(Vec<(Job, bool)>, &'static str)> {
        let (note, model_changed) = match request.verb.as_str() {
            "pause" => {
                let pending = request
                    .id
                    .as_ref()
                    .and_then(|id| self.state.jobs.get(id))
                    .is_some_and(|job| job.pause_requested);
                self.control(request)?;
                ("paused by the Manager", !pending)
            }
            "resume" => {
                self.resume_tla(request, now)?;
                ("resumed by the Manager", true)
            }
            _ => ("cancelled by the Manager", false),
        };
        let ids = if request.verb == "cancel-all" {
            ensure!(
                request.id.is_none()
                    && matches!((&request.worktree, &request.cancel_project), (Some(scope), None) | (None, Some(scope)) if !scope.is_empty()),
                "cancel --all requires exactly one worktree or project scope"
            );
            self.state
                .jobs
                .values()
                .filter(|job| {
                    !matches!(job.phase, Phase::Ended | Phase::Stopping)
                        && in_scope(job, request)
                        && request.cancel_project.as_ref().is_none_or(|project| {
                            job.forgejo.as_ref().map_or_else(
                                || {
                                    project == &job.source.project
                                        || job
                                            .references
                                            .iter()
                                            .any(|reference| project == &reference.source.project)
                                },
                                |source| project == &source.project,
                            )
                        })
                })
                .map(|job| job.id.clone())
                .collect()
        } else {
            vec![request
                .id
                .clone()
                .or_else(|| {
                    request
                        .worktree
                        .as_ref()
                        .and_then(|_| self.latest_id(request))
                })
                .context("no job in this scope")?]
        };
        let mut jobs = Vec::new();
        for id in ids {
            let changed = if request.verb.starts_with("cancel") {
                self.cancel(&id, now)?
            } else {
                model_changed
            };
            let job = self.state.jobs.get_mut(&id).context("unknown job id")?;
            if changed {
                job.manager_note = Some(note.into());
            }
            jobs.push((job.public(), changed));
        }
        Ok((jobs, note))
    }

    pub(super) fn check_control_ownership(&self, request: &Request) -> Result<()> {
        if request.verb == "submit" {
            if let Some(submission) = request.submission.as_ref().filter(|s| s.lease.is_some()) {
                if let Some(job) = self
                    .state
                    .jobs
                    .get(&submission.id)
                    .filter(|job| job.phase != Phase::Ended)
                {
                    Self::check_job_ownership(job, &submission.source.worktree)?;
                }
            }
        } else if matches!(
            request.verb.as_str(),
            "cancel" | "priority" | "pause" | "resume"
        ) || (request.verb == "wait" && request.lease.is_some())
        {
            let credential_required = self.state.ledger.config().manager_credential_file.is_some()
                && matches!(request.verb.as_str(), "cancel" | "pause" | "resume");
            let worktree = request
                .worktree
                .as_deref()
                .or(credential_required.then_some(""));
            if let (Some(id), Some(worktree)) = (&request.id, worktree) {
                let job = self.state.jobs.get(id).context("unknown job id")?;
                Self::check_job_ownership(job, worktree).map_err(|error| {
                    if credential_required || request.manager_credential.is_some() {
                        anyhow::anyhow!("{error}\nManager credential absent or invalid")
                    } else {
                        error
                    }
                })?;
            }
            ensure!(
                !credential_required || request.worktree.is_some(),
                "no job in this scope\nManager credential absent or invalid"
            );
        }
        Ok(())
    }

    pub(super) fn check_job_ownership(job: &Job, worktree: &str) -> Result<()> {
        ensure!(
            job.source.worktree == worktree
                || job
                    .references
                    .iter()
                    .any(|reference| reference.source.worktree == worktree),
            "job {} belongs to worktree {}",
            job.id,
            job.source.worktree
        );
        Ok(())
    }

    pub(crate) fn cancel(&mut self, id: &str, now: u64) -> Result<bool> {
        let job = self.state.jobs.get(id).context("unknown job id")?;
        if job.phase == Phase::Queued {
            let id = JobId::new(id);
            if job.is_ci() {
                self.forge.cancel_queued(&mut self.state, &id);
            } else {
                self.state.withdraw(&id);
            }
        }
        let job = self.state.jobs.get_mut(id).context("unknown job id")?;
        let changed = std::mem::take(&mut job.forgejo_poll_withdrawn)
            || job.held.is_some()
            || matches!(job.phase, Phase::Queued | Phase::Paused)
            || (job.phase != Phase::Ended
                && (job.phase != Phase::Stopping || job.stopping_ms.is_none()));
        job.held = None;
        if matches!(job.phase, Phase::Queued | Phase::Paused) {
            job.phase = Phase::Ended;
            job.outcome = Some(Outcome::Cancelled);
            job.ended_ms = Some(now);
            job.checkpoint = None;
            job.checkpoint_bytes = None;
        } else if job.phase != Phase::Ended {
            if job.is_ci() {
                self.forge.cancel_running(job, now);
            } else {
                job.phase = Phase::Stopping;
                job.stopping_ms.get_or_insert(now);
            }
        }
        Ok(changed)
    }

    /// Foreground clients that have not renewed within the grace period.
    pub fn expired(&self, now: u64) -> Vec<String> {
        self.state
            .jobs
            .values()
            .filter(|j| {
                !matches!(j.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
                    && !self.forgejo_ends.contains_key(&j.id)
                    && j.lease.as_ref().is_some_and(|lease| {
                        now >= self
                            .lease_deadlines
                            .deadline(&j.id, lease)
                            .unwrap_or(j.lease_until)
                    })
            })
            .map(|j| j.id.clone())
            .collect()
    }

    /// Cancel the foreground jobs whose lease ran out, then save and drop what that ended.
    pub(crate) fn cancel_expired(&mut self, now: u64) -> Result<()> {
        self.expire_deploy_hold(now)?;
        let expired = self.expired(now);
        for id in &expired {
            self.cancel(id, now)?;
            self.state
                .jobs
                .get_mut(id)
                .expect("expired job")
                .lease_expired = true;
        }
        if !expired.is_empty() {
            self.store.save_as(&self.state, "lease")?;
            for id in &expired {
                if let Some(lease) = self.state.jobs.get(id).and_then(|job| job.lease.as_ref()) {
                    self.lease_deadlines.remove(id, lease);
                }
            }
            self.drop_ended_inputs();
        }
        Ok(())
    }
}
