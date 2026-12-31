//! Feeds each host's contact state machine with what the runners answer and with the clock, and
//! applies its decisions to the queue and to the running jobs (book: `operating/state-and-restarts.md`).
//!
//! An answer from a runner is a contact event; a call that failed or timed out is a miss, which
//! is no event, so the host's silence is judged by the periodic tick against its last answer. The
//! grace deadline makes expiry eligible; only a tick while the host is still unavailable can
//! end the job. Replies processed before that tick win even at or after the deadline.
use crate::{runner_transport::RunnerFault, runner_transport::RunnerReply, Manager, Store};
use anyhow::Result;
use wrq_core::{
    host_lost_message, job_contact, HostEvent, JobAction, JobContact, JobId, UnixMillis,
};
use wrq_runner::{Outcome, Phase};

const HELD_CPU_REASON: &str = "host lost: waiting for the runner's cleanup proof";

// With a missing member's telemetry, a tests pool cannot safely overbook on return.
fn has_lost_shared_capacity(host: &wrq_core::PoolHost, jobs: &crate::jobs::Jobs) -> bool {
    host.ledger
        .running()
        .iter()
        .chain(host.ledger.frozen())
        .any(|admission| {
            admission.tests_pool.is_some()
                && jobs
                    .get(&admission.id.to_string())
                    .is_some_and(|job| job.contact == JobContact::HostLost)
        })
}

pub(crate) fn model_owner_matches(job: &crate::Job, reply: &RunnerReply) -> bool {
    job.model_dispatch_instance
        .as_ref()
        .is_none_or(|owner| reply.instance.as_ref() == Some(owner))
}

pub(crate) fn model_non_start(job: &crate::Job, reply: &RunnerReply) -> bool {
    job.model_dispatch_instance.is_some()
        && model_owner_matches(job, reply)
        && job.host == reply.host
        && reply.attempt.is_none()
        && reply.model_never_started.as_deref() == Some(job.attempt_id().as_str())
}

// The caller has already chosen host loss. A recorded preparation without an
// issued grant cannot have received launch authorization.
fn rerunnable_loss(job: &crate::Job, host: &str) -> Option<wrq_core::RetiredPlacement> {
    if !job.rerun_on_loss || job.phase != Phase::Running || job.is_ci() {
        return None;
    }
    let (instance, deadline_ms) = if let Some(issued) = &job.placement_lease {
        (&issued.grant.instance, issued.grant.deadline_ms)
    } else {
        let pending = job.placement_preparation.as_ref()?;
        (&pending.instance, pending.until_ms)
    };
    Some(wrq_core::RetiredPlacement {
        host: host.into(),
        instance: instance.clone(),
        deadline_ms,
    })
}

fn requeue_after_loss(job: &mut crate::Job, host: &str, count: u64) {
    eprintln!(
        "wrq: job {} on {host}: fenced placement {} lost; requeued as attempt {count}",
        job.id,
        job.attempt_id()
    );
    job.attempt_number = count;
    job.placement_successor = true;
    job.placement_lease = None;
    job.placement_preparation = None;
    job.phase = Phase::Queued;
    job.outcome = None;
    job.ended_ms = None;
    job.contact = JobContact::Running;
    job.grace_left_secs = None;
    job.host = None;
    job.host_state = None;
    job.admitted = None;
    job.admitted_ms = None;
    job.cpu_ids.clear();
    job.attempt = None;
    job.attempt_lines = None;
    job.fault = None;
    job.progress = None;
    job.frozen = false;
    job.lent_move = None;
    job.lent_placement = None;
    job.lent_growth_pending = None;
    job.lent_launch_cpus = None;
    job.direct_lent_launch_cpus = None;
    job.lent_placement_unknown = false;
    job.pool_placement_stale = std::sync::Arc::default();
}

pub(crate) fn loss_message(
    job: &crate::Job,
    host: &str,
    action: JobAction,
    losses: Option<u64>,
    limit: u64,
) -> String {
    if let Some(count) = losses {
        let reason = if count >= limit {
            "loss limit reached"
        } else {
            "original queue entry missing"
        };
        let message = format!("host lost: {host}; lost {count} times; {reason}");
        eprintln!("wrq: job {}: {message}", job.id);
        message
    } else if job.github_ci.is_some() {
        format!("host lost: {host}; GitHub Actions job may still be running; check the workflow in GitHub and cancel it if still running before rerunning there")
    } else if job.gitlab_ci.is_some() {
        format!("host lost: {host}; GitLab CI job may still be running; check the pipeline in GitLab and cancel it if still running before rerunning there")
    } else if job.gitea_ci.is_some() {
        format!("host lost: {host}; Gitea Actions job may still be running; check the workflow in Gitea and cancel it if still running before rerunning there")
    } else if job.is_ci() {
        format!("host lost: {host}; Forgejo task may still be running; check the workflow in Forgejo and cancel it if still running before rerunning there")
    } else if action == JobAction::EndExpiredPlacement {
        format!("host lost: {host}; placement lease and grace expired; resubmit the job")
    } else {
        host_lost_message(host)
    }
}

/// Cleanup evidence changes only the hold, never the ended job's outcome or time.
pub(crate) fn settle_lost_cpu_hold<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    reply: RunnerReply,
) {
    let Some(job) = coordinator
        .state
        .jobs
        .get_mut(id)
        .filter(|job| job.host_lost_cpu_hold)
    else {
        return;
    };
    let Some(host) = job
        .host
        .as_deref()
        .filter(|host| Some(*host) == reply.host.as_deref())
    else {
        return;
    };
    if !model_owner_matches(job, &reply) {
        return;
    }
    let non_start = model_non_start(job, &reply);
    let fenced = job.checks_launch_settlement();
    let proved = if let Some(attempt) = reply.attempt {
        if attempt.host != host || attempt.id != job.attempt_id() {
            return;
        }
        if matches!(attempt.phase, Phase::Running | Phase::Stopping) {
            let reason = format!("{HELD_CPU_REASON}; attempt still running");
            if job.fault.as_ref() != Some(&reason) {
                job.fault = Some(reason);
                coordinator.unsaved = true;
            }
        }
        attempt.phase == Phase::Ended && attempt.cleaned && (!fenced || reply.lent_create_settled)
    } else {
        // A durable launch cleanup marker, not a missing attempt alone.
        (fenced && reply.lent_create_settled) || non_start
    };
    if proved {
        release_lost_cpu_hold(coordinator, id);
    }
}

pub(crate) fn release_lost_cpu_hold<S: Store>(coordinator: &mut Manager<S>, id: &str) {
    let job = coordinator.state.jobs.get_mut(id).expect("held job");
    job.host_lost_cpu_hold = false;
    job.cleaning_up = false;
    job.fault = None;
    coordinator.state.finish(&JobId::new(id));
    coordinator.urgent_unsaved = true;
}

/// Whether `result` shows that the runner of `host` itself replied with a responsive container
/// engine. The reply, or the error reply of a runner, must name `host` and report no engine
/// polling stall: a context that reaches another host's runner, a stalled engine, or a failed or
/// timed-out transport is a miss.
pub(crate) fn replied(host: &str, result: &Result<RunnerReply>) -> bool {
    match result {
        Ok(reply) => reply.engine_stalled_secs.is_none() && reply.named_host() == Some(host),
        Err(error) => fault_replied(host, error),
    }
}

/// Whether `error` is the error reply of `host`'s own runner while its container engine is responsive.
pub(crate) fn fault_replied(host: &str, error: &anyhow::Error) -> bool {
    error.downcast_ref::<RunnerFault>().is_some_and(|fault| {
        fault.engine_stalled_secs.is_none() && fault.host.as_deref() == Some(host)
    })
}

/// The host a finished task called and whether its runner replied. `None` for a task of no known
/// host.
pub(crate) fn answer_of<S: Store>(
    coordinator: &Manager<S>,
    id: &str,
    result: &Result<RunnerReply>,
) -> Option<(String, bool)> {
    let host = match (
        id.strip_prefix('@'),
        id.strip_prefix('$'),
        id.strip_prefix('~'),
    ) {
        (Some(name), _, _) | (_, Some(name), _) => name.to_owned(),
        (_, _, Some(job)) => coordinator.state.jobs.get(job)?.host.clone()?,
        _ => coordinator.state.jobs.get(id)?.host.clone()?,
    };
    let answered = replied(&host, result);
    Some((host, answered))
}

impl<S: Store> Manager<S> {
    #[cfg(test)]
    pub(crate) fn start_contact_clocks(&mut self, now: u64) {
        self.start_contact_clocks_at(UnixMillis::from_millis(now));
    }

    /// Start every host's clock at `now` and mark it unavailable until its runner answers, so a
    /// restart of the coordinator is never mistaken for the silence of a host. Jobs already
    /// marked lost contact keep that status and get a fresh grace from `now`.
    pub(crate) fn start_contact_clocks_at(&mut self, now: UnixMillis) {
        if let Some(pool) = &mut self.state.pool {
            let names: Vec<String> = pool.hosts.keys().cloned().collect();
            for name in names {
                pool.contact(&name, HostEvent::Answered, now.as_millis());
                if let Some(host) = pool.hosts.get_mut(&name) {
                    host.available = false;
                }
            }
            for job in self.state.jobs.values_mut() {
                if job.placement_lease.is_some() {
                    continue;
                }
                if let JobContact::LostContact { since_ms } = &mut job.contact {
                    if let Some(host) = job.host.as_ref().and_then(|name| pool.hosts.get(name)) {
                        *since_ms = now.as_millis();
                        job.grace_left_secs =
                            Some(host.ledger.config().contact.lost_grace.as_secs());
                    }
                }
            }
        }
    }

    pub(crate) fn host_answered(&mut self, host: &str, now: u64) {
        self.host_answered_at(host, UnixMillis::from_millis(now));
    }

    /// Record that `host`'s runner answered at `now`. A host that was silent or down is up again,
    /// but cannot take placements while a lost job holds shared capacity. Lost-contact jobs return
    /// to running before any final observation is applied. Do not expire
    /// here: a live attempt must keep its reservation. A job that already ended `host lost`
    /// stays ended, even if the answer and expiry tick have the same timestamp.
    pub(crate) fn host_answered_at(&mut self, host: &str, now: UnixMillis) {
        let Some(pool) = &mut self.state.pool else {
            return;
        };
        for change in pool.contact(host, HostEvent::Answered, now.as_millis()) {
            eprintln!("wrq: host {host}: {change:?}");
        }
        let retiring = pool.has_retired_placement(host);
        if let Some(entry) = pool.hosts.get_mut(host) {
            entry.available &= !retiring && !has_lost_shared_capacity(entry, &self.state.jobs);
        }
        let ids: Vec<_> = self
            .state
            .jobs
            .values()
            .filter(|job| {
                job.host.as_deref() == Some(host)
                    && matches!(job.contact, JobContact::LostContact { .. })
                    && job
                        .placement_lease
                        .as_ref()
                        .is_none_or(|lease| lease.can_report(now.as_millis()))
            })
            .map(|job| job.id.clone())
            .collect();
        for id in ids {
            if let Some(job) = self.state.jobs.get_mut(&id) {
                job.contact = JobContact::Running;
                job.grace_left_secs = None;
            }
        }
    }

    /// Finish a request: a refused one gives the queue state back, and the runner answers it met
    /// count either way.
    pub(crate) fn end_request(&mut self, before: crate::State, failed: bool) {
        if failed {
            self.state = before;
        }
        self.apply_answers();
    }

    pub(crate) fn apply_answers(&mut self) {
        for (host, at) in std::mem::take(&mut self.answered) {
            self.host_answered(&host, at);
        }
    }

    /// Whether job `id` ended `error: host lost`, which nothing leads out of.
    pub(crate) fn ended_host_lost(&self, id: &str) -> bool {
        self.state
            .jobs
            .get(id)
            .is_some_and(|job| job.contact == JobContact::HostLost)
    }

    #[cfg(test)]
    pub(crate) fn contact_tick(&mut self, now: u64) -> Result<()> {
        self.contact_tick_at(UnixMillis::from_millis(now))
    }

    /// Advance every host's clock to `now`, then keep each running job in line with its host: a
    /// job on a silent host becomes lost contact, ends `error: host lost` when the grace passes,
    /// and is settled from its containers when the host answers first. Commits what changed.
    pub(crate) fn contact_tick_at(&mut self, now: UnixMillis) -> Result<()> {
        let crate::State { pool, jobs, .. } = &mut self.state;
        let Some(pool) = pool.as_mut() else {
            return Ok(());
        };
        let mut changed = false;
        for (host, change) in pool.tick(now.as_millis()) {
            eprintln!("wrq: host {host}: {change:?}");
            changed = true;
        }
        self.retention_policies.retain(|host, _| {
            pool.host_state(host)
                .is_some_and(wrq_core::HostState::is_up)
        });
        let mut ended = Vec::new();
        let ids: Vec<_> = jobs
            .values()
            .filter(|job| {
                !matches!(job.phase, Phase::Queued | Phase::Ended | Phase::Paused)
                    && !self.forgejo_ends.contains_key(&job.id)
            })
            .map(|job| job.id.clone())
            .collect();
        for id in ids {
            let Some(job) = jobs.get(&id) else { continue };
            let Some(host) = job.host.clone() else {
                continue;
            };
            let Some((state, entry)) = pool.host_state(&host).zip(pool.hosts.get(&host)) else {
                continue;
            };
            let policy = entry.ledger.config().contact;
            let take_back = job
                .placement_lease
                .as_ref()
                .map(|lease| UnixMillis::from_millis(lease.take_back_at(pool.placement_lease)));
            // Up during startup is a clock baseline, not proof the runner answered.
            let (next, action) = if take_back.is_some_and(|deadline| now >= deadline) {
                (JobContact::HostLost, JobAction::EndExpiredPlacement)
            } else if let Some(lease) = &job.placement_lease {
                lease.lost_contact(job.contact, state, now.as_millis())
            } else if job
                .placement_preparation
                .as_ref()
                .is_some_and(|pending| pending.expired(now.as_millis()))
            {
                (JobContact::HostLost, JobAction::EndHostLost)
            } else if state.is_up() {
                (job.contact, JobAction::Keep)
            } else {
                job_contact(job.contact, state, now.as_millis(), &policy)
            };
            let left = match next {
                JobContact::LostContact { since_ms } => Some(
                    take_back
                        .unwrap_or_else(|| {
                            UnixMillis::from_millis(since_ms).saturating_add(policy.lost_grace)
                        })
                        .saturating_duration_since(now)
                        .as_secs(),
                ),
                JobContact::Running | JobContact::HostLost => None,
            };
            let ending = matches!(
                action,
                JobAction::EndHostLost | JobAction::EndExpiredPlacement
            );
            if job.contact == next && job.grace_left_secs == left && !ending {
                continue;
            }
            changed = true;
            eprintln!("wrq: job {} on {host}: {action:?}", job.id);
            let Some(job) = jobs.get_mut(&id) else {
                continue;
            };
            let mut losses = None;
            if ending {
                if let Some(retired) = rerunnable_loss(job, &host).filter(|_| {
                    job.start_confirmation_instance.is_none()
                        || !pool.hosts[&host]
                            .ledger
                            .awaits_start_confirmation(&JobId::new(&id))
                }) {
                    let count = job.attempt_number + 1;
                    if count < pool.placement_lease.max_losses
                        && pool.retry_lost_placement(
                            &JobId::new(&id),
                            job.attempt_id(),
                            retired,
                            job.direct_lent_launch_cpus.as_deref().unwrap_or_default(),
                        )
                    {
                        requeue_after_loss(job, &host, count);
                        continue;
                    }
                    losses = Some(count);
                }
            }
            job.contact = next;
            job.grace_left_secs = left;
            if ending {
                let id = JobId::new(&job.id);
                job.host_lost_cpu_hold =
                    pool.hosts.get_mut(&host).is_some_and(|entry| {
                        let held = entry.ledger.hold_lost_capacity(
                            &id,
                            job.direct_lent_launch_cpus.as_deref().unwrap_or_default(),
                        );
                        if held
                            && entry.ledger.running().iter().any(|admission| {
                                admission.id == id && admission.tests_pool.is_some()
                            })
                        {
                            entry.available = false;
                        }
                        held
                    });
                if job.host_lost_cpu_hold {
                    job.fault = Some(HELD_CPU_REASON.into());
                }
                job.phase = Phase::Ended;
                if let Some(attempt) = &mut job.attempt {
                    attempt.scratch_dir = None;
                }
                job.outcome = Some(Outcome::Error(loss_message(
                    job,
                    &host,
                    action,
                    losses,
                    pool.placement_lease.max_losses,
                )));
                job.ended_ms = Some(now.as_millis());
                ended.push(job.id.clone());
            }
        }
        for id in &ended {
            let job = &self.state.jobs[id];
            if !job.host_lost_cpu_hold && !self.state.retains_lost_load_hold(job) {
                self.state.finish(&JobId::new(id));
            }
        }
        if changed {
            self.store.save_as(&self.state, "contact")?;
        }
        if !ended.is_empty() {
            self.publish_settlement();
            self.drop_ended_inputs();
        }
        Ok(())
    }
}
