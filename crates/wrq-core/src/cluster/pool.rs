//! Global queue and pure placement. Load and volume margin use thousandths of host capacity.
#![allow(missing_docs, reason = "pool records are documented together here")]
mod contact;
mod hosts;
mod lifecycle;
mod placement;
mod queue;
mod waiting;

use crate::{
    Admission, HostChange, HostContact, HostEvent, HostState, JobId, JobKind, JobRequest, Ledger,
    PoolAccept, QueueHold, Side, SubmitError,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One configured host and its current reservations. `name` is its resource label; `context`
/// and `container` are its Docker exec address. `platform` and `kinds` constrain placement,
/// `ledger` owns capacity, `volumes` holds source/key identities, and `available` requires contact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolHost {
    pub name: String,
    pub context: String,
    pub container: String,
    pub platform: String,
    pub kinds: Vec<JobKind>,
    /// Additional restrictions on placement; absent keeps the existing eligibility rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<PoolAccept>,
    pub ledger: Ledger,
    pub volumes: BTreeSet<String>,
    pub available: bool,
}

impl PoolHost {
    /// Greater of reserved CPU and usable-memory fractions, in thousandths.
    pub fn load(&self) -> u64 {
        let config = self.ledger.config();
        let cpus = config.home(Side::Tla).len() + config.home(Side::General).len();
        let held_cpus: usize = self.ledger.running().iter().map(Admission::cpu_count).sum();
        let held_memory = self.ledger.held_memory_mib();
        fraction(held_cpus as u64, cpus as u64)
            .max(fraction(held_memory, config.usable_memory_mib()))
    }

    /// Job-aware placement score (lower is better).
    ///
    /// - Container/CI jobs spread across hosts by general-side CPU pressure (ignoring TLA load
    ///   and using counted demand when history admission is enabled) maxed with memory pressure.
    /// - Exclusive jobs (TLA/Quint) pack with best-fit onto the smallest contiguous free TLA run
    ///   that holds the job, preserving large contiguous runs on other hosts.
    #[must_use]
    pub fn score_for(&self, job: &PoolJob) -> (u64, u64) {
        let config = self.ledger.config();
        let mem_pressure = fraction(self.ledger.held_memory_mib(), config.usable_memory_mib());
        match job.request.kind {
            JobKind::Container => {
                let cpu_pressure = self.ledger.general_cpu_pressure();
                (cpu_pressure.max(mem_pressure), mem_pressure)
            }
            JobKind::Tla | JobKind::Quint => {
                let needed = job
                    .request
                    .cpus
                    .or_else(|| job.request.size.map(|size| config.size(size).cpus))
                    .unwrap_or(1) as usize;
                let runs = self.ledger.free_runs(Side::Tla);
                let best_fit_run = runs
                    .iter()
                    .copied()
                    .find(|&run| run >= needed)
                    .unwrap_or(usize::MAX);
                let tla_pressure = self.ledger.tla_cpu_pressure();
                (best_fit_run as u64, tla_pressure.max(mem_pressure))
            }
        }
    }

    fn eligible(&self, job: &PoolJob) -> bool {
        self.matches_host(job)
            && self
                .accept
                .as_ref()
                .is_none_or(|accept| accept.exclusion(job).is_none())
    }

    fn accept_exclusion(&self, job: &PoolJob) -> Option<String> {
        let rule = self.accept.as_ref()?.exclusion(job)?;
        if rule == "accept.repositories" {
            if let Some(forge) = job.source.as_ref().and_then(|source| source.forge.as_ref()) {
                if let Some(name) = &forge.forge_name {
                    return Some(format!(
                        "not accepted by {rule} (forge {name:?}, repository {:?})",
                        forge.repository
                    ));
                }
            }
        }
        Some(format!("not accepted by {rule}"))
    }

    fn matches_host(&self, job: &PoolJob) -> bool {
        self.kinds.contains(&job.request.kind)
            && (!job.requires_privileged || self.ledger.config().allow_privileged)
            && job.pinned.as_ref().is_none_or(|host| host == &self.name)
            && (job.request.kind != JobKind::Container
                || job
                    .platforms
                    .as_ref()
                    .is_none_or(|platforms| platforms.contains(&self.platform)))
    }

    fn exclusion(&self, job: &PoolJob) -> Option<String> {
        if let Some(pinned) = &job.pinned {
            if pinned != &self.name {
                return Some(format!("pinned to {pinned}"));
            }
        }
        if !self.kinds.contains(&job.request.kind) {
            return Some("kind not supported".into());
        }
        if job.request.kind == JobKind::Container
            && job
                .platforms
                .as_ref()
                .is_some_and(|p| !p.contains(&self.platform))
        {
            return Some(format!("platform {} not supported", self.platform));
        }
        if job.requires_privileged && !self.ledger.config().allow_privileged {
            return Some("host allow_privileged = true required".into());
        }
        if let Some(reason) = self.accept_exclusion(job) {
            return Some(reason);
        }
        if let Err(error) = job.check_capacity(&self.ledger) {
            return Some(match error {
                SubmitError::NeverFits { field, .. } => field.into(),
                other => other.to_string(),
            });
        }
        if !self.available {
            return Some("runner unavailable".into());
        }
        None
    }

    /// Structural fit for submission, independent of accept lists and runner contact.
    fn suits(&self, job: &PoolJob) -> bool {
        self.matches_host(job) && job.check_capacity(&self.ledger).is_ok()
    }
}

#[cfg(test)]
#[path = "tests/pool_property_tests.rs"]
mod property_tests;

fn fraction(held: u64, capacity: u64) -> u64 {
    held.saturating_mul(1000)
        .checked_div(capacity)
        .unwrap_or(1000)
}

/// The recorded job source used at the pool boundary, without submitter labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolJobSource {
    /// Project recorded at intake.
    pub project: String,
    /// A direct submission's Git branch or detached commit, or a verified forge branch.
    pub branch: Option<String>,
    /// Repository identity supplied by the submitting client.
    pub repository: Option<String>,
    /// Forge source, absent for direct submissions.
    pub forge: Option<PoolForgeSource>,
}

/// The forge identity and metadata known for a CI job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolForgeSource {
    pub forge: String,
    /// Host config name, absent on older placement records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge_name: Option<String>,
    /// True when the forge supplied the job name rather than wrq assigning a fallback.
    #[serde(default)]
    pub job_named: bool,
    /// Repository from the forge lookup, or the polling scope's identity before lookup.
    pub repository: String,
    /// Verified run trigger login, if established by the forge.
    pub actor: Option<String>,
    pub event: Option<String>,
    pub r#ref: Option<String>,
}

/// A waiting job: its ledger `request`, optional supported `platforms`, source/key `volumes`,
/// and an optional `pinned` host for image preparation, a checkpoint or a host-local forge job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolJob {
    pub request: JobRequest,
    /// Job-file name, retained for host policy.
    #[serde(default)]
    pub name: Option<String>,
    /// Absent from older records saved before the pool retained the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PoolJobSource>,
    pub platforms: Option<Vec<String>>,
    pub volumes: BTreeSet<String>,
    pub pinned: Option<String>,
    #[serde(default)]
    pub requires_privileged: bool,
    /// The memory for tmpfs, on top of the container job's declaration, in MiB.
    #[serde(default)]
    pub tmpfs_mib: u64,
    /// Engine log ceiling charged to the host reserve, in MiB.
    #[serde(default)]
    pub log_reserve_mib: u64,
    /// Forgejo CI can use a host's lent pool only when that host opts in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ci: bool,
}

impl PoolJob {
    fn queue_policy(&self) -> crate::ledger::QueuePolicy<'_> {
        crate::ledger::QueuePolicy {
            name: self.name.as_deref(),
            ci: self.ci,
            tmpfs_mib: self.tmpfs_mib,
            log_reserve_mib: self.log_reserve_mib,
        }
    }

    fn check_capacity(&self, ledger: &Ledger) -> Result<(), SubmitError> {
        ledger.check_capacity(&self.request, self.queue_policy())
    }

    fn submit_to(
        &self,
        ledger: &mut Ledger,
        first: bool,
        critical: bool,
    ) -> Result<(), SubmitError> {
        ledger.submit_inner(self.request.clone(), self.queue_policy(), first)?;
        if critical {
            ledger.mark_critical(&self.request.id);
        }
        Ok(())
    }
}

/// Timing of placement leases, set in the coordinator's pool configuration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlacementLeasePolicy {
    /// Length of an issued lease in seconds.
    #[serde(rename = "lease", with = "crate::duration_text::seconds")]
    pub lease_secs: u64,
    /// Time between renewal grants in seconds.
    #[serde(rename = "renew", with = "crate::duration_text::seconds")]
    pub renew_secs: u64,
    /// Time after the last issued deadline before the coordinator can take the job back.
    #[serde(rename = "grace", with = "crate::duration_text::seconds")]
    pub grace_secs: u64,
    /// End an opted-in job on this many fenced losses, including its initial loss.
    pub max_losses: u64,
}

impl Default for PlacementLeasePolicy {
    fn default() -> Self {
        Self {
            lease_secs: 60,
            renew_secs: 15,
            grace_secs: 90,
            max_losses: 3,
        }
    }
}

/// The owner and deadline required to clean a fenced placement after requeue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetiredPlacement {
    /// Host retaining the old attempt's reservation.
    pub host: String,
    /// Runner instance bound to the preparation or execution grant.
    pub instance: String,
    /// Preparation or execution deadline, in Unix milliseconds.
    pub deadline_ms: u64,
}

impl RetiredPlacement {
    pub(crate) fn reservation(attempt: &str) -> JobId {
        JobId::new(format!("!lost:{attempt}"))
    }
}

/// One global waiting queue and per-host reservations, with a volume preference margin in
/// thousandths of capacity. Waiting jobs occur only in the global queue, never host ledgers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pool {
    pub hosts: BTreeMap<String, PoolHost>,
    pub volume_margin: u64,
    /// Lease timing for capable pool members.
    #[serde(skip)]
    pub placement_lease: PlacementLeasePolicy,
    /// Old attempts awaiting cleanup, keyed by attempt identity rather than job id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub retired_placements: BTreeMap<String, RetiredPlacement>,
    waiting: Vec<PoolJob>,
    /// Placement inputs retained until a selected start is settled or refused.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_starts: BTreeMap<JobId, (PoolJob, bool)>,
    /// Stable FIFO keys spanning waiting jobs and selected admissions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fifo: BTreeMap<JobId, u64>,
    #[serde(default)]
    next_fifo: u64,
    #[serde(default)]
    first: BTreeSet<JobId>,
    /// Critical jobs bypass numeric priority, non-critical reservations, and skip-ahead.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    critical: BTreeSet<JobId>,
    /// Waiting jobs that admission skips until they are released.
    #[serde(default)]
    held: BTreeSet<JobId>,
    /// The hold of the whole queue: no host is given a job while it is set, whatever hosts join.
    #[serde(default, with = "crate::ledger::saved_queue_hold")]
    queue_hold: Option<QueueHold>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::ledger::saved_queue_hold"
    )]
    deploy_hold: Option<QueueHold>,
    /// Contact state per host; a host with no entry has not been observed yet and counts as up.
    #[serde(default)]
    contacts: BTreeMap<String, HostContact>,
    /// Hosts draining for scale-in or maintenance: they receive no new placements even when
    /// answering, while running attempts continue to completion.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    draining: BTreeSet<String>,
    /// Equal scores rotate from the host after the last choice in name order.
    #[serde(skip)]
    last_selected_host: String,
    /// Optional fleet update policy from `pool.toml`'s `[update]` section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<crate::UpdateConfig>,
    /// Last reported running version per host from `runner-info`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runner_versions: BTreeMap<String, String>,
}

/// A publication's ordered global queue and per-host ledger views.
pub struct PoolWaitingView<'a> {
    pool: &'a Pool,
    order: Vec<&'a PoolJob>,
    ledgers: BTreeMap<String, Ledger>,
    no_host_reasons: Vec<Option<String>>,
    holders: &'a [crate::HolderInfo],
}

impl PoolWaitingView<'_> {
    #[cfg(test)]
    pub(crate) fn waiting_name(&self, host: &str, id: &JobId) -> Option<&str> {
        self.ledgers.get(host)?.waiting_name(id)
    }

    /// Estimate the indexed waiting job on an eligible host, using supplied holder history.
    #[must_use]
    pub fn expected_start(
        &self,
        host: &str,
        index: usize,
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::StartEstimate> {
        let job = *self.order.get(index)?;
        let ledger = self.ledgers.get(host)?;
        let estimate = ledger.expected_start(&job.request.id, timings)?;
        if self.pool.queue_hold().is_some() {
            Some(crate::StartEstimate::Unavailable {
                reason: "queue held".into(),
            })
        } else {
            Some(estimate)
        }
    }

    /// Engine log reserve blocker from the host's waiting ledger.
    pub fn log_reserve_wait(&self, host: &str, id: &JobId) -> Option<String> {
        self.pool.queue_hold().is_none().then_some(())?;
        self.ledgers.get(host)?.log_reserve_wait(id)
    }

    /// Why no host can currently serve the indexed job, or none if one can.
    #[must_use]
    pub fn no_host_reason(&self, index: usize) -> Option<String> {
        self.no_host_reasons.get(index)?.clone()
    }

    /// Resource numbers and first-position estimate for the indexed job on an eligible host.
    #[must_use]
    pub fn numbers_with_estimate(
        &self,
        host: &str,
        index: usize,
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::WaitingNumbers> {
        let mut numbers = self.numbers(host, index)?;
        numbers.estimate =
            self.expected_start(host, index, timings)
                .map(|result| crate::WaitingEstimate {
                    result,
                    interchangeable_cpus: true,
                    ignores_lending: true,
                    ignores_shares: true,
                    first_position_only: true,
                });
        Some(numbers)
    }

    /// Resource numbers for the indexed waiting job on an eligible host.
    #[must_use]
    pub fn numbers(&self, host: &str, index: usize) -> Option<crate::WaitingNumbers> {
        let job = *self.order.get(index)?;
        let mut result = self
            .ledgers
            .get(host)?
            .waiting_numbers(&job.request.id, self.holders)?;
        let priority = job
            .request
            .priority
            .unwrap_or_else(|| job.request.kind.default_priority());
        result.position = index + 1;
        result.total_waiting = self.order.len();
        result.higher_priority = self
            .order
            .iter()
            .take(index)
            .filter(|other| {
                other
                    .request
                    .priority
                    .unwrap_or_else(|| other.request.kind.default_priority())
                    > priority
            })
            .count();
        result.hold = self.pool.queue_hold().cloned();
        Some(result)
    }
}

/// Where a waiting job can go while some hosts do not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outlook {
    /// Hosts that are eligible and answering; the job is placed on one by the usual rules.
    Placeable(Vec<String>),
    /// No eligible host answers: the job stays queued, for this reason.
    Waits(String),
}

/// A chosen `host` and the concrete CPU/memory `admission` committed before execution.
#[derive(Debug, Clone)]
pub struct PoolAdmission {
    pub host: String,
    pub admission: Admission,
}

/// Invalid pool configuration or a job for which the pool has no eligible host.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct PoolError(String);

impl Pool {
    /// Create a nonempty pool with unique host names and a load margin for warm volumes.
    pub fn new(hosts: Vec<PoolHost>, volume_margin: u64) -> Result<Self, PoolError> {
        let mut entries = BTreeMap::new();
        let mut named_forges = BTreeSet::new();
        for host in hosts {
            if host.name.is_empty() || host.platform.is_empty() || entries.contains_key(&host.name)
            {
                return Err(PoolError(
                    "pool hosts need unique nonempty names and platforms".into(),
                ));
            }
            for forge_name in host
                .ledger
                .config()
                .github_forges()
                .map(|(name, _)| name)
                .chain(host.ledger.config().gitlab_forges().map(|(name, _)| name))
                .chain(host.ledger.config().gitea_forges().map(|(name, _)| name))
            {
                if !named_forges.insert(forge_name.to_owned()) {
                    return Err(PoolError(format!(
                        "duplicate forge name {forge_name:?} across pool hosts"
                    )));
                }
            }
            entries.insert(host.name.clone(), host);
        }
        if entries.is_empty() {
            return Err(PoolError("pool requires at least one host".into()));
        }
        Ok(Self {
            hosts: entries,
            volume_margin,
            placement_lease: PlacementLeasePolicy::default(),
            retired_placements: BTreeMap::new(),
            waiting: Vec::new(),
            pending_starts: BTreeMap::new(),
            fifo: BTreeMap::new(),
            next_fifo: 0,
            first: BTreeSet::new(),
            critical: BTreeSet::new(),
            held: BTreeSet::new(),
            queue_hold: None,
            deploy_hold: None,
            contacts: BTreeMap::new(),
            draining: BTreeSet::new(),
            last_selected_host: String::new(),
            update: None,
            runner_versions: BTreeMap::new(),
        })
    }

    /// Create an empty pool for dynamic runner self-registration over QUIC.
    pub fn empty(volume_margin: u64) -> Self {
        Self {
            hosts: BTreeMap::new(),
            volume_margin,
            placement_lease: PlacementLeasePolicy::default(),
            retired_placements: BTreeMap::new(),
            waiting: Vec::new(),
            pending_starts: BTreeMap::new(),
            fifo: BTreeMap::new(),
            next_fifo: 0,
            first: BTreeSet::new(),
            critical: BTreeSet::new(),
            held: BTreeSet::new(),
            queue_hold: None,
            deploy_hold: None,
            contacts: BTreeMap::new(),
            draining: BTreeSet::new(),
            last_selected_host: String::new(),
            update: None,
            runner_versions: BTreeMap::new(),
        }
    }

    /// Ledger job id used to reserve a steal placeholder's CPUs and memory on a local host.
    #[must_use]
    pub fn steal_placeholder_job_id(placeholder_id: &str) -> JobId {
        JobId::new(format!("steal:{placeholder_id}"))
    }

    /// Whether a queue hold is active or any non-held waiting local job can run on `host`.
    #[must_use]
    pub fn has_waiting_local_for_host(&self, host_name: &str) -> bool {
        if self.queue_hold().is_some() {
            return true;
        }
        let Some(host) = self.hosts.get(host_name) else {
            return true;
        };
        if host.ledger.queue_hold().is_some() || !host.ledger.waiting_ids().is_empty() {
            return true;
        }
        self.waiting
            .iter()
            .any(|job| !self.is_held(&job.request.id) && host.eligible(job))
    }

    /// Reserve CPUs and memory on `host_name`'s local ledger for a durable steal placeholder.
    ///
    /// Returns `None` if `host_name` is unavailable, draining, has waiting local jobs, does not
    /// match `(kind, platform)`, or lacks free capacity. Local admission respects the reservation.
    pub fn reserve_steal_placeholder(
        &mut self,
        host_name: &str,
        placeholder_id: &str,
        kind: JobKind,
        platform: &str,
        cpus: u32,
        memory_mib: u64,
    ) -> Option<Admission> {
        if !self.host_accepts_placements(host_name)
            || self.has_waiting_local_for_host(host_name)
            || cpus == 0
        {
            return None;
        }
        let host = self.hosts.get_mut(host_name)?;
        if host.platform != platform || !host.kinds.contains(&kind) {
            return None;
        }
        let job_id = Self::steal_placeholder_job_id(placeholder_id);
        let size = matches!(kind, JobKind::Tla | JobKind::Quint).then_some(crate::Size::Small);
        let request = JobRequest {
            id: job_id.clone(),
            kind,
            size,
            cpus: Some(cpus),
            memory_mib: Some(memory_mib),
            priority: None,
        };
        if host.ledger.submit(request).is_err() {
            return None;
        }
        if let Some(admission) = host.ledger.admit_matching(|id| id == &job_id) {
            Some(admission)
        } else {
            let _ = host.ledger.withdraw(&job_id);
            None
        }
    }

    /// Release a steal placeholder's CPU and memory reservation on `host_name`.
    pub fn release_steal_placeholder(&mut self, host_name: &str, placeholder_id: &str) -> bool {
        let Some(host) = self.hosts.get_mut(host_name) else {
            return false;
        };
        let job_id = Self::steal_placeholder_job_id(placeholder_id);
        host.ledger.finish(&job_id) || host.ledger.withdraw(&job_id)
    }

    /// Names of local hosts eligible to host a steal placeholder for `(kind, platform)` with no
    /// waiting local jobs needing them and enough currently free CPUs and memory.
    #[must_use]
    pub fn steal_eligible_hosts(
        &self,
        kind: JobKind,
        platform: &str,
        cpus: u32,
        memory_mib: u64,
    ) -> Vec<String> {
        self.hosts
            .values()
            .filter(|host| {
                if !self.host_accepts_placements(&host.name)
                    || self.has_waiting_local_for_host(&host.name)
                    || host.platform != platform
                    || !host.kinds.contains(&kind)
                    || host.ledger.disk_short().is_some()
                {
                    return false;
                }
                let config = host.ledger.config();
                let free_cpus = if matches!(kind, JobKind::Tla | JobKind::Quint) {
                    let tla_home = config.home(Side::Tla);
                    let busy_tla: BTreeSet<u32> = host
                        .ledger
                        .running()
                        .iter()
                        .flat_map(|a| a.cpus.iter().copied())
                        .filter(|cpu| tla_home.contains(cpu))
                        .collect();
                    u32::try_from(tla_home.len().saturating_sub(busy_tla.len())).unwrap_or(u32::MAX)
                } else {
                    let held_cpus: usize =
                        host.ledger.running().iter().map(Admission::cpu_count).sum();
                    let total_cpus =
                        config.home(Side::General).len() + config.home(Side::Tla).len();
                    u32::try_from(total_cpus.saturating_sub(held_cpus)).unwrap_or(u32::MAX)
                };
                let free_mem = config
                    .usable_memory_mib()
                    .saturating_sub(host.ledger.held_memory_mib());
                free_cpus >= cpus && free_mem >= memory_mib
            })
            .map(|host| host.name.clone())
            .collect()
    }
}
