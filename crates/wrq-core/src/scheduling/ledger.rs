//! The ledger: the queue of a host and the rules that admit its jobs, as functions over a state
//! value with no Docker (book: `operating/scheduling.md`).
//!
//! - Container jobs use the tests pool of general CPUs with a hard quota. Model checks use
//!   exclusive TLA ids. Jobs count memory against the host's usable memory.
//! - Waiting jobs are considered by priority (higher first), then first in first out. A job that
//!   cannot start blocks the ones behind it in its class only if they are not smaller: a smaller job
//!   may skip a blocked bigger one, a bigger or equal one never skips it.
//! - A container job that cannot join the tests pool may instead borrow exclusive TLA CPUs up to
//!   the host cap, unless any TLA or Quint job is queued. Where enabled, the lent pool replaces
//!   these exclusive loans.
//! - A TLA or Quint job's home CPUs are one run of consecutive ids whenever a free run of its size
//!   exists (the smallest that holds it), else the fewest runs, largest first. A running job keeps
//!   the ids it was admitted with.
//! - The whole queue can be held: nothing is admitted until it is released; jobs are still accepted.
//! - A waiting job can be held: it stays queued, and admission skips it until it is released.
//! - A running job can be frozen: its CPUs are free at once and its memory stays counted. When it
//!   is unfrozen it takes the same CPU ids again, or waits until every one of them is free.

mod actual_room;
mod admission;
mod capacity;
mod lifecycle;
mod load_accounting;
mod load_observations;
mod observations;
mod pinning;
mod pool_wait;
mod reclaim;
mod shared_capacity;
mod start_confirmation;
mod state;
mod waiting;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Duration;

mod cpu_reservation;
mod memory_aging;

use cpu_reservation::ReservedCpuRoom;

use crate::disk_guard::DiskSpace;
use crate::host_config::{CpuId, HostConfig};
use crate::job::{JobId, JobKind, JobRequest, Side, Size};
use crate::pinning::pick_dedicated;
use crate::tests_pool::TestsShare;
use crate::UnixMillis;

/// A hold of the whole queue: while it is in force nothing new starts. Running, frozen and paused
/// jobs are untouched and the queue keeps its order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueHold {
    /// When it was set, as a UTC timestamp.
    #[serde(with = "crate::policy::unix_millis::utc_text")]
    pub since: UnixMillis,
    /// Why, as the operator said; empty when no reason was given.
    pub reason: String,
}

// The same hold is exposed as UTC text in replies and as Unix milliseconds in saved state.
pub(crate) mod saved_queue_hold {
    use super::{Deserialize, QueueHold, Serialize, UnixMillis};
    use serde::{Deserializer, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Saved<Reason> {
        since_ms: UnixMillis,
        reason: Reason,
    }

    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub(crate) fn serialize<S: Serializer>(
        hold: &Option<QueueHold>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        hold.as_ref()
            .map(|hold| Saved {
                since_ms: hold.since,
                reason: &hold.reason,
            })
            .serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<QueueHold>, D::Error> {
        Ok(
            Option::<Saved<String>>::deserialize(deserializer)?.map(|hold| QueueHold {
                since: hold.since_ms,
                reason: hold.reason,
            }),
        )
    }
}

/// A job admitted to run: what it holds on the host until it is finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admission {
    /// The job's id.
    pub id: JobId,
    /// The CPU ids it is pinned to, ascending.
    pub cpus: Vec<CpuId>,
    /// The original CPU request when whole cores required a larger grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_rounded_from: Option<u32>,
    /// The part of `cpus` that belongs to the other side's home.
    pub borrowed: Vec<CpuId>,
    /// Its memory limit, in MiB, including tmpfs.
    pub memory_mib: u64,
    /// The tmpfs part of the memory limit, in MiB.
    #[serde(default, skip_serializing_if = "no_tmpfs")]
    pub tmpfs_mib: u64,
    /// Engine log ceiling charged to the host reserve, not the job's cgroup.
    /// `u64::MAX` means the legacy service count is unknown and holds the full reserve.
    #[serde(default, skip_serializing_if = "no_tmpfs")]
    pub log_reserve_mib: u64,
    /// The host's tools-volume cap at admission, in bytes.
    #[serde(default = "default_tools_max_bytes")]
    pub tools_max_bytes: u64,
    /// The share of the tests pool it holds instead of CPU ids (`cpus` is then empty).
    #[serde(default)]
    pub tests_pool: Option<TestsShare>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde passes the field by reference"
)]
fn no_tmpfs(mib: &u64) -> bool {
    *mib == 0
}

fn move_ci_entry<T>(map: &mut BTreeMap<JobId, T>, old: &JobId, id: &JobId) {
    if let Some(value) = map.remove(old) {
        map.insert(id.clone(), value);
    }
}

fn default_tools_max_bytes() -> u64 {
    crate::tools_volume::DEFAULT_MAX_BYTES
}

impl Admission {
    /// The CPUs the job holds: the ids it is pinned to, or its declared CPUs in the tests pool.
    pub fn cpu_count(&self) -> usize {
        self.tests_pool
            .as_ref()
            .map_or(self.cpus.len(), |share| share.cpus as usize)
    }
}

/// A proposed reclaim, to be applied only after every borrower has moved successfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReclaimPlan {
    /// Waiting model job that needs the CPUs.
    pub job: JobId,
    /// Borrowers that must move to the tests pool.
    pub borrowers: Vec<JobId>,
    /// The tests pool cpuset for every borrower.
    pub general_cpus: Vec<CpuId>,
    /// CPUs the model job will take.
    pub model_cpus: Vec<CpuId>,
    /// Idle TLA CPUs left for new borrowers.
    pub lent_cpus: Vec<CpuId>,
}

/// Why a job was refused at submission.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    /// A field the job's kind needs was not declared.
    #[error("job {id}: `{field}` is not declared")]
    MissingField {
        /// The job's id.
        id: JobId,
        /// The field that is missing.
        field: &'static str,
    },
    /// A declared CPU or memory limit is zero.
    #[error("job {id}: `{field}` must be above zero")]
    Zero {
        /// The job's id.
        id: JobId,
        /// The field that is zero.
        field: &'static str,
    },
    /// The job's id is already queued or running.
    #[error("job {0} is already in the ledger")]
    DuplicateId(JobId),
    /// A container job with tmpfs exceeds an admission cap.
    #[error("memory {memory} above the {cap_name} cap {cap_mib} MiB (job {id})")]
    TmpfsCap {
        /// The job's id.
        id: JobId,
        /// Declared memory and its tmpfs reservation.
        memory: crate::MemorySplit,
        /// Name of the applicable cap.
        cap_name: &'static str,
        /// Host cap, in MiB.
        cap_mib: u64,
    },
    /// The job asks for more than the host could ever give it.
    #[error("job {id}: asks for {asked} {unit}, more than the host can give ({available})")]
    NeverFits {
        /// The job's id.
        id: JobId,
        /// `cpus` or `memory`.
        field: &'static str,
        /// The unit the numbers are in.
        unit: &'static str,
        /// What the job asks for.
        asked: u64,
        /// The most the host could give it.
        available: u64,
    },
}

/// What a waiting job asks for. A TLA size is resolved when the job is admitted, so a reload of the
/// host config applies to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Demand {
    /// A container job's own declaration. A cap may lower it only without tmpfs.
    Declared {
        cpus: u32,
        memory_mib: u64,
        #[serde(default)]
        tmpfs_mib: u64,
    },
    Sized(Size),
    SizedMemory {
        size: Size,
        memory_mib: u64,
    },
    /// A resume from a TLC checkpoint: TLC recovers only with the threads that wrote it, so the
    /// checkpoint fixes the CPUs and the size gives the rest.
    Checkpointed {
        size: Size,
        cpus: u32,
        memory_mib: Option<u64>,
    },
}

/// A job's demand resolved against a host config.
struct Resolved {
    cpus: u32,
    memory_mib: u64,
    exclusive_memory_mib: u64,
    declared_memory_mib: u64,
    tmpfs_mib: u64,
    may_borrow: bool,
}

impl Resolved {
    fn memory_split(&self) -> Option<crate::MemorySplit> {
        (self.tmpfs_mib != 0).then_some(crate::MemorySplit {
            memory_mib: self.declared_memory_mib,
            tmpfs_mib: self.tmpfs_mib,
        })
    }

    fn without_host_memory(&self) -> Self {
        Self {
            memory_mib: 0,
            exclusive_memory_mib: 0,
            ..*self
        }
    }

    fn without_memory(&self) -> Self {
        Self {
            declared_memory_mib: 0,
            ..self.without_host_memory()
        }
    }
}

struct PinResult {
    admission: Admission,
    rounding_notice: Option<String>,
}

impl Demand {
    fn resolve(&self, config: &HostConfig) -> Resolved {
        match self {
            Self::Declared {
                cpus,
                memory_mib,
                tmpfs_mib,
            } => {
                let memory = |cap: Option<u64>| {
                    if *tmpfs_mib == 0 {
                        (*memory_mib).min(cap.unwrap_or(u64::MAX))
                    } else {
                        memory_mib.saturating_add(*tmpfs_mib)
                    }
                };
                Resolved {
                    cpus: *cpus,
                    memory_mib: memory(config.container_memory_cap_mib()),
                    exclusive_memory_mib: memory(config.exclusive_container_memory_cap_mib()),
                    declared_memory_mib: *memory_mib,
                    tmpfs_mib: *tmpfs_mib,
                    may_borrow: config.may_borrow_tla,
                }
            }
            Self::Sized(size) => {
                let spec = config.size(*size);
                Resolved {
                    cpus: spec.cpus,
                    memory_mib: spec.memory_mib,
                    exclusive_memory_mib: spec.memory_mib,
                    declared_memory_mib: 0,
                    tmpfs_mib: 0,
                    may_borrow: false,
                }
            }
            Self::SizedMemory { size, memory_mib } => {
                let spec = config.size(*size);
                Resolved {
                    cpus: spec.cpus,
                    memory_mib: *memory_mib,
                    exclusive_memory_mib: *memory_mib,
                    declared_memory_mib: 0,
                    tmpfs_mib: 0,
                    may_borrow: false,
                }
            }
            Self::Checkpointed {
                size,
                cpus,
                memory_mib,
            } => {
                let spec = config.size(*size);
                Resolved {
                    cpus: *cpus,
                    memory_mib: memory_mib.unwrap_or(spec.memory_mib),
                    exclusive_memory_mib: memory_mib.unwrap_or(spec.memory_mib),
                    declared_memory_mib: 0,
                    tmpfs_mib: 0,
                    may_borrow: false,
                }
            }
        }
    }
}

/// Submission metadata needed both for a host fit check and for a queued entry.
#[derive(Clone, Copy, Default)]
pub(crate) struct QueuePolicy<'a> {
    pub(crate) name: Option<&'a str>,
    pub(crate) ci: bool,
    pub(crate) tmpfs_mib: u64,
    pub(crate) log_reserve_mib: u64,
}

/// A job that waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Waiting {
    #[serde(default)]
    first: bool,
    /// Critical jobs bypass numeric priority, non-critical reservations, and skip-ahead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    critical: bool,
    id: JobId,
    /// Job-file name, used for host CPU policy overrides.
    #[serde(default)]
    name: Option<String>,
    side: Side,
    priority: i32,
    seq: u64,
    demand: Demand,
    /// Skipped by admission until released.
    #[serde(default)]
    held: bool,
    /// CI marker, stored under its original name for compatibility with older ledgers.
    #[serde(default, rename = "no_lend")]
    ci: bool,
    #[serde(default, skip_serializing_if = "no_tmpfs")]
    log_reserve_mib: u64,
}

/// The original queue entry and configured deadline of an unconfirmed shared CPU grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StartConfirmation {
    waiting: Waiting,
    deadline_ms: UnixMillis,
    // Keep the saved confirmation interval and recovery reports in whole seconds.
    secs: u32,
}

/// The original queue entry, held until a local start has crossed image preparation.
#[derive(Debug)]
pub struct UnstartedAdmission(Waiting);

impl UnstartedAdmission {
    /// Return an admission proven not to have started to its original place in the queue.
    pub fn requeue(self, ledger: &mut Ledger, now_ms: u64) {
        ledger.finish(&self.0.id);
        ledger.record_overbooking(now_ms);
        ledger.waiting.push(self.0);
    }
}

impl Waiting {
    fn order_key(&self) -> (bool, bool, std::cmp::Reverse<i32>, u64) {
        let first_only = self.first && !self.critical;
        (
            !self.critical,
            !self.first,
            std::cmp::Reverse(if first_only { 0 } else { self.priority }),
            if first_only {
                u64::MAX - self.seq
            } else {
                self.seq
            },
        )
    }

    fn into_pool_job(self) -> (crate::PoolJob, bool, bool) {
        let (size, cpus, memory_mib, tmpfs_mib) = match self.demand {
            Demand::Declared {
                cpus,
                memory_mib,
                tmpfs_mib,
            } => (None, Some(cpus), Some(memory_mib), tmpfs_mib),
            Demand::Sized(size) => (Some(size), None, None, 0),
            Demand::SizedMemory { size, memory_mib } => (Some(size), None, Some(memory_mib), 0),
            Demand::Checkpointed {
                size,
                cpus,
                memory_mib,
            } => (Some(size), Some(cpus), memory_mib, 0),
        };
        let kind = match self.side {
            Side::General => JobKind::Container,
            Side::Tla => JobKind::Tla,
        };
        let job = crate::PoolJob {
            request: JobRequest {
                id: self.id,
                kind,
                priority: Some(self.priority),
                cpus,
                memory_mib,
                size,
            },
            name: self.name,
            source: None,
            platforms: None,
            volumes: Default::default(),
            pinned: None,
            requires_privileged: false,
            tmpfs_mib,
            log_reserve_mib: self.log_reserve_mib,
            ci: self.ci,
        };
        (job, self.first, self.held)
    }
}

/// A frozen job: its CPUs are free and its memory is still counted. `thaw` is set by an unfreeze
/// that is waiting for every one of its CPU ids to be free.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Frozen {
    admission: Admission,
    thaw: bool,
    #[serde(default)]
    pause_confirmed: bool,
    // None for manual freezes; Some records whether the runner confirmed the overload freeze.
    #[serde(default)]
    overload: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load_pct: Option<f64>,
    #[serde(
        default,
        rename = "load_hold_since_ms",
        skip_serializing_if = "Option::is_none"
    )]
    load_hold_since: Option<UnixMillis>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    load_thaw_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load_runner: Option<String>,
    #[serde(default)]
    withdrawing: bool,
}

/// The state of one host's queue: its config, the jobs that wait and the jobs that run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(
        serialize_with = "crate::host_config::write_ledger_config",
        deserialize_with = "crate::host_config::read_ledger_config"
    )]
    config: HostConfig,
    waiting: Vec<Waiting>,
    running: Vec<Admission>,
    #[serde(default)]
    frozen: Vec<Frozen>,
    next_seq: u64,
    // An expired deadline stays until the entry leaves the queue, so it cannot renew.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    memory_holds: BTreeMap<JobId, UnixMillis>,
    #[serde(skip)]
    reservation_now: UnixMillis,
    #[serde(skip)]
    cpu_queue_since: BTreeMap<JobId, UnixMillis>,
    // Host-local pool choice for the current ready head; rebuilt after restart.
    #[serde(skip)]
    cpu_reserved: Option<(JobId, bool)>,
    /// The hold of the whole queue, when this ledger is the queue (a pool keeps its own).
    #[serde(default, with = "saved_queue_hold")]
    queue_hold: Option<QueueHold>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "saved_queue_hold"
    )]
    deploy_hold: Option<QueueHold>,
    /// Deploy drain limit, retained after expiration so queue status can explain the release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_hold_limit_minutes: Option<u64>,
    /// What the runner last measured; not stored, so a restarted coordinator admits freely until
    /// the runner answers.
    #[serde(skip)]
    disk: Vec<DiskSpace>,
    /// Latest state volume measurement from this host's runner, not persisted.
    #[serde(skip)]
    pub state_volume: Option<crate::StateVolumeSize>,
    /// The runner's last image report, not persisted and not used for admission.
    #[serde(skip)]
    pub image_report: Option<crate::ImageReport>,
    /// The last runner device-write observation, not persisted.
    #[serde(skip)]
    disk_writes: Option<(UnixMillis, crate::DiskWriteReading)>,
    /// Latest live pressure reported by this host's runner, not persisted.
    #[serde(skip)]
    pub cpu_pressure: Option<crate::CpuPressure>,
    /// Last known per-CPU busy averages with their Unix timestamp; not persisted.
    #[serde(skip)]
    pub cpu_loads: Option<(UnixMillis, crate::CpuLoads)>,
    #[serde(skip)]
    brake_holding: bool,
    #[serde(skip)]
    lent_brake_holding: bool,
    #[serde(skip)]
    load_at: UnixMillis,
    // None until observed; the flag marks an overbooked reservation.
    #[serde(default)]
    pool_starts: BTreeMap<JobId, (Option<UnixMillis>, bool)>,
    // Manager grant time, independent of the receipt and preserved across reclaim.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pool_granted_at: BTreeMap<JobId, UnixMillis>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    start_confirm_deadlines: BTreeMap<JobId, StartConfirmation>,
    // Reclaim can reset placement confirmation without restarting the attempt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ramp_starts_before_reclaim: BTreeMap<JobId, UnixMillis>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tests_reclaimed_at: BTreeMap<JobId, UnixMillis>,
    // Legacy eligibility and order: only overbooked tests admissions and confirmed reclaims.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    load_freeze_order: std::collections::BTreeMap<JobId, u64>,
    // Entry order for all tests-pool members, whether freeze-ready or not.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    tests_entry_order: std::collections::BTreeMap<JobId, u64>,
    #[serde(skip)]
    no_freeze_ready: bool,
    #[serde(skip)]
    load_transition_sample: Option<std::time::Instant>,
    #[serde(skip)]
    load_sample_end: Option<std::time::Instant>,
    // Unconfirmed lent starts that cannot be using tests CPUs (including after recovery).
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    direct_lent_starts: std::collections::BTreeSet<JobId>,
    #[serde(skip)]
    load_demand: std::collections::BTreeMap<JobId, (u64, u64)>,
    #[serde(skip)]
    load_profiles: std::collections::BTreeMap<JobId, LoadProfile>,
    #[serde(skip)]
    brake_seen: std::collections::BTreeSet<JobId>,
    #[serde(
        default,
        rename = "brake_held_ms",
        with = "load_accounting::duration_millis"
    )]
    brake_held: Duration,
    #[serde(default)]
    brake_held_admissions: u64,
    #[serde(default)]
    last_overbooked_ms: Option<UnixMillis>,
    #[serde(default)]
    last_lent_overbooked_ms: Option<UnixMillis>,
    #[serde(default)]
    overbooked_admissions: u64,
    #[serde(
        default,
        rename = "overbooked_ms",
        with = "load_accounting::duration_millis"
    )]
    overbooked: Duration,
    #[serde(skip)]
    overbooked_since: Option<UnixMillis>,
    /// The topology last reported by this host's runner.
    #[serde(default)]
    topology: Option<crate::CpuTopology>,
    /// Internal notices for running or frozen admissions, retained across restarts.
    #[serde(default)]
    rounding_notices: std::collections::BTreeMap<JobId, String>,
    /// Current counted CPU observations in thousandths; absent means declared CPUs.
    #[serde(skip)]
    counted_cpu: std::collections::BTreeMap<JobId, u64>,
    /// Refreshed profile observations, not persisted.
    #[serde(skip)]
    cpu_profiles: std::collections::BTreeMap<JobId, CpuProfileObservation>,
    /// Current counted memory observations in MiB; absent means the declared memory.
    #[serde(skip)]
    counted_memory: std::collections::BTreeMap<JobId, u64>,
    /// How many reclaims of the lent pool have been applied, for the metric store.
    #[serde(default)]
    reclaims: u64,
    #[serde(default)]
    failed_reclaims: u64,
    #[serde(default)]
    freezes: u64,
    /// Why the last reclaim for a waiting model job could not move its borrowers, not persisted.
    #[serde(skip)]
    reclaim_notes: std::collections::BTreeMap<JobId, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CpuProfileObservation {
    profile: Option<Vec<Option<u64>>>,
    elapsed: Duration,
    live: u64,
}

/// The host memory charged when a job joins a shared pool, in MiB.
#[derive(Clone, Copy)]
struct PoolMemory {
    /// The job's counted memory.
    needs: u64,
    /// Counted memory of every running and frozen job: pool jobs by use, the others by quota.
    held: u64,
    /// The overrun margin: the largest gap between a quota and its counted memory, the job's too.
    margin: u64,
}

impl PoolMemory {
    fn include(&mut self, ledger: &Ledger, admission: &Admission) {
        let quota = admission.memory_mib;
        let counted = if ledger.config.admit_by_history.memory
            && admission.tests_pool.is_some()
            && admission.tmpfs_mib == 0
        {
            ledger.counted_memory_for(&admission.id, quota)
        } else {
            quota
        };
        self.held = self.held.saturating_add(counted);
        self.margin = self.margin.max(quota.saturating_sub(counted));
    }

    fn fits(&self, usable: u64) -> bool {
        self.held
            .saturating_add(self.needs)
            .saturating_add(self.margin)
            <= usable
    }
}

#[derive(Debug, Clone, PartialEq)]
struct LoadProfile {
    name: String,
    started_at: Option<UnixMillis>,
    buckets: Option<Vec<Option<u64>>>,
    duration: Option<Duration>,
    measured_millis: Option<u64>,
    recent_peak: Option<u64>,
    quiet_ramp_ended: bool,
}

/// Duration of the live-use window and the quiet ramp lookahead, in seconds.
pub const RAMP_QUIET_SECS: u32 = 60;

#[derive(Default)]
struct CpuRoom {
    target: f64,
    busy: f64,
    ramp: f64,
    staged: f64,
}

impl CpuRoom {
    fn available(&self) -> f64 {
        (self.target - self.busy - self.ramp - self.staged).max(0.0)
    }
}

enum LoadWait {
    Plain(String),
    Room(String),
}

impl LoadWait {
    fn into_text(self) -> String {
        match self {
            Self::Plain(text) | Self::Room(text) => text,
        }
    }
}

/// What a request asks for, or the field it left out.
fn demand_of(request: &JobRequest, tmpfs_mib: u64) -> Result<Demand, SubmitError> {
    let missing = |field| SubmitError::MissingField {
        id: request.id.clone(),
        field,
    };
    let zero = |field| SubmitError::Zero {
        id: request.id.clone(),
        field,
    };
    match request.kind {
        JobKind::Container => {
            let cpus = request.cpus.ok_or_else(|| missing("cpus"))?;
            let memory_mib = request.memory_mib.ok_or_else(|| missing("memory"))?;
            if cpus == 0 {
                return Err(zero("cpus"));
            }
            if memory_mib == 0 {
                return Err(zero("memory"));
            }
            Ok(Demand::Declared {
                cpus,
                memory_mib,
                tmpfs_mib,
            })
        }
        JobKind::Tla | JobKind::Quint => {
            let size = request.size.ok_or_else(|| missing("size"))?;
            match (request.cpus, request.memory_mib) {
                (_, Some(0)) => Err(zero("memory")),
                (Some(0), _) => Err(zero("cpus")),
                (Some(cpus), memory_mib) => Ok(Demand::Checkpointed {
                    size,
                    cpus,
                    memory_mib,
                }),
                (None, Some(memory_mib)) => Ok(Demand::SizedMemory { size, memory_mib }),
                (None, None) => Ok(Demand::Sized(size)),
            }
        }
    }
}

/// The fewest CPUs among the jobs of each side that were found blocked while walking the queue.
#[derive(Default)]
struct SmallestBlocked {
    tla: Option<u32>,
    general: Option<u32>,
    general_lent: Option<u32>,
    critical_blocked: bool,
}

impl SmallestBlocked {
    fn allows_home(&self, job: &Waiting, cpus: u32) -> bool {
        if self.critical_blocked && !job.critical {
            return false;
        }
        if job.critical {
            return true;
        }
        let smallest = match job.side {
            Side::Tla => self.tla,
            Side::General => self.general,
        };
        smallest.is_none_or(|smallest| cpus < smallest)
    }

    fn allows_lent(&self, job: &Waiting, cpus: u32) -> bool {
        if self.critical_blocked && !job.critical {
            return false;
        }
        self.general_lent.is_none_or(|smallest| cpus < smallest)
    }

    fn record(&mut self, job: &Waiting, cpus: u32, config: &HostConfig) {
        fn keep_minimum(blocked: &mut Option<u32>, cpus: u32) {
            *blocked = Some(blocked.map_or(cpus, |prior| prior.min(cpus)));
        }
        if job.critical {
            self.critical_blocked = true;
        }
        match job.side {
            Side::Tla => keep_minimum(&mut self.tla, cpus),
            Side::General => {
                keep_minimum(&mut self.general, cpus);
                if !job.ci || config.lend_ci_as_pool {
                    keep_minimum(&mut self.general_lent, cpus);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AdmissionLimit {
    Normal,
    Brake,
    IgnoreSettling,
    IgnoreLoad,
}

impl AdmissionLimit {
    fn with_brake(brake: bool) -> Self {
        if brake {
            Self::Brake
        } else {
            Self::Normal
        }
    }
}

/// The CPUs of a pool, as a count of the same kind as a job's declared CPUs.
fn pool_size(ids: &[CpuId]) -> u32 {
    u32::try_from(ids.len()).unwrap_or(u32::MAX)
}

/// MiB as GiB for a waiting reason: whole when it is, else in tenths (rounded down).
fn gib(mib: u64) -> String {
    let tenths = mib * 10 / 1024;
    if tenths.is_multiple_of(10) {
        (tenths / 10).to_string()
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}
