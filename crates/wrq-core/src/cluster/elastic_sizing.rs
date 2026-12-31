//! Pure demand and sizing policy for elastic host groups.
//!
//! Computes desired elastic group size from waiting unmet demand (past `scale_out_after_secs`),
//! `min_hosts`, `max_hosts`, idle hosts past `idle_secs`, and the daily `max_host_hours_per_day`
//! spending cap, with zero I/O or cloud provider calls.

use crate::{HostConfig, JobKind, Side};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Static sizing and eligibility policy for one `[[elastic]]` group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElasticGroupPolicy {
    /// Minimum desired serving hosts (clamped to `max_hosts`).
    pub min_hosts: u32,
    /// Maximum desired serving hosts.
    pub max_hosts: u32,
    /// Minimum queue wait time (seconds) before a waiting job counts as unmet elastic demand.
    pub scale_out_after_secs: u64,
    /// Idle duration (seconds) before an idle serving host becomes eligible for scale-in.
    pub idle_secs: u64,
    /// Daily spending cap in host-hours across this group.
    pub max_host_hours_per_day: u32,
    /// Target container platform (e.g. `"linux/amd64"`).
    pub platform: String,
    /// Allowed job kinds for hosts in this group.
    pub kinds: Vec<JobKind>,
    /// General-side CPU count of one `host_template` instance.
    pub template_general_cpus: u32,
    /// TLA-side CPU count of one `host_template` instance.
    pub template_tla_cpus: u32,
    /// Usable memory (MiB) of one `host_template` instance.
    pub template_usable_memory_mib: u64,
    /// Whether `host_template` allows privileged containers.
    pub template_allow_privileged: bool,
}

impl ElasticGroupPolicy {
    /// Build a sizing policy from a parsed `HostConfig` template and group bounds.
    #[must_use]
    #[expect(clippy::too_many_arguments, reason = "explicit group policy fields")]
    pub fn from_host_config(
        min_hosts: u32,
        max_hosts: u32,
        scale_out_after_secs: u64,
        idle_secs: u64,
        max_host_hours_per_day: u32,
        platform: String,
        kinds: Vec<JobKind>,
        template: &HostConfig,
    ) -> Self {
        Self {
            min_hosts,
            max_hosts,
            scale_out_after_secs,
            idle_secs,
            max_host_hours_per_day,
            platform,
            kinds,
            template_general_cpus: u32::try_from(template.home(Side::General).len())
                .unwrap_or(u32::MAX),
            template_tla_cpus: u32::try_from(template.home(Side::Tla).len()).unwrap_or(u32::MAX),
            template_usable_memory_mib: template.usable_memory_mib(),
            template_allow_privileged: template.allow_privileged,
        }
    }
}

/// Summary of one waiting job for elastic unmet-demand evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElasticDemandJob {
    /// Job kind (`Container`, `Tla`, or `Quint`).
    pub kind: JobKind,
    /// Declared container platforms, when applicable.
    pub platforms: Option<Vec<String>>,
    /// Required CPU count on the job's side.
    pub cpus: u32,
    /// Required memory in MiB.
    pub memory_mib: u64,
    /// Whether the job requires `allow_privileged = true`.
    pub requires_privileged: bool,
    /// Whether the job is pinned to a specific host (pinned jobs cannot spill to new elastic hosts).
    pub pinned: bool,
    /// Elapsed wait duration in seconds since submission.
    pub wait_secs: u64,
}

/// Current observed state of one elastic group at evaluation time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ElasticGroupSnapshot {
    /// Enrolled hosts currently in `Serving` phase.
    pub serving_hosts: u32,
    /// Serving hosts that have been idle with zero active work for at least `idle_secs`.
    pub idle_hosts_past_threshold: u32,
    /// Cumulative host-seconds consumed by this group in the current UTC day.
    pub host_seconds_used_today: u64,
}

/// Primary reason for the sizing decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElasticSizingReason {
    /// Scaling up to satisfy `min_hosts`.
    MinHosts,
    /// Scaling down because `serving_hosts` exceeds `max_hosts`.
    MaxHosts,
    /// Scaling up to cover waiting jobs past `scale_out_after_secs`.
    UnmetDemand,
    /// Scale-out blocked because `max_host_hours_per_day` has been reached.
    SpendingCap,
    /// Scaling down idle hosts that exceeded `idle_secs`.
    IdleScaleIn,
    /// Current serving count already matches desired size.
    Steady,
}

impl ElasticSizingReason {
    /// Stable wire and display identifier for this sizing reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MinHosts => "min_hosts",
            Self::MaxHosts => "max_hosts",
            Self::UnmetDemand => "unmet_demand",
            Self::SpendingCap => "spending_cap",
            Self::IdleScaleIn => "idle_scale_in",
            Self::Steady => "steady",
        }
    }
}

/// Pure output of [`size_elastic_group`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElasticSizingDecision {
    /// Desired serving host count for the group (clamped to `max_hosts`).
    pub desired_hosts: u32,
    /// Number of waiting jobs past `scale_out_after_secs` eligible for this group.
    pub unmet_jobs: u32,
    /// Additional `host_template` instances required to cover `unmet_jobs`.
    pub additional_hosts_needed: u32,
    /// Whether `host_seconds_used_today >= max_host_hours_per_day * 3600`.
    pub spending_cap_reached: bool,
    /// Primary reason explaining `desired_hosts`.
    pub reason: ElasticSizingReason,
}

fn job_counts_as_unmet_demand(policy: &ElasticGroupPolicy, job: &ElasticDemandJob) -> bool {
    if job.pinned
        || Duration::from_secs(job.wait_secs) < Duration::from_secs(policy.scale_out_after_secs)
        || !policy.kinds.contains(&job.kind)
        || (job.requires_privileged && !policy.template_allow_privileged)
    {
        return false;
    }
    if job.kind == JobKind::Container
        && job
            .platforms
            .as_ref()
            .is_some_and(|platforms| !platforms.contains(&policy.platform))
    {
        return false;
    }
    let side_cpus = match job.kind {
        JobKind::Container => policy.template_general_cpus,
        JobKind::Tla | JobKind::Quint => policy.template_tla_cpus,
    };
    side_cpus > 0 && job.cpus <= side_cpus && job.memory_mib <= policy.template_usable_memory_mib
}

const fn ceil_div(numerator: u64, denominator: u64) -> u64 {
    if numerator == 0 || denominator == 0 {
        return 0;
    }
    numerator.div_ceil(denominator)
}

/// Compute the desired serving host count for one elastic group.
#[must_use]
pub fn size_elastic_group(
    policy: &ElasticGroupPolicy,
    snapshot: &ElasticGroupSnapshot,
    waiting_jobs: &[ElasticDemandJob],
) -> ElasticSizingDecision {
    let min = policy.min_hosts.min(policy.max_hosts);
    let max = policy.max_hosts;
    let cap_secs = u64::from(policy.max_host_hours_per_day).saturating_mul(3600);
    let spending_cap_reached = snapshot.host_seconds_used_today >= cap_secs;

    let mut unmet_jobs: u32 = 0;
    let mut general_cpus: u64 = 0;
    let mut tla_cpus: u64 = 0;
    let mut memory_mib: u64 = 0;
    for job in waiting_jobs
        .iter()
        .filter(|job| job_counts_as_unmet_demand(policy, job))
    {
        unmet_jobs = unmet_jobs.saturating_add(1);
        match job.kind {
            JobKind::Container => general_cpus = general_cpus.saturating_add(u64::from(job.cpus)),
            JobKind::Tla | JobKind::Quint => {
                tla_cpus = tla_cpus.saturating_add(u64::from(job.cpus))
            }
        }
        memory_mib = memory_mib.saturating_add(job.memory_mib);
    }

    let additional_hosts_needed = if unmet_jobs == 0 {
        0
    } else {
        let by_general = ceil_div(general_cpus, u64::from(policy.template_general_cpus));
        let by_tla = ceil_div(tla_cpus, u64::from(policy.template_tla_cpus));
        let by_mem = ceil_div(memory_mib, policy.template_usable_memory_mib);
        u32::try_from(by_general.max(by_tla).max(by_mem).max(1)).unwrap_or(u32::MAX)
    };

    let current = snapshot.serving_hosts;
    let floor = if spending_cap_reached {
        min.min(current)
    } else {
        min
    };

    let (desired_hosts, reason) = if additional_hosts_needed > 0 {
        if current > max {
            (max, ElasticSizingReason::MaxHosts)
        } else if current == max {
            (max, ElasticSizingReason::Steady)
        } else if spending_cap_reached {
            (current, ElasticSizingReason::SpendingCap)
        } else {
            let target = current
                .saturating_add(additional_hosts_needed)
                .clamp(floor, max);
            (target, ElasticSizingReason::UnmetDemand)
        }
    } else {
        let shrunk = current.saturating_sub(snapshot.idle_hosts_past_threshold);
        let target = shrunk.clamp(floor, max);
        let reason = if target > current {
            ElasticSizingReason::MinHosts
        } else if target < current && current > max && shrunk >= max {
            ElasticSizingReason::MaxHosts
        } else if target < current {
            ElasticSizingReason::IdleScaleIn
        } else if current < min && spending_cap_reached {
            ElasticSizingReason::SpendingCap
        } else {
            ElasticSizingReason::Steady
        };
        (target, reason)
    };

    ElasticSizingDecision {
        desired_hosts,
        unmet_jobs,
        additional_hosts_needed,
        spending_cap_reached,
        reason,
    }
}
