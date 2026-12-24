//! Global queue and pure placement. Load and volume margin use thousandths of host capacity.
#![allow(missing_docs, reason = "pool records are documented together here")]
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
        if let Err(error) = job.submit_to(&mut self.ledger.empty_for_capacity(), false, false) {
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
        self.matches_host(job)
            && job
                .submit_to(&mut self.ledger.empty_for_capacity(), false, false)
                .is_ok()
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
/// and a `pinned` host for a previous model attempt or pending image readiness.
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
    fn submit_to(
        &self,
        ledger: &mut Ledger,
        first: bool,
        critical: bool,
    ) -> Result<(), SubmitError> {
        ledger.submit_inner(
            self.request.clone(),
            self.name.as_deref(),
            first,
            self.ci,
            self.tmpfs_mib,
            self.log_reserve_mib,
        )?;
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
    pub lease_secs: u64,
    /// Time between renewal grants in seconds.
    pub renew_secs: u64,
    /// Time after the last issued deadline before the coordinator can take the job back.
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
    #[serde(default)]
    queue_hold: Option<QueueHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deploy_hold: Option<QueueHold>,
    /// Contact state per host; a host with no entry has not been observed yet and counts as up.
    #[serde(default)]
    contacts: BTreeMap<String, HostContact>,
    /// Hosts draining for scale-in or maintenance: they receive no new placements even when
    /// answering, while running attempts continue to completion.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    draining: BTreeSet<String>,
    /// Rotating cursor for breaking equal-score placement ties across hosts.
    #[serde(skip)]
    tie_break: usize,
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
            tie_break: 0,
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
            tie_break: 0,
            update: None,
            runner_versions: BTreeMap::new(),
        }
    }

    /// Number of jobs currently running or starting across all hosts in the pool.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.hosts
            .values()
            .map(|host| host.ledger.running().len())
            .sum::<usize>()
            + self.pending_starts.len()
    }

    /// Mark `host` as draining: it stops receiving new placements even when answering, while
    /// running attempts finish normally. Returns false if `host` is not in the pool.
    pub fn start_drain(&mut self, host: &str) -> bool {
        if !self.hosts.contains_key(host) {
            return false;
        }
        self.draining.insert(host.to_owned());
        true
    }

    /// Cancel draining on `host` so it can accept new placements again when available.
    pub fn cancel_drain(&mut self, host: &str) -> bool {
        self.draining.remove(host)
    }

    /// Whether `host` is currently draining.
    #[must_use]
    pub fn is_draining(&self, host: &str) -> bool {
        self.draining.contains(host)
    }

    /// Whether `host` is present, available, and not draining.
    #[must_use]
    pub fn host_accepts_placements(&self, host: &str) -> bool {
        self.hosts
            .get(host)
            .is_some_and(|entry| entry.available && !self.draining.contains(host))
    }

    /// Whether `host` still owns active attempts, unsettled placements, or pinned model work.
    #[must_use]
    pub fn host_has_active_work(&self, host: &str) -> bool {
        let has_attempt = self.hosts.get(host).is_some_and(|entry| {
            !entry.ledger.running().is_empty() || entry.ledger.frozen().next().is_some()
        });
        let has_pending_pin = self
            .pending_starts
            .values()
            .any(|(job, _)| job.pinned.as_deref() == Some(host));
        let has_pinned_model = self.waiting.iter().any(|job| {
            job.request.kind != JobKind::Container && job.pinned.as_deref() == Some(host)
        });
        has_attempt || has_pending_pin || self.has_retired_placement(host) || has_pinned_model
    }

    /// Dynamically register a runner host, or update its config/availability on reconnect.
    pub fn register_or_update_host(&mut self, host: PoolHost) {
        if let Some(existing) = self.hosts.get_mut(&host.name) {
            existing.ledger.reload(host.ledger.config().clone());
            existing.platform = host.platform;
            existing.kinds = host.kinds;
            existing.available = true;
        } else {
            self.hosts.insert(host.name.clone(), host);
        }
    }

    /// Move an existing combined ledger's queue into a new pool without re-submitting it.
    /// The caller supplies the placement metadata and keeps the remaining reservations on
    /// the original host. Previously accepted jobs may wait for the new policy to permit them.
    ///
    /// # Errors
    /// Returns a description error; discard the partially converted pool and ledger in that case.
    pub fn import_combined_queue<E>(
        &mut self,
        ledger: &mut Ledger,
        mut describe: impl FnMut(&mut PoolJob) -> Result<(), E>,
    ) -> Result<(), E> {
        (self.queue_hold, self.deploy_hold) = ledger.take_queue_holds();
        for (mut job, first, held) in ledger.take_pool_queue() {
            describe(&mut job)?;
            if first {
                self.first.insert(job.request.id.clone());
            }
            if held {
                self.held.insert(job.request.id.clone());
            }
            self.waiting.push(job);
        }
        Ok(())
    }

    /// Enqueue a job that could fit at least one configured host. Refuse absent platforms in
    /// a mixed pool, and resolve an absent list to a one-platform pool's platform.
    pub fn submit(&mut self, mut job: PoolJob) -> Result<(), PoolError> {
        self.submission_hosts(&mut job)?;
        self.waiting.push(job);
        Ok(())
    }

    /// Validate structural fit and return candidate hosts for intake reservations. Accept lists
    /// are checked at placement so jobs can queue before forge metadata resolves.
    pub fn submission_hosts(&self, job: &mut PoolJob) -> Result<BTreeSet<String>, PoolError> {
        if job.requires_privileged
            && !self
                .hosts
                .values()
                .any(|host| host.ledger.config().allow_privileged)
        {
            return Err(PoolError(
                "privileged job requires host allow_privileged = true; no pool host allows it"
                    .into(),
            ));
        }
        let platforms: BTreeSet<_> = self
            .hosts
            .values()
            .map(|host| host.platform.clone())
            .collect();
        if job.request.kind == JobKind::Container && job.platforms.is_none() {
            if platforms.len() > 1 {
                return Err(PoolError(format!(
                    "job {}: platforms is required; pool platforms: {}",
                    job.request.id,
                    platforms.into_iter().collect::<Vec<_>>().join(", ")
                )));
            }
            job.platforms = Some(platforms.iter().cloned().collect());
        }
        if self
            .waiting
            .iter()
            .any(|other| other.request.id == job.request.id)
            || self.hosts.values().any(|host| {
                host.ledger.running().iter().any(|a| a.id == job.request.id)
                    || host.ledger.is_frozen(&job.request.id)
            })
        {
            return Err(PoolError(format!(
                "job {} is already in the pool",
                job.request.id
            )));
        }
        let hosts: BTreeSet<_> = self
            .hosts
            .iter()
            .filter(|(_, host)| host.suits(job))
            .map(|(name, _)| name.clone())
            .collect();
        if hosts.is_empty() {
            if job.tmpfs_mib != 0 {
                if let Some((host, error)) = self
                    .hosts
                    .values()
                    .filter(|host| host.matches_host(job))
                    .find_map(|host| {
                        job.submit_to(&mut host.ledger.empty_for_capacity(), false, false)
                            .err()
                            .map(|error| (&host.name, error))
                    })
                {
                    return Err(PoolError(format!("no pool host fits: {host}: {error}")));
                }
            }
            return Err(PoolError(format!(
                "job {}: no host fits kind, platforms, pin and capacity; pool platforms: {}",
                job.request.id,
                platforms.into_iter().collect::<Vec<_>>().join(", ")
            )));
        }
        Ok(hosts)
    }

    /// Queue an explicit recovery first on its pinned host. Capacity and lending still apply.
    pub fn submit_first(&mut self, job: PoolJob) -> Result<(), PoolError> {
        let id = job.request.id.clone();
        self.submit(job)?;
        self.first.insert(id);
        Ok(())
    }

    /// Mark a waiting job as critical so it bypasses numeric priority, non-critical
    /// reservations, and skip-ahead.
    pub fn mark_critical(&mut self, id: &JobId) {
        if self.waiting.iter().any(|job| &job.request.id == id) {
            self.critical.insert(id.clone());
        }
    }

    fn order(&self) -> Vec<&PoolJob> {
        Self::ordered(&self.waiting, &self.first, &self.critical)
    }

    fn ordered<'a>(
        waiting: &'a [PoolJob],
        first: &BTreeSet<JobId>,
        critical: &BTreeSet<JobId>,
    ) -> Vec<&'a PoolJob> {
        let mut jobs: Vec<(usize, &'a PoolJob)> = waiting.iter().enumerate().collect();
        jobs.sort_by_key(|(index, job)| {
            let is_critical = critical.contains(&job.request.id);
            let is_first = first.contains(&job.request.id);
            let first_only = is_first && !is_critical;
            let priority = job
                .request
                .priority
                .unwrap_or_else(|| job.request.kind.default_priority());
            (
                std::cmp::Reverse(is_critical),
                std::cmp::Reverse(is_first),
                std::cmp::Reverse(if first_only { 0 } else { priority }),
                if first_only {
                    usize::MAX - *index
                } else {
                    *index
                },
            )
        });
        jobs.into_iter().map(|(_, job)| job).collect()
    }

    /// Restore the CI marker in records written before the pool stored it.
    pub fn restore_ci(&mut self, id: &JobId) {
        for job in self.waiting.iter_mut().filter(|job| &job.request.id == id) {
            job.ci = true;
        }
        if let Some((job, _)) = self.pending_starts.get_mut(id) {
            job.ci = true;
        }
    }

    /// Refresh source metadata on a queued job or on the inputs retained for a start retry.
    pub fn update_job_source(&mut self, id: &JobId, source: PoolJobSource) {
        let job = self
            .waiting
            .iter_mut()
            .find(|job| &job.request.id == id)
            .or_else(|| self.pending_starts.get_mut(id).map(|(job, _)| job));
        if let Some(job) = job {
            job.source = Some(source);
        }
    }

    /// Restore the engine log charge when opening an older pool snapshot.
    pub fn restore_log_reserve(&mut self, id: &JobId, mib: impl Fn() -> u64) {
        for job in self
            .waiting
            .iter_mut()
            .filter(|job| &job.request.id == id)
            .chain(self.pending_starts.get_mut(id).map(|(job, _)| job))
        {
            if job.log_reserve_mib == 0 {
                job.log_reserve_mib = mib();
            }
        }
        for host in self.hosts.values_mut() {
            host.ledger.restore_log_reserve(id, &mib);
        }
    }

    /// Restore a missing job-file name on an older waiting record.
    pub fn restore_waiting_name(&mut self, id: &JobId, name: &str) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.request.id == id) {
            if job.name.is_none() {
                job.name = Some(name.to_owned());
            }
        }
    }

    /// Global priority/FIFO order, independent of host choice.
    pub fn waiting_ids(&self) -> Vec<JobId> {
        self.order()
            .iter()
            .map(|job| job.request.id.clone())
            .collect()
    }

    /// The full queued memory demand of a container job with tmpfs, in MiB.
    pub fn queued_tmpfs_memory_mib(&self, id: &JobId) -> Option<u64> {
        self.queued_memory_split(id)
            .map(crate::MemorySplit::total_mib)
    }

    /// The declared memory and tmpfs reservation of a waiting or pending container job with tmpfs.
    pub fn queued_memory_split(&self, id: &JobId) -> Option<crate::MemorySplit> {
        let job = self
            .waiting
            .iter()
            .find(|job| &job.request.id == id)
            .or_else(|| self.pending_starts.get(id).map(|(job, _)| job))?;
        job.request
            .memory_mib
            .filter(|_| job.tmpfs_mib != 0)
            .map(|memory_mib| crate::MemorySplit {
                memory_mib,
                tmpfs_mib: job.tmpfs_mib,
            })
    }

    /// Waiting jobs in submission order, for pure read-only policy evaluation.
    #[must_use]
    pub fn waiting_jobs(&self) -> &[PoolJob] {
        &self.waiting
    }

    /// Whether a waiting job is currently individually held.
    #[must_use]
    pub fn is_held(&self, id: &JobId) -> bool {
        self.held.contains(id)
    }

    /// Waiting requests, for refreshing host-specific admission observations.
    pub fn waiting_requests(&self) -> impl Iterator<Item = &JobRequest> {
        self.waiting.iter().map(|job| &job.request)
    }

    /// Prepare ordered waiting jobs and host ledgers once for a publication.
    #[must_use]
    pub fn waiting_view<'a>(&'a self, holders: &'a [crate::HolderInfo]) -> PoolWaitingView<'a> {
        let order = self.order();
        let ledgers = self
            .hosts
            .iter()
            .map(|(name, host)| {
                let mut ledger = host.ledger.clone();
                for job in &self.waiting {
                    if host.available && !self.draining.contains(name) && host.eligible(job) {
                        let id = &job.request.id;
                        let submitted = job.submit_to(
                            &mut ledger,
                            self.first.contains(id),
                            self.critical.contains(id),
                        );
                        if submitted.is_ok() && self.held.contains(id) {
                            ledger.hold(id);
                        }
                    }
                }
                (name.clone(), ledger)
            })
            .collect();
        let no_host_reasons = order.iter().map(|job| self.no_host_reason(job)).collect();
        PoolWaitingView {
            pool: self,
            order,
            ledgers,
            no_host_reasons,
            holders,
        }
    }

    fn no_host_reason(&self, job: &PoolJob) -> Option<String> {
        let reasons: Option<Vec<_>> = self
            .hosts
            .iter()
            .map(|(name, host)| {
                host.exclusion(job)
                    .or_else(|| self.draining.contains(name).then(|| "host draining".into()))
                    .map(|reason| format!("{name}: {reason}"))
            })
            .collect();
        reasons.map(|reasons| format!("no host can run it: {}", reasons.join("; ")))
    }

    /// Whether any host fits the waiting job's placement rules and an additional
    /// service capability check, independent of current load or contact.
    pub fn has_eligible_waiting_host(&self, id: &JobId, compatible: impl Fn(&str) -> bool) -> bool {
        self.waiting
            .iter()
            .find(|job| &job.request.id == id)
            .is_some_and(|job| {
                self.hosts
                    .values()
                    .any(|host| compatible(&host.name) && host.eligible(job) && host.suits(job))
            })
    }

    /// Explain why one waiting job cannot currently be admitted on a configured host.
    pub fn waiting_reason(&self, host_name: &str, id: &JobId) -> Option<String> {
        let host = self.hosts.get(host_name)?;
        if host.ledger.is_frozen(id) {
            return host.ledger.waiting_reason(id);
        }
        let job = self.waiting.iter().find(|job| &job.request.id == id)?;
        if self.queue_hold().is_some() {
            return Some("queue held".into());
        }
        if self.held.contains(id) {
            return Some("hold".into());
        }
        if let Some(pinned) = &job.pinned {
            if pinned != host_name {
                return Some(format!("pinned to {pinned}"));
            }
        }
        if !host.kinds.contains(&job.request.kind) {
            return Some("kind not supported".into());
        }
        if job.request.kind == JobKind::Container
            && job
                .platforms
                .as_ref()
                .is_some_and(|platforms| !platforms.contains(&host.platform))
        {
            return Some(format!("platform {} not supported", host.platform));
        }
        if let Some(reason) = host.accept_exclusion(job) {
            return Some(reason);
        }
        if self.draining.contains(host_name) {
            return Some("host draining".into());
        }
        if !host.available {
            return Some("runner unavailable".into());
        }
        if job.requires_privileged && !host.ledger.config().allow_privileged {
            return Some("host allow_privileged = true required".into());
        }

        let order = self.order();
        let target_position = order.iter().position(|queued| &queued.request.id == id)?;
        let mut ledger = host.ledger.clone();
        for queued in &self.waiting {
            if host.eligible(queued) {
                let submitted = queued.submit_to(
                    &mut ledger,
                    self.first.contains(&queued.request.id),
                    self.critical.contains(&queued.request.id),
                );
                if self.held.contains(&queued.request.id) {
                    ledger.hold(&queued.request.id);
                }
                if let Err(error) = submitted {
                    if queued.request.id == *id {
                        return Some(match error {
                            SubmitError::NeverFits { field, .. } => field.into(),
                            cap @ SubmitError::TmpfsCap { .. } => cap.to_string(),
                            _ => "admission".into(),
                        });
                    }
                }
            }
        }
        if let Some(reason) = ledger.memory_hold_reason(id) {
            return Some(reason);
        }
        if let Some(next) = ledger.clone().admit_matching(|_| true) {
            if next.id == *id {
                return None;
            }
            if order
                .iter()
                .position(|queued| queued.request.id == next.id)
                .is_some_and(|position| position < target_position)
            {
                return Some("earlier queued job".into());
            }
        }
        ledger
            .waiting_reason(id)
            .filter(|reason| reason != "admission")
    }

    /// Refresh reservations against each host's eligible portion of the queue.
    /// Returns true if a durable memory reservation changed.
    pub fn refresh_reservations(
        &mut self,
        now: u64,
        eligible: impl Fn(&JobId, &str) -> bool,
        ready_since: impl Fn(&JobId, &str) -> Option<u64>,
    ) -> bool {
        self.refresh_reservation_ages(now, eligible, &ready_since, &ready_since)
    }

    /// Refresh CPU queue ages and eligible memory reservations independently on each host.
    /// Returns true if a durable memory reservation changed.
    pub fn refresh_reservation_ages(
        &mut self,
        now: u64,
        eligible: impl Fn(&JobId, &str) -> bool,
        cpu_since: impl Fn(&JobId, &str) -> Option<u64>,
        memory_since: impl Fn(&JobId, &str) -> Option<u64>,
    ) -> bool {
        let queue_held = self.queue_hold().is_some();
        // Pick at most one target host per waiting job for memory reservation, preferring a host
        // that already holds a reservation for it, else the eligible host with the most free memory.
        let mut memory_target: BTreeMap<JobId, String> = BTreeMap::new();
        if !queue_held {
            for job in &self.waiting {
                let id = &job.request.id;
                let target = self
                    .hosts
                    .values()
                    .filter(|host| {
                        host.available
                            && !self.draining.contains(&host.name)
                            && host.ledger.config().admission.is_some()
                            && host.eligible(job)
                            && eligible(id, &host.name)
                    })
                    .max_by_key(|host| {
                        let already_holds = host.ledger.memory_reservation_active(id);
                        let free_mem = host
                            .ledger
                            .config()
                            .usable_memory_mib()
                            .saturating_sub(host.ledger.held_memory_mib());
                        (already_holds, free_mem, std::cmp::Reverse(&host.name))
                    })
                    .map(|host| host.name.clone());
                if let Some(name) = target {
                    memory_target.insert(id.clone(), name);
                }
            }
        }
        let mut changed = false;
        for host in self.hosts.values_mut().filter(|host| {
            host.ledger.config().admission.is_some() || host.ledger.cpu_reservations_enabled()
        }) {
            let mut ledger = host.ledger.clone();
            if host.available && !self.draining.contains(&host.name) && !queue_held {
                for job in self
                    .waiting
                    .iter()
                    .filter(|job| host.eligible(job) && eligible(&job.request.id, &host.name))
                {
                    let id = &job.request.id;
                    if job
                        .submit_to(
                            &mut ledger,
                            self.first.contains(id),
                            self.critical.contains(id),
                        )
                        .is_ok()
                        && self.held.contains(id)
                    {
                        ledger.hold(id);
                    }
                }
            }
            changed |= ledger.refresh_reservation_ages(
                now,
                |id| cpu_since(id, &host.name),
                |id| {
                    (memory_target.get(id).map(String::as_str) == Some(host.name.as_str()))
                        .then(|| memory_since(id, &host.name))
                        .flatten()
                },
            );
            host.ledger.take_reservations(ledger);
        }
        changed
    }

    /// Consider the global queue through each host's normal ledger rules. A deferred kind still
    /// protects its home CPUs, just as it does in a single-host ledger.
    pub fn admit_next(&mut self, ready: impl Fn(&JobId) -> bool) -> Option<PoolAdmission> {
        let (host, admission, ledger, _) = self.select(ready, |_, _| true, |_| false)?;
        self.commit_admission(host, admission, ledger, false)
    }

    /// Check readiness only after normal placement has selected a host. A deferred job
    /// keeps that host but does not commit its prospective reservations.
    pub fn admit_selected(
        &mut self,
        ready: impl FnMut(&JobId, &str) -> bool,
    ) -> Option<PoolAdmission> {
        self.admit_selected_on(|_, _| true, ready)
    }

    /// Filter candidate hosts before choosing a host for the readiness check.
    pub fn admit_selected_on(
        &mut self,
        eligible: impl Fn(&JobId, &str) -> bool,
        ready: impl FnMut(&JobId, &str) -> bool,
    ) -> Option<PoolAdmission> {
        self.admit_on(
            eligible,
            ready,
            None::<fn(&str, &mut Ledger, &crate::ReclaimPlan) -> bool>,
            &mut BTreeSet::new(),
        )
    }

    /// Place ready jobs in order, refreshing before each selection and trying at most one
    /// unconfirmed reclaim per host per pass.
    pub fn admit_reclaiming_on(
        &mut self,
        mut refresh: impl FnMut(&mut Self),
        eligible: impl Fn(&JobId, &str) -> bool,
        mut ready: impl FnMut(&JobId, &str) -> bool,
        mut confirm: impl FnMut(&str, &mut Ledger, &crate::ReclaimPlan) -> bool,
    ) -> Vec<PoolAdmission> {
        let mut waiting_for_reclaim = BTreeSet::new();
        std::iter::from_fn(|| {
            refresh(self);
            self.admit_on(
                &eligible,
                &mut ready,
                Some(&mut confirm),
                &mut waiting_for_reclaim,
            )
        })
        .collect()
    }

    fn admit_on(
        &mut self,
        eligible: impl Fn(&JobId, &str) -> bool,
        mut ready: impl FnMut(&JobId, &str) -> bool,
        mut confirm: Option<impl FnMut(&str, &mut Ledger, &crate::ReclaimPlan) -> bool>,
        waiting_for_reclaim: &mut BTreeSet<String>,
    ) -> Option<PoolAdmission> {
        let mut deferred = BTreeSet::new();
        loop {
            let (host, admission, ledger, reclaim) = self.select(
                |id| !deferred.contains(id),
                &eligible,
                |host| confirm.is_some() && !waiting_for_reclaim.contains(host),
            )?;
            let ready = ready(&admission.id, &host);
            if ready {
                if let Some(plan) = &reclaim {
                    let live = &mut self.hosts.get_mut(&host)?.ledger;
                    if !confirm.as_mut()?(&host, live, plan) {
                        waiting_for_reclaim.insert(host);
                        deferred.insert(admission.id);
                        continue;
                    }
                }
                return self.commit_admission(host, admission, ledger, true);
            }
            if let Some(job) = self
                .waiting
                .iter_mut()
                .find(|job| job.request.id == admission.id)
            {
                job.pinned = Some(host);
            }
            deferred.insert(admission.id);
        }
    }

    /// The queued job's pinned host, if any.
    pub fn pinned_host(&self, id: &JobId) -> Option<&str> {
        self.waiting
            .iter()
            .find(|job| &job.request.id == id)?
            .pinned
            .as_deref()
    }

    /// Return direct container jobs pinned for image readiness to placement when their host
    /// leaves up or its accept list refuses the job. Model and forge pins are not image pins.
    pub fn clear_unavailable_build_hosts(&mut self) -> Vec<JobId> {
        let up: BTreeSet<_> = self
            .hosts
            .keys()
            .filter(|name| self.host_state(name).is_some_and(HostState::is_up))
            .cloned()
            .collect();
        let mut released = Vec::new();
        for job in &mut self.waiting {
            if job.request.kind == JobKind::Container
                && !job.ci
                && job.pinned.as_ref().is_some_and(|name| {
                    !up.contains(name)
                        || self.draining.contains(name)
                        || self
                            .hosts
                            .get(name)
                            .is_some_and(|host| host.accept_exclusion(job).is_some())
                })
            {
                job.pinned = None;
                released.push(job.request.id.clone());
            }
        }
        released
    }

    /// Return direct container jobs whose image readiness is done on a pinned host back to
    /// placement when their pinned host cannot admit them right now and another eligible up
    /// host can. Active image builds (`!image_ready`), held jobs, model pins, and CI pins stay
    /// pinned. Hosts are simulated in priority order so a free host with room for one job only
    /// unpins one blocked job at a time.
    pub fn clear_blocked_build_hosts(
        &mut self,
        image_ready: impl Fn(&JobId) -> bool,
        eligible: impl Fn(&JobId, &str) -> bool,
    ) -> Vec<JobId> {
        if self.queue_hold().is_some() {
            return Vec::new();
        }
        let mut simulated: BTreeMap<String, Ledger> = self
            .hosts
            .values()
            .filter(|host| host.available && !self.draining.contains(&host.name))
            .map(|host| (host.name.clone(), host.ledger.clone()))
            .collect();
        let order: Vec<JobId> = Self::ordered(&self.waiting, &self.first, &self.critical)
            .into_iter()
            .map(|job| job.request.id.clone())
            .collect();
        let mut released = Vec::new();
        for id in order {
            let Some(job) = self.waiting.iter_mut().find(|job| job.request.id == id) else {
                continue;
            };
            if job.request.kind != JobKind::Container
                || job.ci
                || self.held.contains(&id)
                || !image_ready(&id)
            {
                continue;
            }
            let Some(pinned) = job.pinned.as_deref() else {
                continue;
            };
            let first = self.first.contains(&id);
            let critical = self.critical.contains(&id);
            if self.hosts.get(pinned).is_some_and(|host| {
                host.eligible(job)
                    && eligible(&id, pinned)
                    && simulated.get(pinned).is_some_and(|ledger| {
                        Self::try_admit(ledger, job, first, critical).is_some()
                    })
            }) {
                continue;
            }
            let mut unpinned = job.clone();
            unpinned.pinned = None;
            let chosen = self.hosts.values().find_map(|host| {
                if host.name == pinned || !host.eligible(&unpinned) || !eligible(&id, &host.name) {
                    return None;
                }
                let next = Self::try_admit(simulated.get(&host.name)?, &unpinned, first, critical)?;
                Some((host.name.clone(), next))
            });
            if let Some((target, next_ledger)) = chosen {
                simulated.insert(target, next_ledger);
                job.pinned = None;
                released.push(id);
            }
        }
        released
    }

    fn try_admit(ledger: &Ledger, job: &PoolJob, first: bool, critical: bool) -> Option<Ledger> {
        let mut copy = ledger.clone();
        let _fit = job.submit_to(&mut copy, first, critical);
        copy.admit_next().map(|_| copy)
    }

    fn select(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        eligible: impl Fn(&JobId, &str) -> bool,
        reclaim: impl Fn(&str) -> bool,
    ) -> Option<(String, Admission, Ledger, Option<crate::ReclaimPlan>)> {
        if self.queue_hold().is_some() {
            return None;
        }
        let order = Self::ordered(&self.waiting, &self.first, &self.critical);
        let mut candidates = Vec::new();
        for host in self
            .hosts
            .values_mut()
            .filter(|host| host.available && !self.draining.contains(&host.name))
        {
            let mut ledger = host.ledger.clone();
            for job in &self.waiting {
                if host.eligible(job) && eligible(&job.request.id, &host.name) {
                    let _fit = job.submit_to(
                        &mut ledger,
                        self.first.contains(&job.request.id),
                        self.critical.contains(&job.request.id),
                    );
                    // A held job takes no admission and protects no home CPUs.
                    if self.held.contains(&job.request.id) {
                        ledger.hold(&job.request.id);
                    }
                }
            }
            let plan = if reclaim(&host.name) {
                ledger.trial_reclaim(&ready)
            } else {
                None
            };
            let admission = ledger.admit_matching(|id| {
                plan.as_ref()
                    .map_or_else(|| ready(id), |plan| id == &plan.job)
            });
            host.ledger.record_trial_brake_holds(&ledger);
            if plan.is_none() {
                host.ledger
                    .record_trial_cpu_reservation(&ledger, admission.as_ref());
            }
            if let Some(admission) = admission {
                let position = order
                    .iter()
                    .position(|job| job.request.id == admission.id)?;
                candidates.push((position, host.name.clone(), admission, ledger, plan));
            }
        }
        let position = candidates.iter().map(|entry| entry.0).min()?;
        let job = *order.get(position)?;
        candidates.retain(|entry| entry.0 == position);
        let least = candidates
            .iter()
            .filter_map(|entry| self.hosts.get(&entry.1))
            .map(|host| host.score_for(job).0)
            .min()?;
        let host_count = self.hosts.len().max(1);
        let offset = self.tie_break % host_count;
        let host_order: BTreeMap<&str, usize> = self
            .hosts
            .keys()
            .enumerate()
            .map(|(idx, name)| (name.as_str(), (idx + host_count - offset) % host_count))
            .collect();
        candidates.sort_by_key(|entry| {
            let host = self.hosts.get(&entry.1);
            let score = host.map_or((u64::MAX, u64::MAX), |host| host.score_for(job));
            let warm = job.request.kind == JobKind::Container
                && !job.volumes.is_empty()
                && score.0 <= least.saturating_add(self.volume_margin)
                && host.is_some_and(|host| job.volumes.is_subset(&host.volumes));
            let tie = host_order
                .get(entry.1.as_str())
                .copied()
                .unwrap_or(usize::MAX);
            (!warm, score, tie)
        });
        let (_, name, admission, ledger, reclaim) = candidates.into_iter().next()?;
        Some((name, admission, ledger, reclaim))
    }

    fn commit_admission(
        &mut self,
        name: String,
        admission: Admission,
        mut ledger: Ledger,
        retain_start: bool,
    ) -> Option<PoolAdmission> {
        if retain_start || ledger.awaits_start_confirmation(&admission.id) {
            self.number_waiting();
            let job = self
                .waiting
                .iter()
                .find(|job| job.request.id == admission.id)?
                .clone();
            let id = admission.id.clone();
            let first = self.first.contains(&id);
            self.pending_starts.insert(id, (job, first));
        }
        // Only the global queue owns waiting jobs. Host ledgers persist reservations alone.
        for id in ledger.waiting_ids() {
            ledger.withdraw(&id);
        }
        let host = &mut self.hosts.get_mut(&name)?.ledger;
        ledger.take_waiting_notes(host);
        *host = ledger;
        self.tie_break = self.tie_break.wrapping_add(1);
        self.waiting.retain(|job| job.request.id != admission.id);
        self.first.remove(&admission.id);
        self.forget_waiting_notes(&admission.id);
        Some(PoolAdmission {
            host: name,
            admission,
        })
    }

    /// Where `host` stands; a host not yet observed counts as up. `None` for an unknown host.
    pub fn host_state(&self, host: &str) -> Option<HostState> {
        self.hosts.get(host)?;
        Some(
            self.contacts
                .get(host)
                .map_or(HostState::Up, HostContact::state),
        )
    }

    /// Apply a contact `event` to `host` at `now_ms` with that host's config times, and keep
    /// `available` in line: an answer makes the host available, leaving up makes it unavailable.
    /// A host observed for the first time starts its clock at `now_ms`.
    pub fn contact(&mut self, host: &str, event: HostEvent, now_ms: u64) -> Vec<HostChange> {
        let Some(entry) = self.hosts.get_mut(host) else {
            return Vec::new();
        };
        let policy = entry.ledger.config().contact;
        let tracker = self
            .contacts
            .entry(host.to_owned())
            .or_insert_with(|| HostContact::up(now_ms));
        let changes = tracker.step(event, now_ms, &policy);
        if event == HostEvent::Answered {
            entry.available = true;
        } else if !tracker.state().is_up() {
            entry.available = false;
        }
        changes
    }

    /// Tick every host's clock at `now_ms`; the changes, with the host they happened on.
    pub fn tick(&mut self, now_ms: u64) -> Vec<(String, HostChange)> {
        let names: Vec<String> = self.hosts.keys().cloned().collect();
        names
            .into_iter()
            .flat_map(|name| {
                self.contact(&name, HostEvent::Tick, now_ms)
                    .into_iter()
                    .map(move |change| (name.clone(), change))
            })
            .collect()
    }

    /// Where a waiting job can go now. A job whose hosts are down is placed on another eligible
    /// host as soon as one answers; a job pinned to a host never moves, so it waits for that host;
    /// a job with no other eligible host stays queued, and the reason names the hosts it waits for.
    pub fn outlook(&self, id: &JobId) -> Option<Outlook> {
        let job = self.waiting.iter().find(|job| &job.request.id == id)?;
        let suited: Vec<_> = self
            .hosts
            .values()
            .filter(|host| host.eligible(job) && host.suits(job))
            .collect();
        if suited.is_empty()
            && self
                .hosts
                .values()
                .any(|host| host.accept_exclusion(job).is_some())
        {
            return self.no_host_reason(job).map(Outlook::Waits);
        }
        let answering: Vec<String> = suited
            .iter()
            .filter(|host| {
                host.available
                    && !self.draining.contains(&host.name)
                    && self.host_state(&host.name) == Some(HostState::Up)
            })
            .map(|host| host.name.clone())
            .collect();
        if !answering.is_empty() {
            return Some(Outlook::Placeable(answering));
        }
        let silent: Vec<String> = suited
            .iter()
            .map(|host| {
                let state = self.host_state(&host.name).unwrap_or(HostState::Up);
                let name = if self.draining.contains(&host.name) {
                    "draining"
                } else if state.is_up() {
                    "unavailable"
                } else {
                    state.name()
                };
                format!("{} {name}", host.name)
            })
            .collect();
        let all_draining =
            !suited.is_empty() && suited.iter().all(|host| self.draining.contains(&host.name));
        Some(Outlook::Waits(match (&job.pinned, silent.is_empty()) {
            (_, true) => "no host fits kind, platforms, pin and capacity".into(),
            (Some(pinned), false) if all_draining => format!(
                "pinned to {pinned}, which is draining ({})",
                silent.join(", ")
            ),
            (Some(pinned), false) => format!(
                "pinned to {pinned}, which is not answering ({})",
                silent.join(", ")
            ),
            (None, false) if all_draining => {
                format!("all eligible hosts are draining: {}", silent.join(", "))
            }
            (None, false) => format!("no eligible host answers: {}", silent.join(", ")),
        }))
    }

    fn number_waiting(&mut self) {
        for job in &self.waiting {
            self.fifo.entry(job.request.id.clone()).or_insert_with(|| {
                let key = self.next_fifo;
                self.next_fifo += 1;
                key
            });
        }
    }

    /// Restore placement inputs and release a reservation after a proven start refusal.
    pub fn retry_refused_start(&mut self, id: &JobId) -> bool {
        let Some((job, first)) = self.pending_starts.remove(id) else {
            return false;
        };
        self.hosts.values_mut().any(|host| host.ledger.finish(id));
        if first {
            self.first.insert(id.clone());
        }
        self.waiting.push(job);
        self.waiting
            .sort_by_key(|job| self.fifo.get(&job.request.id).copied().unwrap_or(u64::MAX));
        true
    }

    /// Release proven-closed expired grants on their owning hosts and append their queue entries.
    pub fn requeue_expired_starts(
        &mut self,
        now_ms: u64,
        proved: impl Fn(&JobId) -> bool,
    ) -> Result<Vec<(JobId, u32)>, PoolError> {
        let expired: Vec<_> = self
            .hosts
            .values_mut()
            .flat_map(|host| host.ledger.abandon_expired_starts(now_ms, false, &proved))
            .collect();
        if !expired.is_empty() {
            self.number_waiting();
        }
        for (id, _) in &expired {
            let (job, _) = self.pending_starts.remove(id).ok_or_else(|| {
                PoolError(format!("missing placement inputs for expired grant {id}"))
            })?;
            self.first.remove(id);
            self.fifo.insert(id.clone(), self.next_fifo);
            self.next_fifo += 1;
            self.waiting.push(job);
        }
        Ok(expired)
    }

    /// Requeue the original entry while retaining the old attempt's reservation for cleanup.
    pub fn retry_lost_placement(
        &mut self,
        id: &JobId,
        attempt: String,
        retired: RetiredPlacement,
        launch: &[crate::CpuId],
    ) -> bool {
        if !self.pending_starts.contains_key(id) {
            return false;
        }
        let old = self.hosts.get_mut(&retired.host).expect("placed host");
        old.ledger
            .retire_lost_capacity(id, RetiredPlacement::reservation(&attempt), launch);
        old.available = false;
        self.retired_placements.insert(attempt, retired);
        self.retry_refused_start(id)
    }

    /// Release only the old reservation after the caller validates cleanup proof.
    pub fn release_retired_placement(&mut self, attempt: &str) {
        let retired = self
            .retired_placements
            .remove(attempt)
            .expect("retired placement");
        self.hosts
            .get_mut(&retired.host)
            .expect("retired host")
            .ledger
            .finish(&RetiredPlacement::reservation(attempt));
    }

    /// Whether the host has a requeued placement whose cleanup is unproven.
    pub fn has_retired_placement(&self, host: &str) -> bool {
        self.retired_placements
            .values()
            .any(|retired| retired.host == host)
    }

    /// Release a completed job's reservation; false if no host holds it.
    pub fn finish(&mut self, id: &JobId) -> bool {
        self.pending_starts.remove(id);
        self.fifo.remove(id);
        self.critical.remove(id);
        self.hosts.values_mut().any(|host| host.ledger.finish(id))
    }

    /// Hold the whole queue: nothing is placed on any host until [`Pool::release_queue`].
    pub fn hold_queue(&mut self, hold: QueueHold) {
        self.queue_hold = Some(hold);
    }

    /// Keep deploy holds separate so an older reader cannot restore one as a manual hold.
    pub fn hold_for_deploy(&mut self, hold: QueueHold) {
        self.deploy_hold = Some(hold);
    }

    /// End the hold of the queue; the hold that ended, or none when there was none.
    pub fn release_queue(&mut self) -> Option<QueueHold> {
        self.deploy_hold.take().or_else(|| self.queue_hold.take())
    }

    /// The hold of the whole queue, if one is in force.
    pub fn queue_hold(&self) -> Option<&QueueHold> {
        self.queue_hold.as_ref().or(self.deploy_hold.as_ref())
    }

    /// Remove a waiting job; false for an unknown or admitted id.
    pub fn withdraw(&mut self, id: &JobId) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|job| &job.request.id != id);
        if self.waiting.len() != before {
            self.fifo.remove(id);
            self.forget_waiting_notes(id);
        }
        self.first.remove(id);
        self.critical.remove(id);
        self.held.remove(id);
        before != self.waiting.len()
    }

    fn forget_waiting_notes(&mut self, id: &JobId) {
        for host in self.hosts.values_mut() {
            host.ledger.forget_waiting_notes(id);
        }
    }

    /// Hold a waiting job: it stays queued but admission skips it. False when no such job waits.
    pub fn hold(&mut self, id: &JobId) -> bool {
        let waits = self.waiting.iter().any(|job| &job.request.id == id);
        if waits {
            self.held.insert(id.clone());
        }
        waits
    }

    /// Release a held job. False when no such job waits.
    pub fn release(&mut self, id: &JobId) -> bool {
        self.held.remove(id);
        self.waiting.iter().any(|job| &job.request.id == id)
    }

    /// Freeze a running job on its host: its CPUs are free, its memory stays counted.
    pub fn freeze(&mut self, id: &JobId) -> bool {
        self.hosts.values_mut().any(|host| {
            if host.ledger.config().lend_tla_as_pool
                || host
                    .ledger
                    .running()
                    .iter()
                    .any(|a| a.tests_pool.as_ref().is_some_and(|share| share.lent))
            {
                host.ledger.freeze_pending(id)
            } else {
                host.ledger.freeze(id)
            }
        })
    }

    /// Ask for a frozen job to run again once its CPU ids are free.
    pub fn unfreeze(&mut self, id: &JobId) -> bool {
        self.hosts.values_mut().any(|host| host.ledger.unfreeze(id))
    }

    /// Whether a host holds the job frozen.
    pub fn is_frozen(&self, id: &JobId) -> bool {
        self.hosts.values().any(|host| host.ledger.is_frozen(id))
    }

    /// Run every unfrozen job whose CPU ids are free again.
    pub fn thaw_ready(&mut self) -> Vec<JobId> {
        self.hosts
            .values_mut()
            .flat_map(|host| host.ledger.thaw_ready())
            .collect()
    }

    /// Change a waiting job's priority while retaining its FIFO position.
    pub fn reprioritize(&mut self, id: &JobId, priority: i32) -> bool {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.request.id == id) {
            job.request.priority = Some(priority);
            true
        } else {
            false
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
