//! Manager-side expiry of unconfirmed shared CPU grants.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread::JoinHandle,
};

use anyhow::{Context, Result};
use wrq_core::{JobId, Ledger, UnixMillis};
use wrq_runner::Phase;

use crate::{
    runner_transport::{ClosedStart, RunnerReply, RunnerRequest, CLOSE_START},
    Job, Manager, Store,
};

pub(crate) type ProofCalls = BTreeMap<String, (RunnerRequest, JoinHandle<Result<RunnerReply>>)>;

pub(crate) fn bind_start(
    request: &mut RunnerRequest,
    owner: Option<String>,
    deadline: Option<u64>,
    now: u64,
) {
    if let Some((deadline, owner)) = deadline.zip(owner) {
        request.start_confirmation_instance = Some(owner);
        request.start_confirm_deadline_ms = Some(deadline);
        request.start_confirm_window_secs = Some(deadline.saturating_sub(now) / 1_000);
    }
}

pub(crate) fn bind_grant(ledger: &mut Ledger, job: &mut Job, owner: Option<&str>) {
    let id = JobId::new(&job.id);
    job.start_reconciled = false;
    job.start_confirmation_instance = owner
        .filter(|_| ledger.awaits_start_confirmation(&id))
        .map(str::to_owned);
    if job.start_confirmation_instance.is_none() {
        ledger.disarm_start_confirmation(&id);
    }
}

pub(crate) fn confirm_pooled(ledger: &mut Ledger, id: &str, settled: bool, now: u64) -> bool {
    let id = JobId::new(id);
    // Only restored grants that predate capability binding can reach here past their deadline.
    let disarmed =
        ledger.start_confirmation_expired(&id, now) && ledger.disarm_start_confirmation(&id);
    let confirmed = if settled && ledger.starts_on_lent_cpus(&id) {
        ledger.confirm_pool_start(&id, now)
    } else {
        ledger.confirm_tests_start(&id, now)
    };
    disarmed || confirmed
}

impl<S: Store> Manager<S> {
    pub(crate) fn start_proof_due(&self, job: &Job, now: u64) -> bool {
        job.start_confirmation_instance.is_some()
            && self
                .start_ledger(job)
                .is_some_and(|ledger| ledger.start_confirmation_expired(&JobId::new(&job.id), now))
    }

    fn start_ledger(&self, job: &Job) -> Option<&Ledger> {
        match &self.state.pool {
            Some(pool) => Some(&pool.hosts.get(job.host.as_deref()?)?.ledger),
            None => Some(&self.state.ledger),
        }
    }

    pub(crate) fn request_start_proofs(
        &mut self,
        now: u64,
        mut dispatch: impl FnMut(&str, &RunnerRequest) -> Option<JoinHandle<Result<RunnerReply>>>,
    ) {
        let due = |ledger: &Ledger| {
            ledger
                .due_start_confirmations(now)
                .map(|(id, deadline)| (id.to_string(), deadline))
                .collect::<Vec<_>>()
        };
        let due = match &self.state.pool {
            Some(pool) => pool
                .hosts
                .values()
                .flat_map(|host| due(&host.ledger))
                .collect(),
            None => due(&self.state.ledger),
        };
        for (id, deadline) in due {
            let Some(job) = self.state.jobs.get_mut(&id) else {
                continue;
            };
            let Some(owner) = job.start_confirmation_instance.as_ref() else {
                continue;
            };
            let age = UnixMillis::from_millis(now)
                .saturating_duration_since(UnixMillis::from_millis(deadline))
                .as_secs();
            let note = format!("start not confirmed, waiting for runner proof ({age} s)");
            if job.fault.as_ref() != Some(&note) {
                job.fault = Some(note);
                self.unsaved = true;
            }
            if self.state.pool.is_some()
                && job
                    .host
                    .as_ref()
                    .and_then(|host| self.start_fence_runners.get(host))
                    != Some(owner)
            {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = self.start_proofs.entry(id) {
                let mut request = RunnerRequest::new(CLOSE_START, &job.attempt_id());
                request.expected_host = job.host.clone().or_else(|| self.local_host.clone());
                request.start_confirmation_instance = Some(owner.clone());
                if let Some(task) = dispatch(entry.key(), &request) {
                    entry.insert((request, task));
                }
            }
        }
    }

    pub(crate) fn collect_start_proofs(&mut self, now: u64) -> Result<Vec<String>> {
        let finished: Vec<_> = self
            .start_proofs
            .extract_if(.., |_, (_, task)| task.is_finished())
            .collect();
        let mut closed = BTreeSet::new();
        let mut settled = Vec::new();
        for (id, (request, task)) in finished {
            let result = crate::pool_service::join(task);
            let answered = self.state.pool.is_some()
                && request
                    .expected_host
                    .as_ref()
                    .is_some_and(|host| crate::pool_contact::replied(host, &result));
            if self.apply_start_proof(&id, &request, result, now, &mut closed)? {
                settled.push(id);
            }
            if let Some(host) = request.expected_host.filter(|_| answered) {
                self.host_answered(&host, now);
            }
        }
        self.requeue_closed_starts(now, &closed)?;
        Ok(settled)
    }

    fn apply_start_proof(
        &mut self,
        id: &str,
        request: &RunnerRequest,
        result: Result<RunnerReply>,
        now: u64,
        closed: &mut BTreeSet<JobId>,
    ) -> Result<bool> {
        let Some(job) = self.state.jobs.get(id) else {
            return Ok(false);
        };
        let Ok(mut reply) = result else {
            return Ok(false);
        };
        if request.id != job.attempt_id()
            || !self.start_proof_due(job, now)
            || request.start_confirmation_instance != job.start_confirmation_instance
            || reply.instance != job.start_confirmation_instance
            || request.expected_host != reply.host
            || reply.error.is_some()
        {
            return Ok(false);
        }
        if let Some(attempt) = &reply.attempt {
            if attempt.id != request.id || Some(&attempt.host) != reply.host.as_ref() {
                return Ok(false);
            }
        }
        let stopped = match reply.closed_start.as_ref() {
            Some(ClosedStart::NotStarted) => reply.attempt.is_none(),
            Some(ClosedStart::FinishedAndCleanedUp) => {
                reply.attempt.as_ref().is_none_or(|attempt| {
                    attempt.cleaned && matches!(attempt.phase, Phase::Ended | Phase::Paused)
                })
            }
            _ => false,
        };
        if stopped {
            if job.contact == wrq_core::JobContact::HostLost {
                crate::pool_contact::release_lost_cpu_hold(self, id);
                self.save_now(now, "start_proof_after_host_loss")?;
            } else {
                closed.insert(JobId::new(id));
            }
            return Ok(true);
        }
        let Some(mut attempt) = reply.attempt.take().filter(|attempt| {
            matches!(attempt.phase, Phase::Running | Phase::Stopping)
                && matches!(reply.closed_start, Some(ClosedStart::Running))
                && job.phase != Phase::Ended
        }) else {
            return Ok(false);
        };
        let ledger = match &mut self.state.pool {
            Some(pool) => {
                &mut pool
                    .hosts
                    .get_mut(&attempt.host)
                    .context("proven host missing")?
                    .ledger
            }
            None => &mut self.state.ledger,
        };
        let job_id = JobId::new(id);
        ledger.disarm_start_confirmation(&job_id);
        ledger.confirm_tests_start(&job_id, now);
        attempt.observed_instance = reply.instance;
        self.state
            .jobs
            .get_mut(id)
            .expect("tracked job")
            .start_reconciled = true;
        self.receive_observation(id, Ok(attempt), false)?;
        self.save_now(now, "start_reconciled")?;
        Ok(true)
    }

    /// Release only reservations whose exact attempt was proven closed by its owner.
    pub(crate) fn requeue_closed_starts(
        &mut self,
        now: u64,
        proved: &BTreeSet<JobId>,
    ) -> Result<Vec<String>> {
        if proved.is_empty() {
            return Ok(Vec::new());
        }
        let expired = match &mut self.state.pool {
            Some(pool) => pool.requeue_expired_starts(now, |id| proved.contains(id))?,
            None => self
                .state
                .ledger
                .requeue_expired_starts(now, |id| proved.contains(id)),
        };
        let mut requeued = Vec::new();
        for (id, secs) in expired {
            let key = id.to_string();
            let job = self
                .state
                .jobs
                .get_mut(&key)
                .context("expired grant without job")?;
            let stopping = abandon(job, secs);
            job.sync_queued_host(self.state.pool.as_ref(), &id);
            self.image_checks.release_placement(&key);
            if stopping {
                self.cancel(&key, now)?;
            }
            requeued.push(key);
        }
        if !requeued.is_empty() {
            self.save_now(now, "start_confirmation_deadline")?;
            self.publish_settlement();
        }
        Ok(requeued)
    }

    pub(crate) fn rejects_start_observation(
        &self,
        id: &str,
        attempt: &wrq_runner::Attempt,
    ) -> bool {
        let Some(job) = self.state.jobs.get(id) else {
            return false;
        };
        if job.rejects_start_report(attempt) {
            return true;
        }
        if attempt.phase != Phase::Queued && attempt.id == job.attempt_id() {
            return false;
        }
        self.start_ledger(job)
            .is_some_and(|ledger| ledger.awaits_start_confirmation(&JobId::new(id)))
    }
}

fn abandon(job: &mut Job, secs: u32) -> bool {
    let stopping = job.phase == Phase::Stopping;
    job.attempt_number += 1;
    job.phase = Phase::Queued;
    job.start_not_confirmed_secs = Some(secs);
    job.start_confirmation_instance = None;
    job.start_reconciled = false;
    job.attempt = None;
    job.model_dispatch_instance = None;
    job.admitted = None;
    job.admitted_ms = None;
    job.cpu_ids.clear();
    job.direct_lent_launch_cpus = None;
    job.lent_launch_cpus = None;
    job.lent_growth_pending = None;
    job.fault = None;
    job.stopping_ms = None;
    job.cleaning_up = false;
    job.progress = None;
    job.contact = wrq_core::JobContact::Running;
    job.grace_left_secs = None;
    job.placement_preparation = None;
    job.placement_lease = None;
    eprintln!("wrq: job {}: start not confirmed after {secs} s", job.id);
    stopping
}
