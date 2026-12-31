//! The deploy's bounded wait is enforced by the coordinator, even if the client disappears.
use crate::{Manager, Request, Response, Store};
use anyhow::{ensure, Context, Result};
use std::time::{Duration, Instant};
use wrq_core::{QueueHold, UnixMillis};
use wrq_runner::Phase;

/// A `failed` marker that excludes a candidate until its guarded switch execs.
pub(crate) const PENDING: &str = "deploy pending: ";

fn remaining(hold: &QueueHold, minutes: u64, now: UnixMillis) -> Duration {
    let limit = Duration::from_millis(minutes * 60_000);
    limit.saturating_sub(now.saturating_duration_since(hold.since))
}

pub(crate) fn note(hold: Option<&QueueHold>, minutes: Option<u64>, now: u64) -> String {
    match (hold, minutes) {
        (_, None) => String::new(),
        (None, Some(minutes)) => format!("queue hold expired after {minutes}m; queue released"),
        (Some(_), Some(0)) => "deploy hold limit: unlimited".into(),
        (Some(hold), Some(minutes)) => format!(
            "deploy hold limit: {minutes}m; {}s left",
            remaining(hold, minutes, UnixMillis::from_millis(now))
                .as_millis()
                .div_ceil(1000)
        ),
    }
}

impl<S: Store> Manager<S> {
    pub(crate) fn decide_deploy(&mut self, request: &Request, now: u64) -> Result<Response> {
        let mut reply = Response::default();
        match request.verb.as_str() {
            "deploy-hold" => reply.queue_hold = Some(self.hold_for_deploy(request, now)?),
            "deploy-reload" => self.check_deploy(request, now, &mut reply)?,
            "deploy-release" => {
                ensure!(
                    self.job_image_apply.strong_count() == 0,
                    "cannot release the queue during job image cleanup"
                );
                if self.owns_deploy_hold(request) {
                    self.state.set_queue_hold(None);
                }
            }
            verb => anyhow::bail!("unknown vm verb {verb}"),
        }
        Ok(reply)
    }

    fn hold_for_deploy(&mut self, request: &Request, now: u64) -> Result<QueueHold> {
        let minutes = request
            .hold_limit_minutes
            .context("deploy hold requires a limit")?;
        ensure!(
            minutes <= u64::MAX / 60_000,
            "deploy hold limit is too large"
        );
        let reason = request
            .reason
            .as_ref()
            .filter(|r| !r.is_empty())
            .context("deploy hold requires a reason")?;
        ensure!(
            self.state.queue_hold().is_none(),
            "queue already held; release it before deploying"
        );
        let hold = QueueHold {
            since: wrq_core::UnixMillis::from_millis(now),
            reason: reason.clone(),
        };
        if let Some(pool) = &mut self.state.pool {
            pool.hold_for_deploy(hold.clone());
        } else {
            self.state.ledger.hold_for_deploy(hold.clone());
        }
        self.state.ledger.deploy_hold_limit_minutes = Some(minutes);
        Ok(hold)
    }

    fn owns_deploy_hold(&self, request: &Request) -> bool {
        self.state.ledger.deploy_hold_limit_minutes.is_some()
            && self
                .state
                .queue_hold()
                .is_some_and(|hold| request.reason.as_ref() == Some(&hold.reason))
    }

    fn check_deploy(&mut self, request: &Request, now: u64, reply: &mut Response) -> Result<()> {
        let hold = self.state.queue_hold();
        let limit = self.state.ledger.deploy_hold_limit_minutes;
        if let (None, Some(_)) = (hold, limit) {
            anyhow::bail!(note(None, limit, now));
        }
        ensure!(
            self.owns_deploy_hold(request),
            "deploy no longer owns the queue hold"
        );
        if let (Some(hold), Some(minutes @ 1..)) = (hold, limit) {
            ensure!(
                !remaining(hold, minutes, UnixMillis::from_millis(now)).is_zero(),
                "{}",
                note(None, limit, now)
            );
        }
        let busy = self.recovering.is_some()
            || self
                .state
                .jobs
                .values()
                .any(|job| matches!(job.phase, Phase::Running | Phase::Stopping));
        if let Some(target) = &request.id {
            ensure!(!busy, "deploy queue is not drained");
            reply.switching_to =
                self.reload_with_target(Some(target), request.reason.as_deref())?;
        } else if busy {
            reply.progress = "waiting".into();
        }
        Ok(())
    }

    pub(crate) fn deploy_expired_after_validation(
        &self,
        now: u64,
        started: Option<Instant>,
    ) -> Option<(u64, u64)> {
        // Anchor elapsed time to the caller's clock, including a controlled test clock.
        let at = UnixMillis::from_millis(now).saturating_add(started?.elapsed());
        self.expired_deploy_limit(at)
            .map(|minutes| (at.as_millis(), minutes))
    }

    fn expired_deploy_limit(&self, now: UnixMillis) -> Option<u64> {
        let hold = self.state.queue_hold()?;
        let minutes = self.state.ledger.deploy_hold_limit_minutes?;
        (minutes > 0 && remaining(hold, minutes, now).is_zero()).then_some(minutes)
    }

    pub(crate) fn expire_deploy_hold(&mut self, now: u64) -> Result<()> {
        if let Some(minutes) = self.expired_deploy_limit(UnixMillis::from_millis(now)) {
            if self.switching_to.is_none() && self.job_image_apply.strong_count() == 0 {
                self.state.set_queue_hold(None);
                self.state.ledger.deploy_hold_limit_minutes = Some(minutes);
                self.save_now(now, "deploy-hold-expired")?;
            }
        }
        Ok(())
    }
}
