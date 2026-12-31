//! Manager-side dry-run evaluation and daily host-hour accounting for `[[elastic]]` groups.
//!
//! Computes desired elastic group sizes via [`wrq_core::size_elastic_group`] without issuing any
//! cloud provider calls, tracks per-host idle windows and UTC-day host-millisecond usage, and
//! formats dry-run targets for `wrq queue status`, `GET /api/v1/status`, and operator logs.

use crate::{
    enrollment::{ElasticHostPhase, EnrolledHosts},
    jobs::Jobs,
    peer_owner::PeerOwnerState,
    pool_config::{ElasticGroupConfig, SpillDestination},
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use wrq_api::types::ElasticGroupTarget;
use wrq_core::{
    size_elastic_group, ElasticDemandJob, ElasticGroupPolicy, ElasticGroupSnapshot, HostConfig,
    Pool, UnixMillis,
};

const MS_PER_SEC: u64 = 1_000;
const MS_PER_DAY: u64 = 86_400_000;
const MS_PER_HOUR_F64: f64 = 3_600_000.0;

/// Tracks elastic group configs, idle durations, and daily host-milliseconds for dry-run sizing.
#[derive(Debug, Default)]
pub(crate) struct ElasticDryRunTracker {
    groups: Vec<ElasticGroupConfig>,
    live_groups: BTreeSet<String>,
    spill_order: Vec<SpillDestination>,
    idle_since: BTreeMap<String, UnixMillis>,
    daily_host_ms: BTreeMap<String, (u64, u64)>,
    last_sample: Option<UnixMillis>,
    last_logged: BTreeMap<String, (u32, String)>,
}

impl ElasticDryRunTracker {
    /// Configure the active `[[elastic]]` groups for sizing evaluation.
    pub(crate) fn set_groups(&mut self, groups: Vec<ElasticGroupConfig>) {
        self.groups = groups;
    }

    /// Configure the pool's `spill_order` governing whether waiting jobs spill to elastic groups.
    pub(crate) fn set_spill_order(&mut self, spill_order: Vec<SpillDestination>) {
        self.spill_order = spill_order;
    }

    fn elastic_spill_enabled(&self) -> bool {
        self.spill_order.is_empty() || self.spill_order.contains(&SpillDestination::Elastic)
    }

    /// Return the configured `[[elastic]]` groups.
    #[must_use]
    pub(crate) fn groups(&self) -> &[ElasticGroupConfig] {
        &self.groups
    }

    /// Record which `[[elastic]]` groups have a live cloud provider attached (`dry_run = false`).
    pub(crate) fn set_live_groups(&mut self, live: BTreeSet<String>) {
        self.live_groups = live;
    }

    /// Return `Serving` hosts in `group` eligible to drain, ordered longest-idle first (tie-broken
    /// by host name). When `force_cap_shrink` is true (`max_hosts` cap shrink), remaining `Serving`
    /// hosts below `idle_secs` or busy are appended deterministically so the group can shrink to cap.
    #[must_use]
    pub(crate) fn drain_candidates(
        &self,
        group: &str,
        enrolled: &EnrolledHosts,
        idle_secs: u64,
        force_cap_shrink: bool,
        now_ms: u64,
    ) -> Vec<String> {
        let now = UnixMillis::from_millis(now_ms);
        let idle_threshold = Duration::from_secs(idle_secs);
        let mut idle_past = Vec::new();
        let mut rest = Vec::new();
        for h in enrolled
            .hosts
            .values()
            .filter(|h| h.group == group && h.effective_phase() == ElasticHostPhase::Serving)
        {
            if let Some(&since) = self.idle_since.get(&h.host) {
                if now.saturating_duration_since(since) >= idle_threshold {
                    idle_past.push((since, h.host.clone()));
                } else if force_cap_shrink {
                    rest.push((since, h.host.clone()));
                }
            } else if force_cap_shrink {
                rest.push((UnixMillis::from_millis(u64::MAX), h.host.clone()));
            }
        }
        idle_past.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        rest.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        idle_past
            .into_iter()
            .chain(rest)
            .map(|(_, host)| host)
            .collect()
    }

    /// Update per-host idle timestamps and UTC-day host-millisecond accounting at `now_ms`.
    pub(crate) fn record_tick(
        &mut self,
        enrolled: &EnrolledHosts,
        host_active: impl Fn(&str) -> bool,
        now_ms: u64,
    ) {
        if self.groups.is_empty() {
            return;
        }
        let now = UnixMillis::from_millis(now_ms);
        let today = utc_day(now);
        let today_start = UnixMillis::from_millis(today.saturating_mul(MS_PER_DAY));
        if let Some(prev) = self.last_sample {
            if now >= prev {
                let elapsed = now.saturating_duration_since(prev.max(today_start));
                let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                for group in &self.groups {
                    let billed_hosts = enrolled
                        .hosts
                        .values()
                        .filter(|h| {
                            h.group == group.name
                                && matches!(
                                    h.effective_phase(),
                                    ElasticHostPhase::Serving
                                        | ElasticHostPhase::Draining
                                        | ElasticHostPhase::Removable
                                )
                        })
                        .count() as u64;
                    let entry = self
                        .daily_host_ms
                        .entry(group.name.clone())
                        .or_insert((today, 0));
                    if today > entry.0 {
                        *entry = (today, 0);
                    }
                    entry.1 = entry
                        .1
                        .saturating_add(elapsed_ms.saturating_mul(billed_hosts));
                }
                self.last_sample = Some(now);
            }
        } else {
            self.last_sample = Some(now);
        }

        self.idle_since.retain(|host, _| {
            enrolled
                .hosts
                .get(host)
                .is_some_and(|h| h.effective_phase() == ElasticHostPhase::Serving)
        });
        for record in enrolled.hosts.values() {
            if record.effective_phase() != ElasticHostPhase::Serving {
                continue;
            }
            if host_active(&record.host) {
                self.idle_since.remove(&record.host);
            } else {
                self.idle_since.entry(record.host.clone()).or_insert(now);
            }
        }
    }

    /// Evaluate dry-run sizing targets for all configured `[[elastic]]` groups at `now_ms`.
    #[must_use]
    pub(crate) fn evaluate(
        &self,
        pool: Option<&Pool>,
        jobs: &Jobs,
        enrolled: &EnrolledHosts,
        peer_owner: &PeerOwnerState,
        now_ms: u64,
    ) -> Vec<ElasticGroupTarget> {
        if self.groups.is_empty() {
            return Vec::new();
        }
        let now = UnixMillis::from_millis(now_ms);
        let today = utc_day(now);
        self.groups
            .iter()
            .map(|group| {
                let waiting = if self.elastic_spill_enabled() {
                    collect_waiting_demand(pool, jobs, peer_owner, &group.host_template, now)
                } else {
                    Vec::new()
                };
                let policy = ElasticGroupPolicy::from_host_config(
                    group.min_hosts,
                    group.max_hosts,
                    group.scale_out_after_secs,
                    group.idle_secs,
                    group.max_host_hours_per_day,
                    group.platform.clone(),
                    group.kinds.clone(),
                    &group.host_template,
                );
                let mut serving_hosts = 0u32;
                let mut draining_hosts = 0u32;
                let mut idle_hosts_past_threshold = 0u32;
                let idle_threshold = Duration::from_secs(group.idle_secs);
                for record in enrolled.hosts.values().filter(|h| h.group == group.name) {
                    match record.effective_phase() {
                        ElasticHostPhase::Serving => {
                            serving_hosts = serving_hosts.saturating_add(1);
                            if let Some(&since) = self.idle_since.get(&record.host) {
                                if now.saturating_duration_since(since) >= idle_threshold {
                                    idle_hosts_past_threshold =
                                        idle_hosts_past_threshold.saturating_add(1);
                                }
                            }
                        }
                        ElasticHostPhase::Draining => {
                            draining_hosts = draining_hosts.saturating_add(1);
                        }
                        ElasticHostPhase::Removable
                        | ElasticHostPhase::Lost
                        | ElasticHostPhase::Departed => {}
                    }
                }
                let host_ms_used_today = self
                    .daily_host_ms
                    .get(&group.name)
                    .filter(|(day, _)| *day == today)
                    .map_or(0, |(_, ms)| *ms);
                let snapshot = ElasticGroupSnapshot {
                    serving_hosts,
                    idle_hosts_past_threshold,
                    host_seconds_used_today: host_ms_used_today / MS_PER_SEC,
                };
                let decision = size_elastic_group(&policy, &snapshot, &waiting);
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "daily host-ms display hours need only display precision"
                )]
                let host_hours_used_today = (host_ms_used_today as f64) / MS_PER_HOUR_F64;
                ElasticGroupTarget {
                    group: group.name.clone(),
                    serving_hosts,
                    draining_hosts,
                    desired_hosts: decision.desired_hosts,
                    min_hosts: group.min_hosts,
                    max_hosts: group.max_hosts,
                    unmet_jobs: decision.unmet_jobs,
                    host_hours_used_today,
                    max_host_hours_per_day: group.max_host_hours_per_day,
                    spending_cap_reached: decision.spending_cap_reached,
                    dry_run: !self.live_groups.contains(&group.name),
                    reason: decision.reason.as_str().to_owned(),
                }
            })
            .collect()
    }

    /// Emit a concise stderr log line whenever a group's target or reason changes.
    pub(crate) fn log_changes(&mut self, targets: &[ElasticGroupTarget]) {
        for target in targets {
            let key = (target.desired_hosts, target.reason.clone());
            if self.last_logged.get(&target.group) != Some(&key) {
                let mode = if target.dry_run {
                    "elastic dry-run"
                } else {
                    "elastic"
                };
                eprintln!(
                    "wrq: {mode} group={} desired={} (serving={}, draining={}, unmet={}, {:.2}/{}h, {})",
                    target.group,
                    target.desired_hosts,
                    target.serving_hosts,
                    target.draining_hosts,
                    target.unmet_jobs,
                    target.host_hours_used_today,
                    target.max_host_hours_per_day,
                    target.reason,
                );
                self.last_logged.insert(target.group.clone(), key);
            }
        }
    }
}

fn utc_day(now: UnixMillis) -> u64 {
    now.as_millis() / MS_PER_DAY
}

fn collect_waiting_demand(
    pool: Option<&Pool>,
    jobs: &Jobs,
    peer_owner: &PeerOwnerState,
    template: &HostConfig,
    now: UnixMillis,
) -> Vec<ElasticDemandJob> {
    let Some(pool) = pool.filter(|pool| pool.queue_hold().is_none()) else {
        return Vec::new();
    };
    pool.waiting_jobs()
        .iter()
        .filter(|entry| {
            !pool.is_held(&entry.request.id)
                && !peer_owner.is_peer_working(&entry.request.id.to_string())
        })
        .map(|entry| {
            let id = entry.request.id.to_string();
            let wait = jobs.get(&id).map_or(Duration::ZERO, |job| {
                now.saturating_duration_since(UnixMillis::from_millis(job.submitted_ms))
            });
            let cpus = entry.request.cpus.unwrap_or_else(|| {
                entry
                    .request
                    .size
                    .map_or(1, |size| template.size(size).cpus)
            });
            let base_memory_mib = entry.request.memory_mib.unwrap_or_else(|| {
                entry
                    .request
                    .size
                    .map_or(0, |size| template.size(size).memory_mib)
            });
            // `tmpfs_mib` is charged against `usable_memory_mib`; `log_reserve_mib` is charged
            // against `reserve_memory_mib` (not usable memory).
            let memory_mib = base_memory_mib.saturating_add(entry.tmpfs_mib);
            ElasticDemandJob {
                kind: entry.request.kind,
                platforms: entry.platforms.clone(),
                cpus,
                memory_mib,
                requires_privileged: entry.requires_privileged,
                pinned: entry.pinned.is_some(),
                wait_secs: wait.as_secs(),
            }
        })
        .collect()
}
