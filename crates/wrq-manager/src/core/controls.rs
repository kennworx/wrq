//! Operator controls on a TLA or Quint job: pause at the next checkpoint, freeze, unfreeze, hold
//! and release. The decision and the ledger change commit before the reply; the service drives
//! the runner afterwards and compares what it observed with what is wanted here, so a restart or
//! a lost reply repeats the runner call and never needs a second request.
use crate::{Job, Manager, Request, Store};
use anyhow::{Context, Result};
use wrq_core::JobId;
use wrq_runner::Phase;

/// A control that the job's kind or state does not allow.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct ControlRefused(pub(crate) String);

pub(crate) fn refuse<T>(message: impl Into<String>) -> Result<T> {
    Err(ControlRefused(message.into()).into())
}

/// Refuse with `message` unless `holds`.
pub(crate) fn require(holds: bool, message: impl Into<String>) -> Result<()> {
    if holds {
        Ok(())
    } else {
        refuse(message)
    }
}

/// The one runner call that brings an active job's attempt closer to what the coordinator wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Stop it.
    Cancel,
    /// Pause (`true`) or unpause (`false`) its containers.
    Freeze(bool),
    /// Deliver the pause request to its supervisor.
    Pause,
    /// Only observe it.
    Poll,
}

impl Job {
    /// The next runner call for an active job, from what is wanted and what the runner last
    /// reported. Repeating a call is harmless, so a restart needs no record of the calls made.
    pub(crate) fn next_step(&self) -> Step {
        match &self.attempt {
            _ if self.phase == Phase::Stopping => Step::Cancel,
            Some(attempt) if attempt.frozen != self.frozen => Step::Freeze(self.frozen),
            Some(attempt) if self.pause_requested && !attempt.pause_requested => Step::Pause,
            _ => Step::Poll,
        }
    }

    /// What a held job waits for, as `status` and the waiting line show it: its release, and why
    /// it was held.
    pub(crate) fn hold_text(&self) -> Option<String> {
        self.held.as_ref().map(|reason| {
            if reason.is_empty() {
                "release (held)".to_owned()
            } else {
                format!("release (held: {reason})")
            }
        })
    }
}

impl<S: Store> Manager<S> {
    /// Execute `pause`, `freeze`, `unfreeze`, `hold` or `release`. A container job accepts only
    /// cancel and priority. Repeating a control whose effect is still in place is not an error,
    /// and neither is an unfreeze of a running job that is not frozen (a retry after it took
    /// effect). A control the job's state no longer allows is refused: a pause after the job has
    /// paused or ended, a freeze or unfreeze of a queued job, a hold of a running one.
    pub(crate) fn control(&mut self, request: &Request) -> Result<Job> {
        let verb = request.verb.as_str();
        let id = request.id.as_ref().context("a control requires a job id")?;
        let job = self.state.jobs.get(id).context("unknown job id")?;
        if job.tla.is_none() {
            return refuse(format!(
                "{verb} is refused: a container job accepts only cancel and priority"
            ));
        }
        let key = JobId::new(id);
        match (verb, job.phase) {
            ("hold", Phase::Queued) => {
                self.state.hold(&key, true);
                let job = self.state.jobs.get_mut(id).context("unknown job id")?;
                job.held = Some(request.reason.clone().unwrap_or_default());
            }
            ("release", Phase::Queued) => {
                self.state.hold(&key, false);
                self.state.jobs.get_mut(id).context("unknown job id")?.held = None;
            }
            ("freeze", Phase::Running) => {
                self.state.freeze(&key, true);
                self.state
                    .jobs
                    .get_mut(id)
                    .context("unknown job id")?
                    .frozen = true;
            }
            ("unfreeze", Phase::Running) if job.frozen => {
                self.state.freeze(&key, false);
            }
            ("pause", Phase::Running) => {
                self.state
                    .jobs
                    .get_mut(id)
                    .context("unknown job id")?
                    .pause_requested = true;
            }
            ("hold" | "release", _) => return refuse(format!("only a queued job can {verb}")),
            // A retry of an unfreeze that already took effect.
            ("unfreeze", Phase::Running) => {}
            ("freeze" | "unfreeze" | "pause", _) => {
                return refuse(format!("only a running job can {verb}"))
            }
            _ => anyhow::bail!("unknown vm verb {verb}"),
        }
        Ok(self.state.jobs.get(id).context("unknown job id")?.clone())
    }

    /// Execute `queue-hold` or `queue-release` on the whole queue, and return the hold in force
    /// afterwards. Holding a held queue keeps the first hold's time and reason; releasing a free
    /// queue is no error, so a retry after a lost reply is harmless.
    pub(crate) fn control_queue(
        &mut self,
        request: &Request,
        now: u64,
    ) -> Option<&wrq_core::QueueHold> {
        if request.verb != "queue-hold" {
            self.state.set_queue_hold(None);
        } else if self.state.queue_hold().is_none() {
            self.state.set_queue_hold(Some(wrq_core::QueueHold {
                since: wrq_core::UnixMillis::from_millis(now),
                reason: request.reason.clone().unwrap_or_default(),
            }));
        }
        self.state.queue_hold()
    }

    /// The answer to `queue-status`: the hold in force and what a restart waits for. It changes
    /// nothing, so it is answered without a copy of the state and without a save.
    pub(crate) fn queue_status(&self, request: &Request, now: u64) -> Result<crate::Response> {
        let order = self.state.waiting_ids();
        let head = order.first();
        Ok(crate::Response {
            version: request.version,
            queue_hold: self.state.queue_hold().cloned(),
            progress: crate::deploy_hold::note(
                self.state.queue_hold(),
                self.state.ledger.deploy_hold_limit_minutes,
                now,
            ),
            drain: Some(self.state.drain_view(now)?),
            head_waiting: head
                .and_then(|id| crate::client_waiting::head_waiting(id, &self.client_waiting(now))),
            head_memory_split: head.and_then(|id| {
                crate::model::queued_memory_split(&self.state.ledger, self.state.pool.as_ref(), id)
            }),
            elastic_targets: self.evaluate_elastic_dry_run(now),
            ..crate::Response::default()
        })
    }

    /// Give the CPUs back to the frozen jobs that asked to run again and whose CPU ids are free;
    /// how many it thawed.
    pub(crate) fn thaw(&mut self) -> usize {
        let ready = self.state.thaw_ready();
        for id in &ready {
            if let Some(job) = self.state.jobs.get_mut(&id.to_string()) {
                job.frozen = false;
            }
        }
        ready.len()
    }
}
