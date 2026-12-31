//! The issued deadline is durable; an acknowledged deadline only authorizes another renewal.
use crate::{
    db_records::Stored,
    runner_transport::{PlacementGrant, RunnerReply, RunnerRequest, PLACEMENT_LAUNCH},
    Job,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use wrq_core::{HostState, JobAction, JobContact, PlacementLeasePolicy, UnixMillis};

const CLOCK_ERROR: Duration = Duration::from_secs(5);
// Last millisecond encodable in a runner grant's four-digit UTC year.
pub(crate) const MAX_GRANT_DEADLINE: UnixMillis = UnixMillis::from_millis(253_402_300_799_999);
// Execution can cover the normal stop, but not settlement log capture and cleanup.
pub(crate) const TIMEOUT_STOP_WINDOW_SECS: u64 = 30;

pub(crate) fn timeout_stop_deadline(timeout_at: u64) -> u64 {
    after(timeout_at, Duration::from_secs(TIMEOUT_STOP_WINDOW_SECS)).as_millis()
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Preparation {
    pub(crate) instance: String,
    pub(crate) until_ms: u64,
    #[serde(skip)]
    pub(crate) ready: bool,
}

impl Preparation {
    pub(crate) fn new(instance: String, now: u64) -> Self {
        // Allow two transport windows for preparation, independent of the execution lease.
        Self {
            instance,
            until_ms: after(now, Duration::from_secs(1_200)).as_millis(),
            ready: false,
        }
    }

    pub(crate) fn expired(&self, now: u64) -> bool {
        UnixMillis::from_millis(now) >= after(self.until_ms, CLOCK_ERROR)
    }
}

/// An ungranted queued snapshot is not a start observation. Only a bound, durable
/// preparation can supply authorization readiness.
pub(crate) fn preparation_status(job: &Job, reply: &RunnerReply) -> Option<bool> {
    let owner = &job.placement_preparation.as_ref()?.instance;
    let attempt = reply.attempt.as_ref()?;
    (job.placement_lease.is_none()
        && attempt.phase == wrq_runner::Phase::Queued
        && attempt.id == job.attempt_id()
        && Some(&attempt.host) == job.host.as_ref())
    .then(|| {
        reply.placement_prepared
            && reply.placement_deadline_ms.is_none()
            && reply.host == job.host
            && reply.instance.as_ref() == Some(owner)
    })
}

pub(crate) fn observed_deadline(job: &Job, reply: &RunnerReply, now: u64) -> Result<Option<u64>> {
    let Some(issued) = &job.placement_lease else {
        return Ok(None);
    };
    if reply.placement_deadline_ms.is_none()
        && reply.placement_stop_ms.is_none()
        && reply.instance.as_ref() == Some(&issued.grant.instance)
        && reply
            .attempt
            .as_ref()
            .is_some_and(wrq_runner::Runner::placement_cancelled_before_launch)
    {
        // The durable terminal snapshot fences any delayed launch. The caller still checks its host
        // and attempt identity; this reply does not acknowledge an execution grant.
        return Ok(None);
    }
    let settling = reply
        .attempt
        .as_ref()
        .is_some_and(|attempt| attempt.phase == wrq_runner::Phase::Ended);
    issued.report(reply, now, settling).map(Some)
}

/// A stopped leased attempt can change its label without acknowledging a grant or settling.
pub(crate) fn cleanup_visible(job: &Job, reply: &RunnerReply, attempt: &str, now: u64) -> bool {
    !job.cleaning_up
        && matches!(
            job.phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
        )
        && job.host.is_some()
        && reply.host == job.host
        && reply.attempt.is_none()
        && attempt == job.attempt_id()
        && job
            .placement_lease
            .as_ref()
            .is_some_and(|issued| issued.report(reply, now, true).is_ok())
}

pub(crate) fn may_report_execution(job: &Job, attempt: &wrq_runner::Attempt) -> bool {
    job.placement_preparation.is_none()
        || job.placement_lease.is_some()
        || (attempt.phase == wrq_runner::Phase::Ended && attempt.started_ms == 0)
}

stored_record! {
    {#[derive(Clone)]}
    pub(crate) struct Issued as IssuedRecord : "Issued" {
        ~[serde(with = "crate::db_records")]
        pub(crate) grant: PlacementGrant,
        renew_at: UnixMillis,
        // After restart, first recover the actual deadline from the runner, not from the journal.
        #[serde(skip)]
        pub(crate) acknowledged: u64,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PlacementGrant")]
struct PlacementGrantRecord {
    instance: String,
    deadline_ms: u64,
}

impl Stored for PlacementGrant {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PlacementGrantRecord::serialize(self, serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        PlacementGrantRecord::deserialize(deserializer)
    }
}

/// Build an authorization only for the prepared owner, replaying a live issued grant as-is.
pub(crate) fn authorization(
    job: &Job,
    runner: Option<&String>,
    policy: PlacementLeasePolicy,
    now: u64,
) -> Option<(RunnerRequest, Issued)> {
    let preparation = job.placement_preparation.as_ref()?;
    if job.attempt.is_some() || runner != Some(&preparation.instance) {
        return None;
    }
    let issued = job.placement_lease.clone().or_else(|| {
        (preparation.ready && now < preparation.until_ms)
            .then(|| Issued::new(preparation.instance.clone(), policy, now))
    })?;
    if UnixMillis::from_millis(issued.grant.deadline_ms) > MAX_GRANT_DEADLINE
        || !issued.can_report(now)
    {
        return None;
    }
    let mut launch = RunnerRequest::new(PLACEMENT_LAUNCH, &job.attempt_id());
    launch.check_lent_create = job.checks_launch_settlement();
    launch.expected_host.clone_from(&job.host);
    launch.placement_grant = Some(issued.grant.clone());
    Some((launch, issued))
}

impl Issued {
    pub(crate) fn new(instance: String, policy: PlacementLeasePolicy, now: u64) -> Self {
        Self {
            grant: PlacementGrant {
                instance,
                deadline_ms: after(now, Duration::from_secs(policy.lease_secs)).as_millis(),
            },
            renew_at: after(now, Duration::from_secs(policy.renew_secs)),
            acknowledged: 0,
        }
    }

    pub(crate) fn can_report(&self, now: u64) -> bool {
        fresh(self.grant.deadline_ms, now)
    }

    // Reports use the runner's actual held deadline, not a later one that may be in flight.
    fn report(&self, reply: &RunnerReply, now: u64, settling: bool) -> Result<u64> {
        ensure!(
            reply.instance.as_ref() == Some(&self.grant.instance),
            "placement lease runner instance mismatch"
        );
        let deadline = reply.placement_deadline_ms.unwrap_or_default();
        ensure!(
            deadline != 0 && deadline <= self.grant.deadline_ms,
            "placement lease report deadline missing or not issued"
        );
        if settling {
            let stop = reply
                .placement_stop_ms
                .ok_or_else(|| anyhow::anyhow!("placement settlement requires a verified stop"))?;
            ensure!(
                stop < deadline
                    && UnixMillis::from_millis(stop) <= after(now, CLOCK_ERROR)
                    && fresh(
                        stop.saturating_add(wrq_runner::PLACEMENT_SETTLEMENT_MS),
                        now
                    ),
                "placement settlement stop proof or deadline invalid"
            );
        } else {
            ensure!(
                reply.placement_stop_ms.is_none() && fresh(deadline, now),
                "placement execution report expired or claimed a settlement"
            );
        }
        Ok(deadline)
    }

    pub(crate) fn renewal_deadline(
        &self,
        job: &Job,
        instance: Option<&String>,
        policy: PlacementLeasePolicy,
        now: u64,
    ) -> Option<u64> {
        let attempt = job.attempt.as_ref()?;
        let cap = attempt
            .started_at()
            .saturating_add(Duration::from_millis(attempt.timeout_ms?));
        let deadline = after(now, Duration::from_secs(policy.lease_secs))
            .as_millis()
            .min(timeout_stop_deadline(cap.as_millis()));
        (instance == Some(&self.grant.instance)
            && UnixMillis::from_millis(now) < cap
            && UnixMillis::from_millis(now) >= self.renew_at
            && fresh(self.acknowledged, now)
            && deadline > self.grant.deadline_ms
            && UnixMillis::from_millis(deadline) <= MAX_GRANT_DEADLINE)
            .then_some(deadline)
    }

    pub(crate) fn renew(
        &mut self,
        policy: PlacementLeasePolicy,
        request: &mut RunnerRequest,
        now: u64,
        deadline: u64,
    ) {
        self.grant.deadline_ms = deadline;
        self.renew_at = after(now, Duration::from_secs(policy.renew_secs));
        request.placement_grant = Some(self.grant.clone());
    }

    pub(crate) fn take_back_at(&self, policy: PlacementLeasePolicy) -> u64 {
        after(
            self.grant.deadline_ms,
            Duration::from_secs(policy.grace_secs),
        )
        .as_millis()
    }

    pub(crate) fn lost_contact(
        &self,
        contact: JobContact,
        host: HostState,
        now: u64,
    ) -> (JobContact, JobAction) {
        let since_ms = match host {
            HostState::Silent { since } | HostState::Down { since } => since.as_millis(),
            HostState::Up if now >= self.grant.deadline_ms => self.grant.deadline_ms,
            HostState::Up => return (contact, JobAction::Keep),
        };
        (
            JobContact::LostContact { since_ms },
            JobAction::MarkLostContact,
        )
    }
}

pub(crate) fn fenced_attempt_number(job: &Job) -> bool {
    job.attempt_number == 0 || (job.placement_successor && job.rerun_on_loss)
}

pub(crate) fn eligible(job: &Job, has_scratch: bool) -> bool {
    job.tla.is_none()
        && !job.is_ci()
        && fenced_attempt_number(job)
        && !job.id.starts_with(crate::version_build::PREFIX)
        && wrq_core::JobFile::parse_saved(&job.job_file).is_ok_and(|file| {
            file.job(&job.name).is_ok_and(|declared| {
                !declared.freeze
                    && !(has_scratch && declared.scratch)
                    && declared.outputs.is_empty()
                    && (!declared.tools || declared.image.is_none())
                    && preflight_or_legacy(job, &declared.compose)
            })
        })
}

fn preflight_or_legacy(job: &Job, compose: &std::path::Path) -> bool {
    let supported = crate::image_admission::placement_preflight_supported(&job.tree, compose);
    if !supported {
        eprintln!(
            "phase job={} name=placement_legacy reason=compose_preflight_requires_legacy_start",
            job.id
        );
    }
    supported
}

fn fresh(deadline: u64, now: u64) -> bool {
    UnixMillis::from_millis(deadline) > after(now, CLOCK_ERROR)
}

fn after(now: u64, duration: Duration) -> UnixMillis {
    UnixMillis::from_millis(now).saturating_add(duration)
}
