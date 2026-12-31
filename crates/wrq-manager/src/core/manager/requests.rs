//! Commits request decisions and maintains foreground leases.
//! Restores failed decisions and saves successful mutations before replying.

use super::{
    bail, check_protocol, ensure, Context, Instant, Job, JobId, Manager, Phase, PriorityConflict,
    Request, Response, Result, State, Store,
};
#[cfg(test)]
use super::{TEST_CLONES, TEST_STATE_SERIALIZATIONS};
use std::time::Duration;
use wrq_core::UnixMillis;

impl<S: Store> Manager<S> {
    /// Execute one versioned request. Invalid requests leave the committed queue unchanged.
    pub fn handle(&mut self, request: &Request, now: u64) -> Result<Response> {
        self.handle_at(request, UnixMillis::from_millis(now))
    }

    pub(crate) fn handle_at(&mut self, request: &Request, now: UnixMillis) -> Result<Response> {
        check_protocol(request.version)?;
        if request.verb == "pool-runner-address" {
            return self.pool_runner_address(request);
        }
        let mut response = self.handle_inner(request, now)?;
        for job in &mut response.jobs {
            if let Some(original) = self.state.jobs.get(&job.id) {
                job.lease_until = self.public_lease_deadline(original);
            }
        }
        Ok(response)
    }

    pub(crate) fn public_lease_deadline(&self, job: &Job) -> u64 {
        if matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping) {
            return 0;
        }
        job.lease
            .as_ref()
            .map_or(0, |lease| self.foreground_deadline(job, lease).as_millis())
    }

    pub(super) fn foreground_deadline(&self, job: &Job, lease: &str) -> UnixMillis {
        self.lease_deadlines
            .deadline(&job.id, lease)
            .unwrap_or_else(|| UnixMillis::from_millis(job.lease_until))
    }

    fn renewed_deadline(&self, job: &Job, now: UnixMillis) -> UnixMillis {
        let window = Duration::from_millis(job.lease_window_ms.unwrap_or_default());
        now.saturating_add(self.lease_grace.max(window))
    }

    pub(crate) fn snapshot_with_leases(&self) -> State {
        let mut state = self.state.clone();
        for (id, job) in self.state.jobs.iter().filter(|(_, job)| {
            job.lease.is_some()
                && !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
        }) {
            if let Some(copy) = state.jobs.get_mut(id) {
                copy.lease_until = self.public_lease_deadline(job);
            }
        }
        state
    }

    fn handle_inner(&mut self, request: &Request, now: UnixMillis) -> Result<Response> {
        let deploy_started =
            (request.verb == "deploy-reload" && request.id.is_some()).then(Instant::now);
        if matches!(request.verb.as_str(), "deploy-reload" | "deploy-release") {
            self.expire_deploy_hold(now.as_millis())?;
        }
        if matches!(
            request.verb.as_str(),
            "cancel" | "cancel-all" | "pause" | "resume"
        ) {
            if self.manager_authorized(request) {
                return self.manager_control(request, now.as_millis());
            }
            ensure!(
                request.verb != "cancel-all",
                "cancel --all requires a Manager credential\nManager credential absent or invalid"
            );
        }
        if matches!(request.verb.as_str(), "runs" | "series") {
            // Reads of the history leave the queue alone: nothing to clone back or save.
            return self.read_history(request);
        }
        if matches!(
            request.verb.as_str(),
            "queue-status"
                | "images-plan"
                | "images-inventory"
                | "images-adopt-preview"
                | "images-adopt-host"
        ) {
            return self.read_queue_or_images(request, now.as_millis());
        }
        if matches!(
            request.verb.as_str(),
            "ls" | "ls-active" | "status" | "versions" | "version" | "capabilities"
        ) || (request.verb == "wait" && request.lease.is_none())
        {
            // These reads do not mutate the ledger or need a rollback snapshot.
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if request.verb == "wait" && request.lease.is_some() {
            self.check_control_ownership(request)?;
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if (request.verb == "queue-release" && self.state.queue_hold().is_none())
            || (request.verb == "queue-hold" && self.state.queue_hold().is_some())
            || (request.verb == "unfreeze"
                && request
                    .id
                    .as_ref()
                    .and_then(|id| self.state.jobs.get(id))
                    .is_some_and(|job| {
                        job.tla.is_some() && job.phase == Phase::Running && !job.frozen
                    }))
        {
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if matches!(request.verb.as_str(), "submit" | "submit-from" | "cancel") {
            return self.handle_targeted(request, now);
        }
        #[cfg(test)]
        TEST_CLONES.set(TEST_CLONES.get() + 1);
        let before = self.state.clone();
        #[cfg(test)]
        TEST_STATE_SERIALIZATIONS.set(TEST_STATE_SERIALIZATIONS.get() + 1);
        let before_json = serde_json::to_vec(&before)?;
        let reload = matches!(request.verb.as_str(), "reload" | "reload-version")
            || (request.verb == "deploy-reload" && request.id.is_some());
        let reload_runner = reload.then(|| self.local_runner.clone()).flatten();
        let mut images = reload_runner
            .as_ref()
            .map(|runner| runner.try_reload_images())
            .transpose()?;
        let planned = reload.then(|| self.switching_to.clone());
        let mut expired_at = None;
        let result = self
            .check_control_ownership(request)
            .and_then(|()| self.decide(request, now))
            .and_then(|mut reply| {
                #[cfg(test)]
                TEST_STATE_SERIALIZATIONS.set(TEST_STATE_SERIALIZATIONS.get() + 1);
                let changed = serde_json::to_vec(&self.state)? != before_json;
                // Compatibility validation can block the loop, including its expiry pass.
                if let Some((at, minutes)) =
                    self.deploy_expired_after_validation(now.as_millis(), deploy_started)
                {
                    expired_at = Some(at);
                    bail!(crate::deploy_hold::note(None, Some(minutes), at));
                }
                if changed {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                reply.version = request.version;
                Ok(reply)
            });
        if let Some(planned) = planned.filter(|_| result.is_err()) {
            self.undo_reload_switch(planned, crate::handover::supervised());
        }
        self.end_request(before, result.is_err());
        if result.is_ok() {
            self.publish_image_config(images.as_deref_mut());
        }
        if let Some(at) = expired_at {
            // Expiry is durable, independent of the refused reload's config changes.
            self.expire_deploy_hold(at)?;
        }
        result
    }

    fn finish_targeted(&mut self, request: &Request, now: UnixMillis) {
        if request.verb == "submit" {
            if let Some(submission) = &request.submission {
                if let Some(lease) = &submission.lease {
                    if let Some(job) = self.state.jobs.get(&submission.id).filter(|job| {
                        job.phase != Phase::Ended && job.lease.as_ref() == Some(lease)
                    }) {
                        let deadline = self.renewed_deadline(job, now);
                        self.lease_deadlines
                            .renew_until(&submission.id, lease, deadline);
                    }
                }
            }
        }
        if request.verb == "cancel" {
            if let Some(id) = &request.id {
                if let Some(lease) = self.state.jobs.get(id).and_then(|job| job.lease.as_ref()) {
                    self.lease_deadlines.remove(id, lease);
                }
            }
            self.drop_ended_inputs();
        }
    }

    fn handle_targeted(&mut self, request: &Request, now: UnixMillis) -> Result<Response> {
        let id = if request.verb == "submit" {
            request
                .submission
                .as_ref()
                .map(|submission| submission.id.clone())
        } else {
            request.id.clone().or_else(|| self.latest_id(request))
        };
        let job = id.as_ref().map(|id| self.state.jobs.checkpoint(id));
        let ledger = self.state.ledger.clone();
        let pool = self.state.pool.clone();
        let mut changed = false;
        let result = self
            .targeted_decision(request, now, &mut changed)
            .and_then(|mut reply| {
                if changed {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                reply.version = request.version;
                Ok(reply)
            });
        if result.is_err() || !changed {
            self.state.ledger = ledger;
            self.state.pool = pool;
            if let (Some(id), Some(job)) = (id, job) {
                self.state.jobs.restore(id, job);
            }
        }
        self.apply_answers();
        if result.is_ok() {
            self.finish_targeted(request, now);
        }
        result
    }

    fn targeted_decision(
        &mut self,
        request: &Request,
        now: UnixMillis,
        changed: &mut bool,
    ) -> Result<Response> {
        if request.verb != "submit-from" {
            self.check_control_ownership(request)?;
            return self.decide_changed(request, now, changed);
        }
        let id = request
            .id
            .as_deref()
            .context("replacement requires a job id")?;
        let job = self.job_by_id(id)?.context("unknown job id")?;
        let worktree = request
            .worktree
            .as_deref()
            .context("replacement requires the current worktree")?;
        Self::check_job_ownership(&job, worktree)?;
        let size = request
            .replacement_size
            .context("replacement requires a smaller size")?;
        let (replacement, accepted) = self.replace_model(&job, size, now.as_millis())?;
        *changed = accepted;
        Ok(Response {
            jobs: vec![replacement.public()],
            ..Response::default()
        })
    }

    fn decide(&mut self, request: &Request, now: UnixMillis) -> Result<Response> {
        if request.verb.starts_with("deploy-") {
            return self.decide_deploy(request, now.as_millis());
        }
        self.decide_changed(request, now, &mut false)
    }

    fn decide_changed(
        &mut self,
        request: &Request,
        now: UnixMillis,
        changed: &mut bool,
    ) -> Result<Response> {
        let mut reply = Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Response::default()
        };
        match request.verb.as_str() {
            "reload" | "reload-version" | "version" | "versions" => {
                self.answer_about_the_build(request, &mut reply)?
            }
            "capabilities" => reply.tla_policy = Some(self.state.ledger.config().tla.clone()),
            "resume" => reply
                .jobs
                .push(self.resume_tla(request, now.as_millis())?.public()),
            "submit" => {
                let submission = request
                    .submission
                    .as_ref()
                    .context("submit requires a submission")?;
                let (job, did_change) = self.submit_changed(submission, now.as_millis())?;
                *changed |= did_change;
                reply.jobs.push(job.public());
            }
            "queue-hold" | "queue-release" => {
                anyhow::ensure!(
                    request.verb != "queue-release" || self.job_image_apply.strong_count() == 0,
                    "cannot release the queue during job image cleanup"
                );
                reply.queue_hold = self.control_queue(request, now.as_millis()).cloned();
            }
            "ls" | "ls-active" | "status" => self.list_jobs(request, &mut reply)?,
            "priority" => {
                let id = request.id.as_ref().context("priority requires a job id")?;
                let priority = request.priority.context("priority requires a number")?;
                if !self.state.reprioritize(&JobId::new(id), priority) {
                    return Err(PriorityConflict.into());
                }
                let job = self.state.jobs.get_mut(id).context("unknown job id")?;
                job.priority = Some(priority);
                reply.jobs.push(job.public());
            }
            "pause" | "freeze" | "unfreeze" | "hold" | "release" => {
                reply.jobs.push(self.control(request)?.public());
            }
            "wait" | "cancel" => {
                let id = if let Some(id) = &request.id {
                    id.clone()
                } else {
                    ensure!(request.verb == "cancel", "wait requires a job id");
                    self.latest_id(request).context("no job in this scope")?
                };
                if request.verb == "cancel" {
                    *changed |= self.cancel(&id, now.as_millis())?;
                }
                let waiting = self.state.waiting_ids();
                let progress = self.progress_of(
                    self.state.jobs.get(&id).context("unknown job id")?,
                    &waiting,
                )?;
                self.renew_wait_lease(&id, request, now)?;
                let job = self.state.jobs.get(&id).context("unknown job id")?;
                reply.progress = progress.line(job, now.as_millis());
                let mut public = job.public();
                public.original_selection = (request.verb == "wait")
                    .then(|| job.saved_selection())
                    .flatten();
                public.progress = Some(progress);
                reply.jobs.push(public);
            }
            _ => bail!("unknown vm verb {}", request.verb),
        }
        Ok(reply)
    }

    fn renew_wait_lease(&mut self, id: &str, request: &Request, now: UnixMillis) -> Result<()> {
        if let Some(lease) = &request.lease {
            let job = self.state.jobs.get(id).context("unknown job id")?;
            ensure!(
                job.lease.as_ref() == Some(lease),
                "foreground lease does not match"
            );
            if request.verb == "wait" && job.phase != Phase::Ended {
                let deadline = self.renewed_deadline(job, now);
                self.lease_deadlines.renew_until(id, lease, deadline);
                self.lease_revision = self.lease_revision.wrapping_add(1);
            }
        }
        Ok(())
    }
}
