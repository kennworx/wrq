//! The ledger: the queue of a host and the rules that admit its jobs, as functions over a state
//! value with no Docker (`DESIGN.md`, section 4).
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

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod cpu_reservation;
mod memory_aging;

use cpu_reservation::ReservedCpuRoom;

use crate::disk_guard::DiskSpace;
use crate::host_config::{CpuId, HostConfig};
use crate::job::{JobId, JobKind, JobRequest, Side, Size};
use crate::pinning::pick_dedicated;
use crate::tests_pool::TestsShare;

/// A hold of the whole queue: while it is in force nothing new starts. Running, frozen and paused
/// jobs are untouched and the queue keeps its order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueHold {
    /// When it was set, in Unix milliseconds.
    pub since_ms: u64,
    /// Why, as the operator said; empty when no reason was given.
    pub reason: String,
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
    deadline_ms: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load_hold_since_ms: Option<u64>,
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
    memory_holds: BTreeMap<JobId, u64>,
    #[serde(skip)]
    reservation_now: u64,
    #[serde(skip)]
    cpu_queue_since: BTreeMap<JobId, u64>,
    // Host-local pool choice for the current ready head; rebuilt after restart.
    #[serde(skip)]
    cpu_reserved: Option<(JobId, bool)>,
    /// The hold of the whole queue, when this ledger is the queue (a pool keeps its own).
    #[serde(default)]
    queue_hold: Option<QueueHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    disk_writes: Option<(u64, crate::DiskWriteReading)>,
    /// Latest live pressure reported by this host's runner, not persisted.
    #[serde(skip)]
    pub cpu_pressure: Option<crate::CpuPressure>,
    /// Last known per-CPU busy averages and their coordinator receipt time; not persisted.
    #[serde(skip)]
    pub cpu_loads: Option<(u64, crate::CpuLoads)>,
    #[serde(skip)]
    brake_holding: bool,
    #[serde(skip)]
    lent_brake_holding: bool,
    #[serde(skip)]
    load_at_ms: u64,
    // None until observed; the flag marks an overbooked reservation.
    #[serde(default)]
    pool_starts: std::collections::BTreeMap<JobId, (Option<u64>, bool)>,
    // Coordinator grant time, independent of the receipt and preserved across reclaim.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pool_granted_at: BTreeMap<JobId, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    start_confirm_deadlines: BTreeMap<JobId, StartConfirmation>,
    // Reclaim can reset placement confirmation without restarting the attempt.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ramp_starts_before_reclaim: BTreeMap<JobId, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    tests_reclaimed_at: BTreeMap<JobId, u64>,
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
    #[serde(default)]
    brake_held_ms: u64,
    #[serde(default)]
    brake_held_admissions: u64,
    #[serde(default)]
    last_overbooked_ms: Option<u64>,
    #[serde(default)]
    last_lent_overbooked_ms: Option<u64>,
    #[serde(default)]
    overbooked_admissions: u64,
    #[serde(default)]
    overbooked_ms: u64,
    #[serde(skip)]
    overbooked_since_ms: Option<u64>,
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
    elapsed_secs: u64,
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
    started_ms: Option<u64>,
    buckets: Option<Vec<Option<u64>>>,
    duration: Option<u32>,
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

impl Ledger {
    /// An empty ledger for a host.
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            waiting: Vec::new(),
            running: Vec::new(),
            frozen: Vec::new(),
            next_seq: 0,
            memory_holds: BTreeMap::new(),
            reservation_now: 0,
            cpu_queue_since: BTreeMap::new(),
            cpu_reserved: None,
            queue_hold: None,
            deploy_hold: None,
            deploy_hold_limit_minutes: None,
            disk: Vec::new(),
            image_report: None,
            disk_writes: None,
            state_volume: None,
            cpu_pressure: None,
            cpu_loads: None,
            brake_holding: false,
            lent_brake_holding: false,
            load_at_ms: 0,
            pool_starts: std::collections::BTreeMap::new(),
            pool_granted_at: BTreeMap::new(),
            start_confirm_deadlines: BTreeMap::new(),
            ramp_starts_before_reclaim: BTreeMap::new(),
            tests_reclaimed_at: BTreeMap::new(),
            direct_lent_starts: std::collections::BTreeSet::new(),
            load_freeze_order: std::collections::BTreeMap::new(),
            tests_entry_order: std::collections::BTreeMap::new(),
            no_freeze_ready: false,
            load_transition_sample: None,
            load_sample_end: None,
            load_demand: std::collections::BTreeMap::new(),
            load_profiles: std::collections::BTreeMap::new(),
            brake_seen: std::collections::BTreeSet::new(),
            brake_held_ms: 0,
            brake_held_admissions: 0,
            last_overbooked_ms: None,
            last_lent_overbooked_ms: None,
            overbooked_admissions: 0,
            overbooked_ms: 0,
            overbooked_since_ms: None,
            topology: None,
            rounding_notices: std::collections::BTreeMap::new(),
            counted_cpu: std::collections::BTreeMap::new(),
            cpu_profiles: std::collections::BTreeMap::new(),
            counted_memory: std::collections::BTreeMap::new(),
            reclaims: 0,
            failed_reclaims: 0,
            freezes: 0,
            reclaim_notes: std::collections::BTreeMap::new(),
        }
    }

    /// Update per-CPU load and the hysteretic admission brake.
    pub fn observe_cpu_loads(&mut self, loads: crate::CpuLoads, now_ms: u64) {
        self.observe_cpu_loads_at(loads, now_ms, now_ms);
    }

    /// Store when the window ended, but advance the brake at the time of observation.
    pub fn observe_cpu_loads_at(&mut self, loads: crate::CpuLoads, sampled_ms: u64, now_ms: u64) {
        self.cpu_loads = Some((sampled_ms, loads));
        self.update_load_brake(now_ms);
    }

    fn admission_load(&self, lent: bool) -> Option<crate::PoolLoad> {
        if lent {
            self.pool_load(&self.lent_pool_ids(), self.load_at_ms)
        } else {
            self.pool_load(self.config.home(Side::General), self.load_at_ms)
        }
    }

    fn any_brake(&self) -> bool {
        self.brake_holding || self.lent_brake_holding
    }

    /// Refresh the brake at `now_ms`, even without a new sample, so old readings expire.
    pub fn update_load_brake(&mut self, now_ms: u64) {
        let settings = &self.config.admit_by_load;
        if self.any_brake() {
            self.brake_held_ms += now_ms.saturating_sub(self.load_at_ms);
        }
        self.load_at_ms = now_ms;
        let holding = |lent, was_holding| {
            settings.enabled
                && self.admission_load(lent).is_some_and(|p| {
                    let hold = f64::from(settings.hold_pressure_pct);
                    p.avg10 >= hold
                        || (was_holding
                            && (p.avg10 > f64::from(settings.resume_pressure_pct)
                                || p.avg60 >= hold))
                })
        };
        let lent = self.config.lend_tla_as_pool && holding(true, self.lent_brake_holding);
        self.brake_holding = holding(false, self.brake_holding);
        self.lent_brake_holding = lent;
        if !self.any_brake() {
            self.brake_seen.clear();
        }
    }

    /// Whether to refresh measured use and ramp history for load-aware admission.
    #[must_use]
    pub fn load_history_enabled(&self) -> bool {
        // Declared fits can use actual room even above the overbooking threshold.
        let below = f64::from(self.config.admit_by_load.target_load_pct);
        self.load_overbooking()
            && (self.frozen.iter().any(|f| f.load_pct.is_some())
                || [false, true].into_iter().any(|lent| {
                    (!lent || self.config.lend_tla_as_pool)
                        && self
                            .admission_load(lent)
                            .is_some_and(|p| p.avg10.max(p.avg60) < below)
                }))
    }

    /// Replace the (typical, burst) estimates in milli-CPUs, retaining those of admitted jobs.
    pub fn observe_load_demand(&mut self, demand: std::collections::BTreeMap<JobId, (u64, u64)>) {
        self.load_demand
            .retain(|id, _| self.pool_starts.contains_key(id));
        self.load_demand.extend(demand);
        self.load_profiles
            .retain(|id, _| self.running.iter().any(|a| &a.id == id));
    }

    /// Whether the unconfirmed start launches directly on its reserved lent CPUs.
    #[must_use]
    pub fn starts_on_lent_cpus(&self, id: &JobId) -> bool {
        self.direct_lent_starts.contains(id)
    }

    /// Record clean usage history, measured aggregate CPU in milli-CPUs, and a display name.
    /// Profile buckets use attempt time when known; the grant bounds the ramp reservation.
    pub fn observe_load_profile(
        &mut self,
        id: JobId,
        name: String,
        started_ms: Option<u64>,
        buckets: Option<Vec<Option<u64>>>,
        measured_millis: Option<u64>,
    ) {
        let duration = buckets
            .as_deref()
            .map(|b| crate::cpu_profile::ramp_secs(b, self.config.admit_by_load.ramp_max_secs));
        let quiet_ramp_ended = self
            .load_profiles
            .get(&id)
            .is_some_and(|previous| previous.started_ms == started_ms && previous.quiet_ramp_ended);
        self.load_profiles.insert(
            id,
            LoadProfile {
                name,
                started_ms,
                buckets,
                duration,
                measured_millis,
                recent_peak: measured_millis,
                quiet_ramp_ended,
            },
        );
    }

    /// Whether the coordinator still awaits a start confirmation subject to a deadline.
    #[must_use]
    pub fn awaits_start_confirmation(&self, id: &JobId) -> bool {
        self.start_confirm_deadlines.contains_key(id)
    }

    /// Anchor a pooled grant to its commit time rather than the trial scan's load clock.
    pub fn commit_start_confirmation(&mut self, id: &JobId, now_ms: u64) {
        if let Some(start) = self.start_confirm_deadlines.get_mut(id) {
            self.pool_granted_at.insert(id.clone(), now_ms);
            start.deadline_ms = now_ms.saturating_add(u64::from(start.secs) * 1_000);
        }
    }

    /// Accept a start receipt without settling a lent cpuset move or restarting its ramp.
    pub fn disarm_start_confirmation(&mut self, id: &JobId) -> bool {
        self.start_confirm_deadlines.remove(id).is_some()
    }

    /// The reporting deadline of an outstanding grant, in Unix milliseconds.
    #[must_use]
    pub fn start_confirmation_deadline(&self, id: &JobId) -> Option<u64> {
        self.start_confirm_deadlines
            .get(id)
            .map(|start| start.deadline_ms)
    }

    /// Outstanding grants that are due for runner proof.
    pub fn due_start_confirmations(&self, now_ms: u64) -> impl Iterator<Item = (&JobId, u64)> {
        self.start_confirm_deadlines
            .iter()
            .filter_map(move |(id, start)| {
                (now_ms >= start.deadline_ms).then_some((id, start.deadline_ms))
            })
    }

    /// Whether a report received now would miss the grant's confirmation deadline.
    pub fn start_confirmation_expired(&self, id: &JobId, now_ms: u64) -> bool {
        self.start_confirm_deadlines
            .get(id)
            .is_some_and(|start| now_ms >= start.deadline_ms)
    }

    /// Release proven-closed expired local grants and put their jobs at the tail of their priority.
    pub fn requeue_expired_starts(
        &mut self,
        now_ms: u64,
        proved: impl Fn(&JobId) -> bool,
    ) -> Vec<(JobId, u32)> {
        self.abandon_expired_starts(now_ms, true, proved)
    }

    pub(crate) fn abandon_expired_starts(
        &mut self,
        now_ms: u64,
        local: bool,
        proved: impl Fn(&JobId) -> bool,
    ) -> Vec<(JobId, u32)> {
        let mut expired = Vec::new();
        self.start_confirm_deadlines.retain(|id, start| {
            if now_ms < start.deadline_ms || !proved(id) {
                return true;
            }
            expired.push((id.clone(), start.secs));
            if local {
                let mut entry = start.waiting.clone();
                entry.first = false;
                entry.seq = self.next_seq;
                self.next_seq += 1;
                self.waiting.push(entry);
            }
            false
        });
        if !expired.is_empty() {
            let ids: BTreeSet<_> = expired.iter().map(|(id, _)| id).collect();
            self.running.retain(|job| !ids.contains(&job.id));
            self.frozen.retain(|job| !ids.contains(&job.admission.id));
            for id in ids {
                self.forget_finished(id);
            }
            self.update_load_brake(self.load_at_ms);
            self.record_overbooking(now_ms);
        }
        expired
    }

    /// Confirm the start and begin settling at receipt of the runner's observation.
    pub fn confirm_pool_start(&mut self, id: &JobId, now_ms: u64) -> bool {
        if self.start_confirmation_expired(id, now_ms) {
            return false;
        }
        let lent = self.pool_members(true).any(|job| &job.id == id);
        let Some((start @ None, overbooked)) = self.pool_starts.get_mut(id) else {
            return false;
        };
        *start = Some(now_ms);
        self.start_confirm_deadlines.remove(id);
        self.direct_lent_starts.remove(id);
        if *overbooked {
            if lent {
                self.last_lent_overbooked_ms = Some(now_ms);
            } else {
                self.last_overbooked_ms = Some(now_ms);
            }
        }
        true
    }

    /// Confirm a start from runner observation, which does not prove the lent move succeeded.
    pub fn confirm_tests_start(&mut self, id: &JobId, now_ms: u64) -> bool {
        !self.pool_members(true).any(|job| &job.id == id) && self.confirm_pool_start(id, now_ms)
    }

    /// A reclaim attempt may have moved some or all of a borrower's containers to tests CPUs.
    pub fn note_borrower_may_be_on_tests(&mut self, id: &JobId) -> bool {
        use std::collections::btree_map::Entry;
        let direct = self.direct_lent_starts.remove(id);
        match self.pool_starts.entry(id.clone()) {
            Entry::Occupied(mut entry) => {
                if let Some(at) = entry.get_mut().0.take() {
                    self.ramp_starts_before_reclaim
                        .entry(id.clone())
                        .or_insert(at);
                    true
                } else {
                    direct
                }
            }
            Entry::Vacant(entry) => {
                entry.insert((None, false));
                true
            }
        }
    }

    /// Cumulative milliseconds engaged and admissions held back (once per job per engagement).
    #[must_use]
    pub fn brake_totals(&self) -> (u64, u64) {
        (self.brake_held_ms, self.brake_held_admissions)
    }

    /// Account for time at the last pool allocation, then record the current allocation.
    /// Call after changing pool membership or capacity and before publishing Stats.
    pub fn record_overbooking(&mut self, now_ms: u64) {
        let now_ms = if let Some(since) = self.overbooked_since_ms {
            self.overbooked_ms += now_ms.saturating_sub(since);
            now_ms.max(since)
        } else {
            now_ms
        };
        let lent_overbooked = self.pool_used_by(true) > pool_size(&self.lent_pool_ids());
        self.overbooked_since_ms =
            (self.pool_overbooked_cpus() > 0 || lent_overbooked).then_some(now_ms);
    }

    /// Cumulative milliseconds overbooked and number of overbooked admissions.
    #[must_use]
    pub fn overbooking_totals(&self) -> (u64, u64) {
        (self.overbooked_ms, self.overbooked_admissions)
    }

    fn brake_reason(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> Option<String> {
        if !self.any_brake() {
            return None;
        }
        if job.held
            || self.queue_hold().is_some()
            || self.disk_short().is_some()
            || self.fits_in_order(job, resolved, order, AdmissionLimit::Brake)
        {
            return None;
        }
        let lent = match self.pin_ordered(job, resolved, order, AdmissionLimit::Normal) {
            Some(pin) => {
                self.lent_brake_holding && pin.admission.tests_pool.is_some_and(|s| s.lent)
            }
            None if job.side == Side::Tla
                && self.brake_blocked_reclaim().as_ref() == Some(&job.id) =>
            {
                false
            }
            None => return None,
        };
        let load = self.admission_load(lent)?;
        let settings = &self.config.admit_by_load;
        Some(format!(
            "{}pool load {:.1}% (holding at {}%, releasing at {}%)",
            if lent { "lent " } else { "" },
            load.avg10,
            settings.hold_pressure_pct,
            settings.resume_pressure_pct
        ))
    }

    /// Set the current counted CPU use in thousandths for a job.
    pub fn observe_counted_cpu(&mut self, id: &JobId, milli_cpus: u64) {
        self.counted_cpu.insert(id.clone(), milli_cpus);
    }

    /// Replace a job's profile, elapsed time and live peak for pool admission.
    pub fn observe_cpu_profile(
        &mut self,
        id: &JobId,
        profile: Option<Vec<Option<u64>>>,
        elapsed_secs: u64,
        live: u64,
    ) {
        self.cpu_profiles.insert(
            id.clone(),
            CpuProfileObservation {
                profile,
                elapsed_secs,
                live,
            },
        );
    }

    /// Drop transient profile observations before replacing a host's complete snapshot.
    pub fn clear_cpu_profiles(&mut self) {
        self.cpu_profiles.clear();
    }

    /// Set the current counted memory use in MiB for a job.
    pub fn observe_counted_memory(&mut self, id: &JobId, mib: u64) {
        self.counted_memory.insert(id.clone(), mib);
    }

    /// Record the topology reported by this host's runner. A config reload does not rediscover it;
    /// a changed topology override takes effect when the runner starts again.
    pub fn observe_topology(&mut self, topology: Option<crate::CpuTopology>) {
        self.topology = topology;
    }

    /// The host's reported topology, if available.
    pub fn topology(&self) -> Option<&crate::CpuTopology> {
        self.topology.as_ref()
    }

    /// Internal rounding notice for a running or frozen admission.
    pub fn rounding_notice(&self, id: &JobId) -> Option<&str> {
        self.rounding_notices.get(id).map(String::as_str)
    }

    /// The host config in force.
    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// Replace the host config. Running jobs keep what they hold; the new config applies to the
    /// jobs admitted afterwards. Turning off the start confirmation deadline disarms it for
    /// outstanding grants as well.
    pub fn reload(&mut self, config: HostConfig) {
        if config.admit_by_load.start_confirm_secs == 0 {
            self.start_confirm_deadlines.clear();
        }
        self.config = config;
        self.update_load_brake(self.load_at_ms);
    }

    /// Record what the runner measured. While a filesystem has less free than the config's floor
    /// the ledger admits no new job; running jobs are never touched. An empty list is no guard.
    pub fn observe_disk(&mut self, disk: Vec<DiskSpace>) {
        self.disk = disk;
    }

    /// Record the host runner's last device-write observation.
    pub fn observe_disk_writes(&mut self, reading: Option<crate::DiskWriteReading>, now_ms: u64) {
        self.disk_writes = reading.map(|reading| (now_ms, reading));
    }

    /// The latest device-write observation, if it is under two hours old and from this UTC day.
    #[must_use]
    pub fn disk_writes(&self, now_ms: u64) -> Option<&crate::DiskWriteReading> {
        const HOUR: u64 = 3_600_000;
        let (at, reading) = self.disk_writes.as_ref()?;
        let sample = reading.sampled_at_ms?;
        let fresh = |time: u64| {
            now_ms >= time && now_ms - time < 2 * HOUR && now_ms / (24 * HOUR) == time / (24 * HOUR)
        };
        (fresh(*at) && fresh(sample)).then_some(reading)
    }

    /// Hold the whole queue: no job is admitted until [`Ledger::release_queue`]. Jobs may still be
    /// submitted, and keep their order.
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

    /// The filesystems the runner last measured.
    pub fn disk(&self) -> &[DiskSpace] {
        &self.disk
    }

    /// The first measured filesystem with less free space than the floor, if any.
    pub fn disk_short(&self) -> Option<&DiskSpace> {
        self.disk.iter().find(|space| self.config.disk.short(space))
    }

    /// The running jobs, in the order they were admitted.
    pub fn running(&self) -> &[Admission] {
        &self.running
    }

    /// The memory limits of the running and the frozen jobs, in MiB: a frozen job keeps its memory.
    pub fn held_memory_mib(&self) -> u64 {
        let frozen = self.frozen.iter().map(|job| job.admission.memory_mib);
        self.running
            .iter()
            .map(|running| running.memory_mib)
            .chain(frozen)
            .sum()
    }

    /// The ids of the waiting jobs, in the order they will be considered.
    pub fn waiting_ids(&self) -> Vec<JobId> {
        self.order().into_iter().map(|job| job.id.clone()).collect()
    }

    pub(crate) fn take_pool_queue(&mut self) -> Vec<(crate::PoolJob, bool, bool)> {
        let mut waiting = std::mem::take(&mut self.waiting);
        self.cpu_queue_since.clear();
        self.cpu_reserved = None;
        // A placement trial submits in storage order. The trial ledger reverses `first` jobs.
        waiting.sort_by_key(|job| job.seq);
        waiting.into_iter().map(Waiting::into_pool_job).collect()
    }

    pub(crate) fn take_queue_holds(&mut self) -> (Option<QueueHold>, Option<QueueHold>) {
        (self.queue_hold.take(), self.deploy_hold.take())
    }

    /// The declared CPUs of a waiting container job, if it remains queued.
    pub fn waiting_declared_cpus(&self, id: &JobId) -> Option<u32> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared { .. } => Some(job.demand.resolve(&self.config).cpus),
            _ => None,
        }
    }

    /// The quota a waiting container job would have in a pool, for memory history.
    pub fn waiting_declared_memory_mib(&self, id: &JobId) -> Option<u64> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared { .. } => Some(job.demand.resolve(&self.config).memory_mib),
            _ => None,
        }
    }

    /// The full queued memory demand of a container job with tmpfs, in MiB.
    pub fn queued_tmpfs_memory_mib(&self, id: &JobId) -> Option<u64> {
        self.queued_memory_split(id)
            .map(crate::MemorySplit::total_mib)
    }

    /// The declared memory and tmpfs reservation of a waiting container job with tmpfs.
    pub fn queued_memory_split(&self, id: &JobId) -> Option<crate::MemorySplit> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared {
                memory_mib,
                tmpfs_mib,
                ..
            } if tmpfs_mib != 0 => Some(crate::MemorySplit {
                memory_mib,
                tmpfs_mib,
            }),
            _ => None,
        }
    }

    /// Preview the cap for a container job. A waiting job may get a different grant by admission.
    pub fn preview_container_cap(&self, id: &JobId, declared_mib: u64) -> Option<crate::MemoryCap> {
        let pool_cap = self.config.container_memory_cap_mib();
        let exclusive_cap = self.config.exclusive_container_memory_cap_mib();
        if declared_mib
            <= pool_cap
                .unwrap_or(u64::MAX)
                .min(exclusive_cap.unwrap_or(u64::MAX))
        {
            return None;
        }
        let waiting = self.waiting.iter().find(|job| &job.id == id);
        if waiting.is_some_and(
            |job| matches!(job.demand, Demand::Declared { tmpfs_mib, .. } if tmpfs_mib != 0),
        ) {
            return None;
        }
        let exclusive = waiting
            .is_some_and(|job| !self.waiting_uses_pool(job, &job.demand.resolve(&self.config)));
        let pool_alternative_mib =
            waiting.and_then(|job| self.pool_alternative(job, &job.demand.resolve(&self.config)));
        let cap_mib = if exclusive { exclusive_cap } else { pool_cap }
            .unwrap_or(declared_mib)
            .min(declared_mib);
        (cap_mib < declared_mib || pool_alternative_mib.is_some()).then_some(crate::MemoryCap {
            declared_mib,
            cap_mib,
            exclusive_cpu: Some(exclusive),
            pool_alternative_mib,
        })
    }

    // A full tests pool could still start the job at its lower quota, even if exclusive
    // CPUs are already free and would need more memory.
    fn pool_alternative(&self, job: &Waiting, resolved: &Resolved) -> Option<u64> {
        let pool = self.config.home(Side::General);
        let free = self.free_memory_mib();
        if job.side != Side::General
            || resolved.memory_mib >= resolved.exclusive_memory_mib
            || resolved.exclusive_memory_mib <= free
            || resolved.cpus as usize > pool.len()
            || self.shared_cpu_fits(
                &job.id,
                resolved.cpus,
                pool,
                false,
                AdmissionLimit::with_brake(self.load_overbooking() && self.brake_holding),
            )
        {
            return None;
        }
        let fits_pool = self
            .pool_memory(job, resolved)
            .map_or(resolved.memory_mib <= free, |memory| {
                memory.fits(self.config.usable_memory_mib())
            });
        (fits_pool
            && self
                .pin(job, &resolved.without_memory())
                .is_some_and(|p| p.admission.tests_pool.is_none()))
        .then_some(resolved.memory_mib)
    }

    fn waiting_uses_pool(&self, job: &Waiting, resolved: &Resolved) -> bool {
        if job.side != Side::General
            || resolved.memory_mib > self.config.usable_memory_mib()
            || self.exceeded_tmpfs_cap(resolved, true).is_some()
        {
            return false;
        }
        // When there is no feasible grant now, ignore host memory pressure but keep each
        // route's cap. If CPUs are also unavailable, use the pool quota if it could share.
        self.pin(job, resolved)
            .or_else(|| self.pin(job, &resolved.without_host_memory()))
            .map_or_else(
                || {
                    let (shared, _) = self.cpu_limits(
                        job.side,
                        resolved.may_borrow,
                        self.excludes_from_lent(job),
                    );
                    resolved.cpus as usize <= shared
                },
                |pin| pin.admission.tests_pool.is_some(),
            )
    }

    fn waiting_memory(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        shared: bool,
    ) -> (u64, Option<PoolMemory>) {
        if shared {
            (resolved.memory_mib, self.pool_memory(job, resolved))
        } else {
            (resolved.exclusive_memory_mib, None)
        }
    }

    /// The selected size retained by a queued TLA or Quint demand. Unknown ids and declared
    /// container demands return none; this preserves admission policy across snapshot upgrades.
    pub fn queued_size(&self, id: &JobId) -> Option<Size> {
        match &self.waiting.iter().find(|job| &job.id == id)?.demand {
            Demand::Sized(size)
            | Demand::SizedMemory { size, .. }
            | Demand::Checkpointed { size, .. } => Some(*size),
            Demand::Declared { .. } => None,
        }
    }

    /// Compute one waiting job's resource snapshot without consulting the clock.
    /// `holders` gives timing for running admissions; absent timing is left unknown.
    #[must_use]
    pub fn waiting_numbers(
        &self,
        id: &JobId,
        holders: &[crate::HolderInfo],
    ) -> Option<crate::WaitingNumbers> {
        let order = self.order();
        let position = order.iter().position(|job| &job.id == id)?;
        let job = *order.get(position)?;
        let resolved = job.demand.resolve(&self.config);
        let free_memory = self.free_memory_mib();
        let cpu_only = resolved.without_memory();
        let shared = self.waiting_uses_pool(job, &resolved);
        let show_overbooking = shared && self.load_overbooking();
        let general = self.config.home(Side::General);
        let free_general = general.len().saturating_sub(self.pool_used() as usize);
        let cpu_wait = self.pin_with_brake(job, &cpu_only, false).is_none();
        let (quota, pool_memory) = self.waiting_memory(job, &resolved, shared);
        let usable = self.config.usable_memory_mib();
        let memory_wait = pool_memory
            .as_ref()
            .map_or(quota > free_memory, |m| !m.fits(usable));
        let cpu_holder = |a: &&Admission| {
            (job.side == Side::General && a.tests_pool.is_some())
                || a.cpus
                    .iter()
                    .any(|cpu| self.config.home(job.side).contains(cpu))
                || (job.side == Side::General
                    && a.borrowed
                        .iter()
                        .any(|cpu| self.config.home(Side::Tla).contains(cpu)))
        };
        let cpu_holders = self
            .running
            .iter()
            .filter(|a| {
                (job.side == Side::General && a.tests_pool.is_some())
                    || a.cpus
                        .iter()
                        .any(|cpu| self.config.home(job.side).contains(cpu))
            })
            .count();
        let mut first_end = None;
        let mut complete = !(memory_wait && self.frozen.iter().any(|f| f.admission.memory_mib > 0));
        for admission in self
            .running
            .iter()
            .filter(|a| (cpu_wait && cpu_holder(a)) || (memory_wait && a.memory_mib > 0))
        {
            if let Some(holder) = holders.iter().find(|holder| holder.id == admission.id) {
                if first_end.as_ref().is_none_or(|first: &&crate::HolderInfo| {
                    holder.cap_secs.saturating_sub(holder.elapsed_secs)
                        < first.cap_secs.saturating_sub(first.elapsed_secs)
                }) {
                    first_end = Some(holder);
                }
            } else {
                complete = false;
            }
        }
        let first_end = first_end
            .filter(|_| complete)
            .map(|holder| crate::FirstEnd {
                cap_secs: holder.cap_secs,
                elapsed_secs: holder.elapsed_secs,
                in_secs: Some(holder.cap_secs.saturating_sub(holder.elapsed_secs)),
            });
        let shared_reason = self
            .cpu_reservation_reason(job, &resolved, &order)
            .map(LoadWait::Plain)
            .or_else(|| self.shared_pool_wait(job, &resolved));
        let separate_load_blocker = shared_reason.is_none();
        let load_reason = shared_reason.or_else(|| self.load_wait(job, &resolved, &order));
        Some(crate::WaitingNumbers {
            needs_cpus: cpu_only.cpus,
            cpu_side: job.side,
            free_tla: self.idle(Side::Tla).len(),
            total_tla: self.config.home(Side::Tla).len(),
            free_general,
            total_general: general.len(),
            lent_tla: self
                .running
                .iter()
                .flat_map(|a| &a.borrowed)
                .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
                .count(),
            lending_cap: self.config.borrow_tla_max_cpus as usize,
            lent_holders: self
                .running
                .iter()
                .filter(|a| {
                    a.borrowed
                        .iter()
                        .any(|cpu| self.config.home(Side::Tla).contains(cpu))
                })
                .count(),
            needs_memory_mib: pool_memory.as_ref().map_or(quota, |m| m.needs),
            free_memory_mib: pool_memory
                .as_ref()
                .map_or(free_memory, |m| usable.saturating_sub(m.held)),
            total_memory_mib: usable,
            counted_memory: pool_memory.as_ref().map(|m| crate::WaitingCountedMemory {
                declared_mib: quota,
                margin_mib: m.margin,
            }),
            cpu_holders,
            memory_holders: self.running.iter().filter(|a| a.memory_mib > 0).count()
                + self
                    .frozen
                    .iter()
                    .filter(|a| a.admission.memory_mib > 0)
                    .count(),
            first_end,
            position: position + 1,
            total_waiting: order.len(),
            higher_priority: order
                .iter()
                .take(position)
                .filter(|other| other.priority > job.priority)
                .count(),
            hold: self.queue_hold().cloned(),
            estimate: None,
            counted_cpus: self.waiting_counted_cpus(job, &cpu_only),
            brake_reason: separate_load_blocker
                .then(|| self.brake_reason(job, &resolved, &order))
                .flatten(),
            pool_declared_cpus: show_overbooking.then(|| self.pool_used()),
            pool_overbooked_cpus: show_overbooking.then(|| self.pool_overbooked_cpus()),
            settle_secs: separate_load_blocker
                .then(|| self.settling_wait(job, &resolved, &order))
                .flatten(),
            load_reason_has_room: matches!(load_reason, Some(LoadWait::Room(_))),
            load_reason: load_reason.map(LoadWait::into_text),
            pool_state: self.waiting_pool_state(job),
            waits_for_cpus: cpu_wait,
            waits_for_memory: memory_wait,
            pool_alternative_mib: self.pool_alternative(job, &resolved),
        })
    }

    /// Compute waiting numbers and their first-position estimate using the same ledger snapshot.
    #[must_use]
    pub fn waiting_numbers_with_estimate(
        &self,
        id: &JobId,
        holders: &[crate::HolderInfo],
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::WaitingNumbers> {
        let mut numbers = self.waiting_numbers(id, holders)?;
        numbers.estimate = self
            .expected_start(id, timings)
            .map(|result| crate::WaitingEstimate {
                result,
                interchangeable_cpus: true,
                ignores_lending: true,
                ignores_shares: true,
                first_position_only: true,
            });
        Some(numbers)
    }

    /// Estimate the first-position resource release for a waiting job using caller-supplied
    /// holder history. The estimate treats home CPUs as interchangeable and ignores lending.
    /// Shared CPU pools have no release-time estimate; held jobs and queues have none either.
    #[must_use]
    pub fn expected_start(
        &self,
        id: &JobId,
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::StartEstimate> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        if self.queue_hold().is_some() {
            return Some(crate::StartEstimate::Unavailable {
                reason: "queue held".into(),
            });
        }
        if job.held {
            return Some(crate::StartEstimate::Unavailable {
                reason: "job held".into(),
            });
        }
        if self.disk_short().is_some() {
            return Some(crate::StartEstimate::Unavailable {
                reason: "disk space".into(),
            });
        }
        if job.side == Side::General {
            return Some(crate::StartEstimate::Unavailable {
                reason: "expected start unavailable for shared CPU pools".into(),
            });
        }
        let demand = job.demand.resolve(&self.config);
        let home = self.config.home(job.side);
        let holders: Vec<_> = self
            .running
            .iter()
            .map(|admission| {
                let timing = timings.iter().find(|timing| timing.id == admission.id);
                let typical_secs = timing.and_then(|timing| {
                    crate::typical_wait_holder_duration(&timing.durations_secs, timing.cap_secs)
                        .ok()
                });
                crate::EstimateHolder {
                    name: timing.map_or_else(String::new, |timing| timing.name.clone()),
                    cpus: u32::try_from(
                        admission
                            .cpus
                            .iter()
                            .filter(|cpu| home.contains(cpu))
                            .count(),
                    )
                    .unwrap_or(u32::MAX),
                    memory_mib: admission.memory_mib,
                    elapsed_secs: timing.map_or(0, |timing| timing.elapsed_secs),
                    timing_available: timing.is_some(),
                    typical_secs,
                    samples: timing.map_or(0, |timing| timing.durations_secs.len()),
                }
            })
            .collect();
        Some(crate::estimate_start(&crate::EstimateInput {
            needs_cpus: demand.cpus,
            needs_memory_mib: demand.exclusive_memory_mib,
            free_cpus: u32::try_from(self.idle(job.side).len()).unwrap_or(u32::MAX),
            free_memory_mib: self.free_memory_mib(),
            holders: &holders,
        }))
    }

    /// The current obstacle to admitting a waiting job. This uses the same memory, pinning,
    /// lending and skip-ahead rules as admission. Frozen jobs can report a pending thaw reclaim.
    pub fn waiting_reason(&self, id: &JobId) -> Option<String> {
        if self.is_frozen(id) {
            return self.reclaim_notes.get(id).cloned();
        }
        if let Some(reason) = self.memory_hold_reason(id) {
            return Some(reason);
        }
        let reason = self.obstacle(id)?;
        let reason = if self.brake_holding && reason.starts_with("pool load ") {
            reason
        } else {
            self.reclaim_notes.get(id).cloned().unwrap_or(reason)
        };
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        Some(match self.waiting_pool_state(job) {
            Some(state) => format!("{reason}; {state}"),
            None => reason,
        })
    }

    /// Maximum engine log memory held by running and frozen jobs, in MiB.
    pub fn held_log_reserve_mib(&self) -> u64 {
        self.running
            .iter()
            .chain(self.frozen())
            .fold(0, |sum, admission| {
                let charge = admission.log_reserve_mib;
                sum.saturating_add(if charge == u64::MAX {
                    self.config.reserve_memory_mib()
                } else {
                    charge
                })
            })
    }

    fn log_reserve_fits(&self, job: &Waiting) -> bool {
        job.log_reserve_mib
            <= self
                .config
                .reserve_memory_mib()
                .saturating_sub(self.held_log_reserve_mib())
    }

    fn log_reserve_can_fit(&self, job: &Waiting) -> bool {
        job.log_reserve_mib <= self.config.reserve_memory_mib()
    }

    /// Engine log memory blocker for a waiting job, before ordinary resource numbers.
    pub fn log_reserve_wait(&self, id: &JobId) -> Option<String> {
        let job = self.waiting.iter().find(|job| &job.id == id && !job.held)?;
        if self.queue_hold().is_some() {
            return None;
        }
        self.log_reserve_reason(job)
    }

    fn storage_wait(&self, job: &Waiting) -> Option<String> {
        self.disk_short()
            .map(|_| "disk space".into())
            .or_else(|| self.log_reserve_reason(job))
    }

    fn log_reserve_reason(&self, job: &Waiting) -> Option<String> {
        if job.log_reserve_mib == u64::MAX {
            return Some("memory (logs reserve unknown; saved Compose graph unavailable)".into());
        }
        (!self.log_reserve_fits(job)).then(|| {
            format!(
                "memory (logs {} MiB of the reserve needed, {} MiB already held of {} MiB)",
                job.log_reserve_mib,
                self.held_log_reserve_mib(),
                self.config.reserve_memory_mib()
            )
        })
    }

    fn obstacle(&self, id: &JobId) -> Option<String> {
        let order = self.order();
        let job = order.iter().find(|job| &job.id == id)?;
        if self.queue_hold().is_some() {
            return Some("queue held".into());
        }
        if job.held {
            return Some("job held".into());
        }
        if let Some(reason) = self.storage_wait(job) {
            return Some(reason);
        }
        let resolved = job.demand.resolve(&self.config);
        if let Some(reason) = self.cpu_reservation_reason(job, &resolved, &order) {
            return Some(reason);
        }
        if let Some(reason) = self.shared_pool_wait(job, &resolved) {
            return Some(reason.into_text());
        }
        if let Some(reason) = self.brake_reason(job, &resolved, &order) {
            return Some(reason);
        }
        if let Some(seconds) = self.settling_wait(job, &resolved, &order) {
            return Some(format!("settling ({seconds} s)"));
        }
        if let Some(reason) = self.load_wait(job, &resolved, &order) {
            return Some(reason.into_text());
        }
        if let Some(reason) = self.memory_wait_reason(job, &resolved) {
            return Some(reason);
        }
        if self.pin_with_brake(job, &resolved, false).is_none() {
            if job.side == Side::Tla {
                let borrowers: Vec<_> = self
                    .running
                    .iter()
                    .filter_map(|running| {
                        let count = running
                            .borrowed
                            .iter()
                            .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
                            .count();
                        (count > 0).then_some((&running.id, count))
                    })
                    .collect();
                let idle = self.idle(Side::Tla).len();
                if !borrowers.is_empty()
                    && idle < resolved.cpus as usize
                    && idle + borrowers.iter().map(|(_, count)| count).sum::<usize>()
                        >= resolved.cpus as usize
                {
                    let ids = borrowers
                        .iter()
                        .map(|(id, _)| id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let label = if borrowers.len() == 1 {
                        "a container job"
                    } else {
                        "container jobs"
                    };
                    return Some(format!("TLA CPUs, held by {label} ({ids})"));
                }
            }
            return Some(if job.side == Side::General {
                self.pool_wait_reason(self.config.home(Side::General).len())
            } else {
                "CPUs".into()
            });
        }
        Some(self.admission_wait_reason(job, &resolved, &order).into())
    }

    /// Why `job` has too little memory now, if it has: by counted use for a job joining the tests
    /// pool under `admit_by_history.memory`, else by quotas.
    fn memory_wait_reason(&self, job: &Waiting, resolved: &Resolved) -> Option<String> {
        if let Some(error) = self
            .tmpfs_cap_blocker(job, resolved, AdmissionLimit::with_brake(self.any_brake()))
            .or_else(|| self.check_tmpfs_cap(job, resolved).err())
        {
            return Some(error.to_string());
        }
        if let Some(pool) = self.pool_alternative(job, resolved) {
            return Some(crate::waiting_numbers::pool_or_exclusive(
                pool,
                resolved.exclusive_memory_mib,
                self.free_memory_mib(),
            ));
        }
        let split = resolved.memory_split();
        let room = |mib| {
            if split.is_some() {
                format!("{mib} MiB")
            } else {
                format!("{} GiB", gib(mib))
            }
        };
        let need = |mib| split.map_or_else(|| room(mib), |memory| memory.to_string());
        let usable = self.config.usable_memory_mib();
        let limit = split.map_or_else(String::new, |_| format!(" of {usable} MiB"));
        let (quota, pool_memory) =
            self.waiting_memory(job, resolved, self.waiting_uses_pool(job, resolved));
        if let Some(memory) = pool_memory {
            return (!memory.fits(usable)).then(|| {
                format!(
                    "memory ({} counted plus {} overrun margin, {} free{limit})",
                    need(memory.needs),
                    room(memory.margin),
                    room(usable.saturating_sub(memory.held))
                )
            });
        }
        let free = self.free_memory_mib();
        (quota > free).then(|| {
            format!(
                "memory ({} needed, {} free{limit})",
                need(quota),
                room(free)
            )
        })
    }

    /// Restore a missing job-file name on an older waiting record.
    pub fn restore_waiting_name(&mut self, id: &JobId, name: &str) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            if job.name.is_none() {
                job.name = Some(name.to_owned());
            }
        }
    }

    /// Restore the charge for a job saved before the ledger recorded engine log reservations.
    pub fn restore_log_reserve(&mut self, id: &JobId, mib: impl Fn() -> u64) {
        for job in self.waiting.iter_mut().filter(|job| &job.id == id) {
            if job.log_reserve_mib == 0 {
                job.log_reserve_mib = mib();
            }
        }
        for admission in self
            .running
            .iter_mut()
            .chain(self.frozen.iter_mut().map(|job| &mut job.admission))
        {
            if &admission.id == id && admission.log_reserve_mib == 0 {
                admission.log_reserve_mib = mib();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn waiting_name(&self, id: &JobId) -> Option<&str> {
        self.waiting
            .iter()
            .find(|job| &job.id == id)?
            .name
            .as_deref()
    }

    /// Put a job in the queue, or refuse it.
    pub fn submit(&mut self, request: JobRequest) -> Result<(), SubmitError> {
        self.submit_inner(request, None, false, false, 0, 0)
    }

    /// Submit with its job-file name for per-job host policy.
    pub fn submit_named(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(request, name, false, false, 0, 0)
    }

    /// Submit a named container job with memory reserved for its tmpfs mounts.
    pub fn submit_with_tmpfs(
        &mut self,
        request: JobRequest,
        name: &str,
        tmpfs_mib: u64,
    ) -> Result<(), SubmitError> {
        self.submit_with_log_reserve(request, name, tmpfs_mib, 0)
    }

    /// Queue a job with its cgroup tmpfs grant and separate host log reserve charge.
    pub fn submit_with_log_reserve(
        &mut self,
        request: JobRequest,
        name: &str,
        tmpfs_mib: u64,
        log_reserve_mib: u64,
    ) -> Result<(), SubmitError> {
        self.submit_inner(
            request,
            Some(name),
            false,
            false,
            tmpfs_mib,
            log_reserve_mib,
        )
    }

    pub(crate) fn submit_inner(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
        first: bool,
        ci: bool,
        tmpfs_mib: u64,
        log_reserve_mib: u64,
    ) -> Result<(), SubmitError> {
        let known = |id: &JobId| {
            self.waiting.iter().any(|job| &job.id == id)
                || self.running.iter().any(|job| &job.id == id)
                || self.frozen.iter().any(|job| &job.admission.id == id)
        };
        if known(&request.id) {
            return Err(SubmitError::DuplicateId(request.id));
        }
        let demand = demand_of(&request, tmpfs_mib)?;
        let waiting = Waiting {
            first,
            critical: false,
            side: request.kind.side(),
            priority: request
                .priority
                .unwrap_or_else(|| request.kind.default_priority()),
            seq: self.next_seq,
            id: request.id,
            name: name.map(str::to_owned),
            demand,
            held: false,
            ci,
            log_reserve_mib,
        };
        self.check_fits(&waiting)?;
        self.waiting.push(waiting);
        self.next_seq += 1;
        Ok(())
    }

    /// Mark a queued job as critical so it bypasses numeric priority, non-critical
    /// reservations, and skip-ahead.
    pub fn mark_critical(&mut self, id: &JobId) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.critical = true;
        }
    }

    /// Queue a CI job, excluded from the lent pool unless the host opts in.
    pub fn submit_ci(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(request, name, false, true, 0, crate::ENGINE_LOG_CAP_MIB)
    }

    /// Restore the CI marker for a queued job from an older ledger.
    pub fn mark_ci(&mut self, id: &JobId) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.ci = true;
        }
    }

    /// Requeue an explicit checkpoint recovery ahead of ordinary waiting jobs. Admission still
    /// obeys CPU, memory, home CPU and lending constraints; running jobs are never interrupted.
    pub fn submit_first(&mut self, request: JobRequest) -> Result<(), SubmitError> {
        self.submit_inner(request, None, true, false, 0, 0)
    }

    /// Requeue a named checkpoint recovery ahead of ordinary waiting jobs.
    pub fn submit_first_named(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(request, name, true, false, 0, crate::ENGINE_LOG_CAP_MIB)
    }

    /// Admit the first waiting job that may start, if any.
    pub fn admit_next(&mut self) -> Option<Admission> {
        self.admit_matching(|_| true)
    }

    /// Admit the first eligible job accepted by `ready`, leaving other jobs queued. Their home
    /// CPUs remain protected by the normal lending rules.
    pub fn admit_matching(&mut self, ready: impl Fn(&JobId) -> bool) -> Option<Admission> {
        let now_ms = self.load_at_ms;
        self.admit_if(ready, |_| true, || (None, now_ms))
    }

    /// Check a fitting candidate, then read pool load and time before reserving tests pool CPUs.
    pub fn admit_if(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        selected: impl FnMut(&JobId) -> bool,
        observe: impl FnOnce() -> (Option<crate::CpuLoads>, u64),
    ) -> Option<Admission> {
        self.admit_for_start(ready, selected, observe)
            .map(|(admission, _)| admission)
    }

    /// Admit a fitting candidate, retaining its original queue entry for a proven non-start.
    pub fn admit_for_start(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        mut selected: impl FnMut(&JobId) -> bool,
        observe: impl FnOnce() -> (Option<crate::CpuLoads>, u64),
    ) -> Option<(Admission, UnstartedAdmission)> {
        if self.disk_short().is_some() || self.queue_hold().is_some() {
            return None;
        }
        let mut smallest_blocked = SmallestBlocked::default();
        let mut chosen = None;
        let mut held = Vec::new();
        let brake = self.any_brake();
        let mut unbraked = SmallestBlocked::default();
        let (order, reservation) = self.reservation_order();
        let limit = AdmissionLimit::with_brake(brake);
        for job in order {
            if job.held || !self.log_reserve_can_fit(job) || !ready(&job.id) {
                continue;
            }
            let resolved = job.demand.resolve(&self.config);
            let fits_without_brake = brake
                && self
                    .pin_in_order(job, &resolved, &unbraked, AdmissionLimit::Normal)
                    .is_some();
            if brake && !fits_without_brake {
                unbraked.record(job, resolved.cpus, &self.config);
            }
            let guard = reservation.as_ref().and_then(|r| r.protects(self, job));
            let pin = self.pin_in_order(job, &resolved, &smallest_blocked, limit);
            let pin = if let Some(normal) = pin {
                let Some(allowed) =
                    self.pin_preserving_cpu_room(job, &resolved, limit, normal, guard)
                else {
                    continue;
                };
                Some(allowed)
            } else {
                None
            };
            match pin {
                Some(admission)
                    if self
                        .memory_holder(job, admission.admission.memory_mib)
                        .is_some() => {}
                Some(admission) if selected(&job.id) => {
                    chosen = Some((
                        admission,
                        resolved.cpus,
                        guard,
                        UnstartedAdmission(job.clone()),
                    ));
                    break;
                }
                Some(_) => (),
                None => {
                    if fits_without_brake {
                        held.push(job.id.clone());
                    }
                    smallest_blocked.record(job, resolved.cpus, &self.config);
                }
            }
        }
        self.cpu_reserved = reservation
            .as_ref()
            .map(cpu_reservation::CpuReservation::choice);
        for id in held {
            self.note_brake_hold(id);
        }
        let (result, requested, guard, unstarted) = chosen?;
        let PinResult {
            mut admission,
            rounding_notice,
        } = result;
        let pool_time = if let Some(share) = admission.tests_pool.as_ref() {
            let (loads, now_ms) = observe();
            if let Some(loads) = loads {
                self.observe_cpu_loads(loads, now_ms);
            } else {
                self.update_load_brake(now_ms);
            }
            if !self.confirm_pool_load(&admission, share, guard) {
                return None;
            }
            Some(now_ms)
        } else {
            None
        };
        if let Some(notice) = rounding_notice {
            admission.cpu_rounded_from = Some(requested);
            self.rounding_notices.insert(admission.id.clone(), notice);
        }
        self.forget_waiting_notes(&admission.id);
        self.running.push(admission.clone());
        if let Some((now_ms, share)) = pool_time.zip(admission.tests_pool.as_ref()) {
            self.note_pool_admission(&admission.id, share, now_ms);
            self.set_start_confirmation(&unstarted.0, now_ms);
        }
        self.waiting.retain(|job| job.id != admission.id);
        self.update_load_brake(self.load_at_ms);
        Some((admission, unstarted))
    }

    fn confirm_pool_load(
        &mut self,
        admission: &Admission,
        share: &TestsShare,
        reservation: Option<ReservedCpuRoom>,
    ) -> bool {
        let fits = !self.load_overbooking()
            || (self.load_cpu_fits(share.cpus, &share.ids, share.lent, AdmissionLimit::Normal)
                && reservation.is_none_or(|pool| pool.permits(self, admission, share)));
        let held = self.pool_braked(share.lent);
        if fits && held {
            self.note_brake_hold(admission.id.clone());
        }
        fits && !held
    }

    fn set_start_confirmation(&mut self, waiting: &Waiting, now_ms: u64) {
        let secs = self.config.admit_by_load.start_confirm_secs;
        // Forgejo claims an existing grant through a separate protocol.
        if secs != 0 && !waiting.ci {
            self.start_confirm_deadlines.insert(
                waiting.id.clone(),
                StartConfirmation {
                    waiting: waiting.clone(),
                    deadline_ms: now_ms.saturating_add(u64::from(secs) * 1_000),
                    secs,
                },
            );
        }
    }

    fn note_pool_admission(&mut self, id: &JobId, share: &TestsShare, now_ms: u64) {
        self.record_overbooking(now_ms);
        let overbooked =
            self.load_overbooking() && self.pool_used_by(share.lent) > pool_size(&share.ids);
        self.pool_starts.insert(id.clone(), (None, overbooked));
        self.pool_granted_at.insert(id.clone(), now_ms);
        if share.lent {
            self.direct_lent_starts.insert(id.clone());
        }
        self.overbooked_admissions += u64::from(overbooked);
        if !share.lent {
            self.note_tests_entry(id, overbooked);
        }
    }

    fn note_tests_entry(&mut self, id: &JobId, legacy_eligible: bool) {
        // Fallback builds use presence in load_freeze_order as eligibility, not just rank.
        let order = self.tests_entry_order.values().copied().max().unwrap_or(0) + 1;
        self.tests_entry_order.insert(id.clone(), order);
        if legacy_eligible {
            let order = self.load_freeze_order.values().copied().max().unwrap_or(0) + 1;
            self.load_freeze_order.insert(id.clone(), order);
        }
    }

    /// Backfill tests entry order for confirmed reclaims using their saved move times, if known.
    /// Keep existing ranks in order. Place a recovered borrower ahead in freeze priority only
    /// where the saved timestamps show that the ranked job had already joined tests.
    pub fn restore_reclaimed_load_freeze(
        &mut self,
        reclaimed: &std::collections::BTreeMap<JobId, Option<u64>>,
    ) -> bool {
        if reclaimed
            .keys()
            .all(|id| self.load_freeze_order.contains_key(id))
        {
            return false;
        }
        let mut ranked: Vec<_> = self.load_freeze_order.iter().collect();
        ranked.sort_unstable_by_key(|(_, order)| **order);
        let ranked_time = |id: &JobId| {
            reclaimed
                .get(id)
                .copied()
                .unwrap_or_else(|| self.pool_starts.get(id).and_then(|&(at, _)| at))
        };
        let mut missing = Vec::new();
        for (id, &at) in reclaimed {
            if !self.load_freeze_order.contains_key(id) {
                let index = ranked
                    .iter()
                    .position(
                        |(id, _)| !matches!((ranked_time(id), at), (Some(a), Some(b)) if a < b),
                    )
                    .unwrap_or(ranked.len());
                missing.push((index, at, id));
            }
        }
        // Equal or missing times keep ranked jobs newer; break ties among backfills by ID.
        missing.sort_unstable();
        let mut order: Vec<_> = ranked.into_iter().map(|(id, _)| id).collect();
        for (index, _, id) in missing.into_iter().rev() {
            order.insert(index, id);
        }
        self.load_freeze_order = order.into_iter().cloned().zip(1..).collect();
        true
    }

    /// Plan a reclaim without changing the ledger or the running containers.
    #[must_use]
    pub fn reclaim_plan(&self, id: &JobId) -> Option<ReclaimPlan> {
        self.reclaim_plan_with_brake(id, self.brake_holding)
    }

    fn reclaim_plan_with_brake(&self, id: &JobId, brake: bool) -> Option<ReclaimPlan> {
        let (plan, job, memory_mib) = self.reclaim_trial(id, brake)?;
        (self.log_reserve_fits(job) && self.memory_holder(job, memory_mib).is_none())
            .then_some(plan)
    }

    fn reclaim_trial(&self, id: &JobId, brake: bool) -> Option<(ReclaimPlan, &Waiting, u64)> {
        if self.disk_short().is_some()
            || self.queue_hold().is_some()
            || self.pool_overload_hold(false).is_some()
        {
            return None;
        }
        let job = self
            .waiting
            .iter()
            .find(|j| &j.id == id && j.side == Side::Tla && !j.held)?;
        let resolved = job.demand.resolve(&self.config);
        if self.pin_with_brake(job, &resolved, false).is_some() {
            return None;
        }
        let general_cpus = self.config.home(Side::General).to_vec();
        let borrowers: Vec<_> = self
            .running
            .iter()
            .filter(|a| a.tests_pool.as_ref().is_some_and(|s| s.lent))
            .map(|a| a.id.clone())
            .collect();
        if borrowers.is_empty() {
            return None;
        }
        let mut moved = self.clone();
        for admission in &mut moved.running {
            if let Some(share) = admission.tests_pool.as_mut().filter(|s| s.lent) {
                share.ids.clone_from(&general_cpus);
                share.lent = false;
            }
        }
        let admission = moved.pin_with_brake(job, &resolved, brake)?.admission;
        let model_cpus = admission.cpus;
        let overlapping: Vec<_> = self
            .running
            .iter()
            .filter(|a| {
                a.tests_pool
                    .as_ref()
                    .is_some_and(|s| s.lent && s.ids.iter().any(|cpu| model_cpus.contains(cpu)))
            })
            .map(|a| a.id.clone())
            .collect();
        let borrowers = if overlapping.is_empty() {
            borrowers
        } else {
            overlapping
        };
        let lent_cpus = moved
            .idle(Side::Tla)
            .into_iter()
            .filter(|cpu| !model_cpus.contains(cpu))
            .collect();
        let plan = ReclaimPlan {
            job: id.clone(),
            borrowers,
            general_cpus,
            model_cpus,
            lent_cpus,
        };
        Some((plan, job, admission.memory_mib))
    }

    /// The plan of the model job that only the lent pool holds back, chosen as admission chooses:
    /// in queue order, skipping a job that is not smaller than a blocked one of its side. Where an
    /// earlier job could be admitted as it is, there is nothing to reclaim yet.
    #[must_use]
    pub fn next_reclaim(&self) -> Option<ReclaimPlan> {
        self.next_reclaim_matching(&|_| true, self.any_brake())
    }

    pub(crate) fn trial_reclaim(&mut self, ready: &impl Fn(&JobId) -> bool) -> Option<ReclaimPlan> {
        if self.thaw_reclaim().is_some() {
            return None;
        }
        let plan = self.next_reclaim_matching(ready, self.any_brake())?;
        self.apply_reclaim(&plan).then_some(plan)
    }

    /// Choose a reclaim and record any otherwise eligible reclaim held by the brake.
    pub fn select_reclaim(&mut self) -> Option<ReclaimPlan> {
        if let Some(id) = self.brake_blocked_reclaim() {
            self.note_brake_hold(id);
        }
        self.thaw_reclaim().or_else(|| self.next_reclaim())
    }

    fn lent_overlaps(&self, cpus: &[CpuId]) -> bool {
        self.pool_members(true).any(|a| {
            a.tests_pool
                .as_ref()
                .is_some_and(|s| s.ids.iter().any(|cpu| cpus.contains(cpu)))
        })
    }

    /// The reclaim needed by the first pending thaw whose original IDs are otherwise free.
    #[must_use]
    pub fn thaw_reclaim(&self) -> Option<ReclaimPlan> {
        let general_cpus = self.config.home(Side::General);
        let busy = self.busy();
        let model = self.frozen.iter().find(|job| {
            let cpus = &job.admission.cpus;
            job.thaw
                && self.lent_overlaps(cpus)
                && cpus
                    .iter()
                    .all(|cpu| !busy.contains(cpu) && !general_cpus.contains(cpu))
        })?;
        let model_cpus = &model.admission.cpus;
        Some(ReclaimPlan {
            job: model.admission.id.clone(),
            borrowers: self.pool_members(true).map(|job| job.id.clone()).collect(),
            general_cpus: general_cpus.to_vec(),
            model_cpus: model_cpus.clone(),
            lent_cpus: self
                .idle(Side::Tla)
                .into_iter()
                .filter(|cpu| !model_cpus.contains(cpu))
                .collect(),
        })
    }

    fn note_brake_hold(&mut self, id: JobId) {
        self.brake_held_admissions += u64::from(self.brake_seen.insert(id));
    }

    /// Retain hold observations from a placement trial without retaining its reservations.
    pub(crate) fn record_trial_brake_holds(&mut self, trial: &Self) {
        for id in &trial.brake_seen {
            self.note_brake_hold(id.clone());
        }
    }

    /// Save a pool choice even if this host offered no admission or lost placement.
    pub(crate) fn record_trial_cpu_reservation(
        &mut self,
        trial: &Self,
        admission: Option<&Admission>,
    ) {
        // A trial's admission may not commit; only the actual start clears this choice.
        if !admission.is_some_and(|a| {
            self.cpu_reserved
                .as_ref()
                .is_some_and(|(head, _)| *head == a.id)
        }) {
            self.cpu_reserved.clone_from(&trial.cpu_reserved);
        }
    }

    pub(crate) fn forget_waiting_notes(&mut self, id: &JobId) {
        self.cpu_queue_since.remove(id);
        if self
            .cpu_reserved
            .as_ref()
            .is_some_and(|(head, _)| head == id)
        {
            self.cpu_reserved = None;
        }
        self.brake_seen.remove(id);
        self.reclaim_notes.remove(id);
        self.memory_holds.remove(id);
    }

    /// Keep the live host's waiting notes when committing the winning placement trial.
    pub(crate) fn take_waiting_notes(&mut self, host: &mut Self) {
        self.brake_seen = std::mem::take(&mut host.brake_seen);
        self.brake_held_admissions = host.brake_held_admissions;
        self.reclaim_notes = std::mem::take(&mut host.reclaim_notes);
        self.memory_holds = std::mem::take(&mut host.memory_holds);
        // Draining the trial queue removed its ages. The live queue owns them until commit.
        self.cpu_queue_since = std::mem::take(&mut host.cpu_queue_since);
        self.cpu_reserved = host.cpu_reserved.take();
    }

    fn brake_blocked_reclaim(&self) -> Option<JobId> {
        if !self.brake_holding
            || !self
                .running
                .iter()
                .any(|a| a.tests_pool.as_ref().is_some_and(|s| s.lent))
        {
            return None;
        }
        let plan = self.next_reclaim_matching(&|_| true, false)?;
        self.reclaim_plan(&plan.job).is_none().then_some(plan.job)
    }

    fn next_reclaim_matching(
        &self,
        ready: &impl Fn(&JobId) -> bool,
        brake: bool,
    ) -> Option<ReclaimPlan> {
        if self.disk_short().is_some() || self.queue_hold().is_some() {
            return None;
        }
        let mut smallest_blocked = SmallestBlocked::default();
        let (order, reservation) = self.reservation_order();
        let limit = AdmissionLimit::with_brake(brake);
        for job in order {
            let resolved = job.demand.resolve(&self.config);
            if job.held || !self.log_reserve_can_fit(job) || !ready(&job.id) {
                continue;
            }
            if let Some(normal) = self.pin_in_order(job, &resolved, &smallest_blocked, limit) {
                let guard = reservation.as_ref().and_then(|r| r.protects(self, job));
                let Some(pin) = self.pin_preserving_cpu_room(job, &resolved, limit, normal, guard)
                else {
                    continue;
                };
                if self.memory_holder(job, pin.admission.memory_mib).is_some() {
                    continue;
                }
                return None;
            }
            if smallest_blocked.allows_home(job, resolved.cpus) {
                if let Some(plan) = self.reclaim_plan_with_brake(&job.id, brake) {
                    return Some(plan);
                }
            }
            smallest_blocked.record(job, resolved.cpus, &self.config);
        }
        None
    }

    /// How many reclaims have been applied.
    #[must_use]
    pub fn reclaims(&self) -> u64 {
        self.reclaims
    }

    /// Number of unsuccessful reclaim attempts, including retries.
    #[must_use]
    pub fn failed_reclaims(&self) -> u64 {
        self.failed_reclaims
    }

    /// Forget every reclaim failure: nothing is held back by the lent pool any more.
    pub fn clear_reclaim_notes(&mut self) {
        self.reclaim_notes.clear();
    }

    /// Say why a waiting model job's reclaim could not move its borrowers (shown as the job's
    /// waiting reason), or clear it with `None`.
    pub fn note_reclaim(&mut self, id: &JobId, note: Option<String>) {
        match note {
            Some(note) => {
                self.failed_reclaims += 1;
                self.reclaim_notes.insert(id.clone(), note)
            }
            None => self.reclaim_notes.remove(id),
        };
    }

    /// Explain an in-flight reclaim without counting it as a failure.
    pub fn note_reclaim_wait(&mut self, id: &JobId, note: String) {
        self.reclaim_notes.insert(id.clone(), note);
    }

    /// Commit a still-current plan after the runner has moved all borrowers, and count it.
    pub fn apply_reclaim(&mut self, plan: &ReclaimPlan) -> bool {
        self.apply_reclaim_at(plan, self.load_at_ms)
    }

    /// Commit a reclaim with the coordinator time by which all moves were confirmed.
    pub fn apply_reclaim_at(&mut self, plan: &ReclaimPlan, now_ms: u64) -> bool {
        if self.thaw_reclaim().as_ref() != Some(plan)
            && self.reclaim_plan(&plan.job).as_ref() != Some(plan)
        {
            return false;
        }
        self.reclaims += 1;
        for admission in &mut self.running {
            if plan.borrowers.contains(&admission.id) {
                if let Some(share) = admission.tests_pool.as_mut() {
                    share.ids.clone_from(&plan.general_cpus);
                    share.lent = false;
                    self.tests_reclaimed_at.insert(admission.id.clone(), now_ms);
                }
            }
        }
        // Keep the original ramp clock, but don't carry lent settling to tests.
        for id in &plan.borrowers {
            self.note_borrower_may_be_on_tests(id);
            self.pool_starts.insert(id.clone(), (None, false));
            self.note_tests_entry(id, true);
        }
        true
    }

    /// The lent pool's present CPU ids, including existing borrowers after lending is disabled.
    pub fn lent_pool_ids(&self) -> Vec<CpuId> {
        if self.config.lend_tla_as_pool {
            return self.idle(Side::Tla);
        }
        self.running
            .iter()
            .filter_map(|job| job.tests_pool.as_ref().filter(|share| share.lent))
            .flat_map(|share| share.ids.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Record each borrower's eligible growth before moving any containers. The name lookup
    /// supplies the declaration name used for CPU policy overrides. Return only changed cpusets.
    pub fn grow_lent_pool<'a>(
        &mut self,
        name: impl Fn(&JobId) -> Option<&'a str>,
    ) -> Vec<(JobId, Vec<CpuId>)> {
        let idle = self.idle(Side::Tla);
        let mut changed = Vec::new();
        for admission in &mut self.running {
            let Some(share) = admission
                .tests_pool
                .as_mut()
                .filter(|share| share.lent && share.ids.iter().all(|id| idle.contains(id)))
            else {
                continue;
            };
            let policy = Self::cpu_policy(&self.config, name(&admission.id)).kind_policy();
            let ids: Vec<_> = idle
                .iter()
                .copied()
                .filter(|id| {
                    share.ids.contains(id)
                        || Self::lent_cpu_fits(policy, self.topology.as_ref(), *id)
                })
                .collect();
            if ids.len() > share.ids.len() {
                share.ids.clone_from(&ids);
                changed.push((admission.id.clone(), ids));
            }
        }
        changed
    }

    /// Admit every job that may start now, in the order they were admitted.
    pub fn admit_all(&mut self) -> Vec<Admission> {
        std::iter::from_fn(|| self.admit_next()).collect()
    }

    /// Hold the admission until cleanup, pinning lent CPUs instead of leaving a movable share.
    /// Load freezes retain their own hold and runner identity.
    pub fn hold_lost_capacity(&mut self, id: &JobId, launch: &[CpuId]) -> bool {
        if self.load_frozen_pct(id).is_some() {
            return false;
        }
        let Some(admission) = self
            .running
            .iter_mut()
            .chain(self.frozen.iter_mut().map(|job| &mut job.admission))
            .find(|admission| &admission.id == id)
        else {
            return false;
        };
        if let Some(share) = admission.tests_pool.as_ref().filter(|share| share.lent) {
            admission.cpus.clone_from(&share.ids);
            admission.cpus.extend_from_slice(launch);
            admission.cpus.sort_unstable();
            admission.cpus.dedup();
            admission.tests_pool = None;
        }
        if let Some(index) = self.frozen.iter().position(|job| &job.admission.id == id) {
            self.running.push(self.frozen.remove(index).admission);
        }
        true
    }

    /// Preserve a lost attempt's reservation under a key distinct from its requeued job.
    pub(crate) fn retire_lost_capacity(&mut self, id: &JobId, retired: JobId, launch: &[CpuId]) {
        self.hold_lost_capacity(id, launch);
        let admission = self
            .running()
            .iter()
            .chain(self.frozen())
            .find(|admission| &admission.id == id)
            .cloned();
        if let Some(mut admission) = admission {
            self.finish(id);
            admission.id = retired;
            // A detached reservation must not be treated as a movable or freeze-ready job.
            if let Some(share) = admission.tests_pool.take() {
                admission.cpus = share.ids;
            }
            self.running.push(admission);
        }
    }

    /// Calculate a smaller CI grant without changing the ledger or freeing capacity.
    /// Keep exclusive whole cores and borrowed CPU sets intact; the runner can still lower their quota.
    pub fn ci_claim_grant(
        &self,
        previous: &Admission,
        id: JobId,
        cpus: u32,
        memory_mib: u64,
    ) -> Option<Admission> {
        if cpus == 0
            || cpus as usize > previous.cpu_count()
            || memory_mib == 0
            || memory_mib < previous.tmpfs_mib
            || memory_mib > previous.memory_mib
        {
            return None;
        }
        let mut grant = previous.clone();
        grant.id = id;
        grant.memory_mib = memory_mib;
        if let Some(share) = &mut grant.tests_pool {
            share.cpus = cpus;
        } else if self.topology.is_none()
            && grant.cpu_rounded_from.is_none()
            && grant.borrowed.is_empty()
        {
            grant.cpus.truncate(cpus as usize);
        }
        Some(grant)
    }

    /// Replace a running CI grant after the runner has applied the new limits. Refuse a stale
    /// grant or a collision with another running or frozen attempt. Leave a different launch
    /// target's subsequent requeue to the forge poll.
    pub fn reconcile_ci_admission(&mut self, previous: &Admission, claimed: Admission) -> bool {
        let cpus = u32::try_from(claimed.cpu_count()).unwrap_or(0);
        let id = &claimed.id.clone();
        let old = &previous.id;
        if self
            .ci_claim_grant(previous, id.clone(), cpus, claimed.memory_mib)
            .as_ref()
            != Some(&claimed)
            || (id != old
                && (self.running.iter().any(|grant| &grant.id == id)
                    || self.frozen.iter().any(|grant| &grant.admission.id == id)))
        {
            return false;
        }
        let Some(current) = self.running.iter_mut().find(|grant| **grant == *previous) else {
            return false;
        };
        *current = claimed;
        if id != old {
            self.withdraw(id);
            move_ci_entry(&mut self.pool_starts, old, id);
            move_ci_entry(&mut self.pool_granted_at, old, id);
            move_ci_entry(&mut self.ramp_starts_before_reclaim, old, id);
            move_ci_entry(&mut self.tests_reclaimed_at, old, id);
            move_ci_entry(&mut self.load_freeze_order, old, id);
            move_ci_entry(&mut self.tests_entry_order, old, id);
            move_ci_entry(&mut self.rounding_notices, old, id);
            if self.direct_lent_starts.remove(old) {
                self.direct_lent_starts.insert(id.clone());
            }
        }
        self.forget_waiting_notes(old);
        self.counted_cpu.remove(old);
        self.counted_memory.remove(old);
        self.cpu_profiles.remove(old);
        self.load_demand.remove(old);
        self.load_profiles.remove(old);
        self.update_load_brake(self.load_at_ms);
        true
    }

    /// A running or frozen job has ended: free its CPUs and memory. `false` when no such job runs.
    pub fn finish(&mut self, id: &JobId) -> bool {
        let before = self.running.len() + self.frozen.len();
        self.running.retain(|job| &job.id != id);
        self.frozen.retain(|job| &job.admission.id != id);
        let removed = self.running.len() + self.frozen.len() < before;
        if removed {
            self.forget_finished(id);
            self.update_load_brake(self.load_at_ms);
        }
        removed
    }

    fn forget_finished(&mut self, id: &JobId) {
        self.rounding_notices.remove(id);
        self.cpu_profiles.remove(id);
        self.counted_cpu.remove(id);
        self.counted_memory.remove(id);
        self.pool_starts.remove(id);
        self.pool_granted_at.remove(id);
        self.start_confirm_deadlines.remove(id);
        self.ramp_starts_before_reclaim.remove(id);
        self.tests_reclaimed_at.remove(id);
        self.load_freeze_order.remove(id);
        self.tests_entry_order.remove(id);
        self.direct_lent_starts.remove(id);
        self.load_demand.remove(id);
        self.load_profiles.remove(id);
    }

    /// Hold a waiting job: it stays queued but admission skips it. `false` when no such job waits.
    pub fn hold(&mut self, id: &JobId) -> bool {
        self.set_held(id, true)
    }

    /// Release a held job. `false` when no such job waits.
    pub fn release(&mut self, id: &JobId) -> bool {
        self.set_held(id, false)
    }

    fn set_held(&mut self, id: &JobId, held: bool) -> bool {
        self.waiting
            .iter_mut()
            .find(|job| &job.id == id)
            .map(|job| job.held = held)
            .is_some()
    }

    /// Freeze a running job: its CPUs are free at once, its memory stays counted. Freezing a job
    /// that is already frozen cancels a pending unfreeze. `false` when no such job runs or is frozen.
    pub fn freeze(&mut self, id: &JobId) -> bool {
        self.freeze_with_confirmation(id, true)
    }

    /// Request a local freeze without offering its CPUs to lent borrowers yet.
    pub fn freeze_pending(&mut self, id: &JobId) -> bool {
        self.freeze_with_confirmation(id, false)
    }

    /// Require fresh runner evidence for saved manual freezes before lending their CPU IDs.
    pub fn reconfirm_manual_freezes(&mut self) {
        for job in &mut self.frozen {
            if job.overload.is_none() {
                job.pause_confirmed = false;
            }
        }
    }

    /// Record the runner's observation of a manual pause.
    pub fn observe_manual_freeze(&mut self, id: &JobId, paused: bool) -> bool {
        self.frozen
            .iter_mut()
            .find(|job| &job.admission.id == id && job.overload.is_none())
            .is_some_and(|job| std::mem::replace(&mut job.pause_confirmed, paused) != paused)
    }

    fn freeze_with_confirmation(&mut self, id: &JobId, pause_confirmed: bool) -> bool {
        if let Some(frozen) = self.frozen.iter_mut().find(|job| &job.admission.id == id) {
            frozen.thaw = false;
            self.reclaim_notes.remove(id);
            return true;
        }
        let Some(index) = self.running.iter().position(|job| &job.id == id) else {
            return false;
        };
        let admission = self.running.remove(index);
        self.frozen.push(Frozen {
            admission,
            thaw: false,
            pause_confirmed,
            overload: None,
            load_pct: None,
            load_hold_since_ms: None,
            load_thaw_requested: false,
            load_runner: None,
            withdrawing: false,
        });
        true
    }

    /// Ask for a frozen job to run again. It takes the same CPU ids back in [`Ledger::thaw_ready`],
    /// as soon as all of them are free. `false` when no such job is frozen.
    pub fn unfreeze(&mut self, id: &JobId) -> bool {
        self.frozen
            .iter_mut()
            .find(|job| &job.admission.id == id)
            .map(|job| job.thaw = true)
            .is_some()
    }

    /// Whether a job is frozen, including one that waits for its CPUs.
    pub fn is_frozen(&self, id: &JobId) -> bool {
        self.frozen.iter().any(|job| &job.admission.id == id)
    }

    /// The frozen jobs' admissions, in the order they were frozen.
    pub fn frozen(&self) -> impl Iterator<Item = &Admission> {
        self.frozen.iter().map(|job| &job.admission)
    }

    /// Tests pool admissions held by overload control, in freeze order.
    pub fn overload_frozen(&self) -> impl Iterator<Item = &Admission> {
        self.frozen
            .iter()
            .filter(|f| f.overload.is_some())
            .map(|f| &f.admission)
    }

    /// Reserve an overload freeze before issuing the runner call.
    pub fn freeze_overload(&mut self, id: &JobId) {
        if !self.is_frozen(id) && self.freeze(id) {
            self.frozen
                .last_mut()
                .expect("new overload freeze")
                .overload = Some(false);
        }
    }

    /// Reserve a load freeze through the same confirmed transition as overload freeze.
    pub fn freeze_by_load(&mut self, id: &JobId, avg10: f64, runner: Option<String>, now: u64) {
        self.freeze_overload(id);
        if let Some(frozen) = self.frozen.last_mut().filter(|f| &f.admission.id == id) {
            frozen.load_pct = Some(avg10);
            frozen.load_hold_since_ms = Some(now);
            frozen.load_runner = runner;
            self.mark_load_transition();
        }
    }

    /// Set the sampler window end associated with the latest observation.
    pub fn note_load_sample_end(&mut self, end: Option<std::time::Instant>) {
        self.load_sample_end = end;
    }

    /// Record which load sample preceded confirmation of a freeze or thaw.
    pub fn mark_load_transition(&mut self) {
        self.load_transition_sample = self.load_sample_end;
    }

    /// Remote samples may be in flight when a control is confirmed. Require a sample
    /// whose window actually ended after the coordinator received confirmation.
    pub fn mark_remote_load_transition(&mut self) {
        self.load_transition_sample = Some(std::time::Instant::now());
    }

    /// Load that triggered this job's freeze, if it is held by load freeze.
    #[must_use]
    pub fn load_frozen_pct(&self, id: &JobId) -> Option<f64> {
        self.frozen.iter().find(|f| &f.admission.id == id)?.load_pct
    }

    /// Record that a load thaw was requested without releasing the admission hold.
    pub fn note_load_thaw_requested(&mut self, id: &JobId) {
        if let Some(frozen) = self
            .frozen
            .iter_mut()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())
        {
            frozen.load_thaw_requested = true;
        }
    }

    /// Fence a disabled load freeze until the runner acknowledges an explicit thaw.
    pub fn withdraw_load_freeze(&mut self, id: &JobId) -> bool {
        self.frozen
            .iter_mut()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())
            .is_some_and(|f| !std::mem::replace(&mut f.withdrawing, true))
    }

    /// Whether this load hold must be explicitly withdrawn even if last seen unfrozen.
    pub fn withdrawing_load_freeze(&self, id: &JobId) -> bool {
        self.frozen
            .iter()
            .any(|f| &f.admission.id == id && f.withdrawing)
    }

    /// The runner instance recorded when the load hold was taken.
    pub fn load_freeze_runner(&self, id: &JobId) -> Option<&str> {
        self.frozen
            .iter()
            .find(|f| &f.admission.id == id)?
            .load_runner
            .as_deref()
    }

    /// The next valid tests-pool reading after a load freeze transition.
    #[must_use]
    pub fn load_freeze_sample(&self, now: u64) -> Option<crate::PoolLoad> {
        if !self.load_overbooking() || self.load_sample_end <= self.load_transition_sample {
            return None;
        }
        self.pool_load(self.config.home(Side::General), now)
    }

    /// The most recent eligible member of the overbooked tests pool.
    pub fn load_freeze_candidate(
        &self,
        mut eligible: impl FnMut(&JobId) -> bool,
    ) -> Option<&JobId> {
        if self.pool_overbooked_cpus() == 0 {
            return None;
        }
        self.shared_members(false)
            .map(|(id, _)| id)
            .filter(|id| eligible(id))
            .max_by_key(|id| {
                (
                    self.tests_entry_order.get(id),
                    self.load_freeze_order.get(id),
                    self.pool_starts.get(id),
                )
            })
    }

    /// Record the current tests-pool freeze diagnostic without changing admission.
    pub fn note_no_freeze_ready(&mut self, missing: bool) {
        self.no_freeze_ready = missing;
    }

    /// Number of confirmed automatic freezes on this host.
    pub fn freezes(&self) -> u64 {
        self.freezes
    }

    /// Record the latest overload transition confirmed by the runner.
    pub fn confirm_overload(&mut self, id: &JobId, frozen: bool) -> bool {
        let Some(index) = self
            .frozen
            .iter()
            .position(|f| &f.admission.id == id && f.overload.is_some())
        else {
            return false;
        };
        if !frozen {
            self.running.push(self.frozen.remove(index).admission);
        } else if self.frozen[index].overload == Some(true) {
            return false;
        } else {
            self.frozen[index].overload = Some(true);
            self.freezes = self.freezes.saturating_add(1);
        }
        true
    }

    /// Run every unfrozen job whose CPU ids are all free again; the others keep waiting. One at a
    /// time, so two frozen jobs on the same CPUs cannot both come back.
    pub fn thaw_ready(&mut self) -> Vec<JobId> {
        let wanted: Vec<JobId> = self
            .frozen
            .iter()
            .filter(|job| job.thaw)
            .map(|job| job.admission.id.clone())
            .collect();
        let mut thawed = Vec::new();
        for id in wanted {
            let busy = self.busy();
            let Some(index) = self.frozen.iter().position(|job| job.admission.id == id) else {
                continue;
            };
            let pool_used = self.pool_counted_cpu();
            if self.frozen.get(index).is_some_and(|job| {
                let room = job.admission.tests_pool.as_ref().is_none_or(|share| {
                    pool_used.saturating_add(self.counted_cpu_for(&job.admission.id, share.cpus))
                        <= u64::from(pool_size(&share.ids)) * 1000
                });
                room && job.admission.cpus.iter().all(|cpu| !busy.contains(cpu))
                    && !self.lent_overlaps(&job.admission.cpus)
            }) {
                self.running.push(self.frozen.remove(index).admission);
                self.reclaim_notes.remove(&id);
                thawed.push(id);
            }
        }
        thawed
    }

    /// Take a waiting job out of the queue. `false` when no such job waits.
    pub fn withdraw(&mut self, id: &JobId) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|job| &job.id != id);
        let removed = self.waiting.len() < before;
        if removed {
            self.cpu_profiles.remove(id);
            self.counted_cpu.remove(id);
            self.counted_memory.remove(id);
            self.load_demand.remove(id);
            self.load_profiles.remove(id);
            self.forget_waiting_notes(id);
        }
        removed
    }

    /// Change a waiting job's priority without changing its FIFO sequence. Returns false when
    /// the job is running, finished or unknown.
    pub fn reprioritize(&mut self, id: &JobId, priority: i32) -> bool {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.priority = priority;
            true
        } else {
            false
        }
    }

    /// The waiting jobs in the order they are considered: priority, then first in first out.
    fn order(&self) -> Vec<&Waiting> {
        let mut order: Vec<&Waiting> = self.waiting.iter().collect();
        order.sort_by_key(|job| job.order_key());
        order
    }

    /// Upper bounds for a shared or exclusive grant on an otherwise empty host.
    fn cpu_limits(&self, side: Side, may_borrow: bool, no_lend: bool) -> (usize, usize) {
        let home = self.config.home(side).len();
        if side == Side::General {
            if self.config.lend_tla_as_pool {
                let lent = self.config.home(Side::Tla).len();
                return (if no_lend { home } else { home.max(lent) }, 0);
            }
            let borrowed = if may_borrow {
                self.config.borrow_tla_max_cpus as usize
            } else {
                0
            };
            (home, borrowed)
        } else {
            (0, home)
        }
    }

    pub(crate) fn empty_for_capacity(&self) -> Self {
        let mut empty = Self::new(self.config.clone());
        empty.topology.clone_from(&self.topology);
        empty
    }

    /// Refuse a job the host could not run even when empty.
    fn check_fits(&self, job: &Waiting) -> Result<(), SubmitError> {
        let resolved = job.demand.resolve(&self.config);
        self.check_tmpfs_cap(job, &resolved)?;
        let (shared, exclusive) =
            self.cpu_limits(job.side, resolved.may_borrow, self.excludes_from_lent(job));
        let cpus = shared.max(exclusive);
        let need = resolved.cpus as usize;
        let memory = match (need <= shared, need <= exclusive) {
            (true, true) => resolved.memory_mib.min(resolved.exclusive_memory_mib),
            (true, false) => resolved.memory_mib,
            _ => resolved.exclusive_memory_mib,
        };
        let usable = self.config.usable_memory_mib();
        let larger = resolved.memory_mib.max(resolved.exclusive_memory_mib);
        // If fitting depends on the grant, verify that grant with the actual CPU rules,
        // not just the logical CPU bounds (whole cores, kind policy, and lent-pool eligibility).
        let memory = if memory <= usable
            && larger > usable
            && self.empty_for_capacity().pin(job, &resolved).is_none()
        {
            larger
        } else {
            memory
        };
        let limits = [
            ("cpus", "CPUs", u64::from(resolved.cpus), cpus as u64),
            ("memory", "MiB", memory, usable),
            (
                "logs reserve",
                "MiB for logs reserve",
                job.log_reserve_mib,
                self.config.reserve_memory_mib(),
            ),
        ];
        match limits
            .into_iter()
            .find(|(_, _, asked, available)| asked > available)
        {
            Some((field, unit, asked, available)) => {
                if let ("memory", Some(memory)) = (field, resolved.memory_split()) {
                    return Err(SubmitError::TmpfsCap {
                        id: job.id.clone(),
                        memory,
                        cap_name: "host memory",
                        cap_mib: available,
                    });
                }
                Err(SubmitError::NeverFits {
                    id: job.id.clone(),
                    field,
                    unit,
                    asked,
                    available,
                })
            }
            None => Ok(()),
        }
    }

    /// If no cap permits a grant, name the cap on the CPU route the job would otherwise use.
    fn check_tmpfs_cap(&self, job: &Waiting, resolved: &Resolved) -> Result<(), SubmitError> {
        if !self.exceeds_any_tmpfs_cap(resolved) {
            return Ok(());
        }
        // Capacity on an empty host does not depend on a live load sample.
        self.empty_for_capacity()
            .tmpfs_cap_blocker(job, resolved, AdmissionLimit::IgnoreLoad)
            .map_or(Ok(()), Err)
    }

    fn exceeds_any_tmpfs_cap(&self, resolved: &Resolved) -> bool {
        self.exceeded_tmpfs_cap(resolved, true).is_some()
            || self.exceeded_tmpfs_cap(resolved, false).is_some()
    }

    // Isolate the cap from host memory pressure. Report it only if CPUs could be granted
    // without the cap and no currently available CPU route respects its cap.
    fn tmpfs_cap_blocker(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<SubmitError> {
        if !self.exceeds_any_tmpfs_cap(resolved)
            || self
                .pin_with_limit(job, &resolved.without_host_memory(), limit)
                .is_some()
        {
            return None;
        }
        let cpu_only = self.pin_with_limit(job, &resolved.without_memory(), limit)?;
        let shared = cpu_only.admission.tests_pool.is_some();
        Some(SubmitError::TmpfsCap {
            id: job.id.clone(),
            memory: resolved.memory_split()?,
            cap_name: if shared { "pool" } else { "exclusive" },
            cap_mib: self.exceeded_tmpfs_cap(resolved, shared)?,
        })
    }

    fn exceeded_tmpfs_cap(&self, resolved: &Resolved, shared: bool) -> Option<u64> {
        let cap = if shared {
            self.config.container_memory_cap_mib()
        } else {
            self.config.exclusive_container_memory_cap_mib()
        };
        cap.filter(|&cap| resolved.tmpfs_mib != 0 && resolved.declared_memory_mib > cap)
    }

    /// The CPU ids held by running jobs.
    fn busy(&self) -> BTreeSet<CpuId> {
        self.running
            .iter()
            .flat_map(|job| job.cpus.iter().copied())
            .collect()
    }

    /// The ids of `home` that no running job holds.
    /// Lengths of contiguous free CPU ID runs on `side`, sorted ascending.
    #[must_use]
    pub fn free_runs(&self, side: Side) -> Vec<usize> {
        let mut ids = self.idle(side);
        ids.sort_unstable();
        let mut runs = Vec::new();
        let mut run = 0usize;
        let mut prev: Option<CpuId> = None;
        for id in ids {
            if prev.is_some_and(|p| id == p.saturating_add(1)) {
                run += 1;
            } else {
                if run > 0 {
                    runs.push(run);
                }
                run = 1;
            }
            prev = Some(id);
        }
        if run > 0 {
            runs.push(run);
        }
        runs.sort_unstable();
        runs
    }

    /// General-side CPU pressure in thousandths, using counted/measured use when available.
    #[must_use]
    pub fn general_cpu_pressure(&self) -> u64 {
        let general = self.config.home(Side::General);
        let cap_millis = (general.len() as u64).saturating_mul(1000);
        if cap_millis == 0 {
            return 1000;
        }
        let used_millis: u64 = self
            .running
            .iter()
            .filter(|admission| {
                admission.tests_pool.as_ref().is_some_and(|s| !s.lent)
                    || admission.cpus.iter().any(|cpu| general.contains(cpu))
            })
            .map(|admission| {
                if let Some(share) = admission.tests_pool.as_ref() {
                    if self.config.admit_by_history.cpu {
                        self.counted_cpu_for(&admission.id, share.cpus)
                    } else {
                        u64::from(share.cpus).saturating_mul(1000)
                    }
                } else {
                    (admission.cpus.len() as u64).saturating_mul(1000)
                }
            })
            .sum();
        used_millis
            .saturating_mul(1000)
            .checked_div(cap_millis)
            .unwrap_or(1000)
    }

    /// TLA-side CPU pressure in thousandths.
    #[must_use]
    pub fn tla_cpu_pressure(&self) -> u64 {
        let tla = self.config.home(Side::Tla);
        if tla.is_empty() {
            return 1000;
        }
        let idle = self.idle(Side::Tla).len();
        let used = tla.len().saturating_sub(idle);
        (used as u64)
            .saturating_mul(1000)
            .checked_div(tla.len() as u64)
            .unwrap_or(1000)
    }

    fn idle(&self, side: Side) -> Vec<CpuId> {
        let mut busy = self.busy();
        if side == Side::Tla
            && (self.config.lend_tla_as_pool || self.pool_members(true).next().is_some())
        {
            busy.extend(
                self.frozen
                    .iter()
                    .filter(|job| !job.pause_confirmed)
                    .flat_map(|job| &job.admission.cpus),
            );
        }
        self.config
            .home(side)
            .iter()
            .copied()
            .filter(|cpu| !busy.contains(cpu))
            .collect()
    }

    fn cpu_policy(config: &HostConfig, name: Option<&str>) -> crate::CpuPolicy {
        name.and_then(|name| config.cpu_jobs.get(name))
            .copied()
            .unwrap_or(config.cpu_policy)
    }

    fn borrowed_tla_cpus(&self) -> usize {
        self.running
            .iter()
            .flat_map(|admission| &admission.borrowed)
            .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
            .count()
    }

    /// Topology-aware exclusive loans take only complete performance cores within the cap.
    fn topology_loan(
        &self,
        job: &Waiting,
        resolved: &Resolved,
    ) -> Option<Result<crate::CpuPick, crate::WaitReason>> {
        let topology = self
            .topology
            .as_ref()
            .filter(|topology| topology.source != crate::CpuTopologySource::Unknown)?;
        let other: BTreeSet<_> = self
            .idle(Side::Tla)
            .into_iter()
            .filter(|cpu| !self.lent_overlaps(&[*cpu]))
            .collect();
        let mut left =
            (self.config.borrow_tla_max_cpus as usize).saturating_sub(self.borrowed_tla_cpus());
        let mut cores: Vec<_> = topology
            .cpus
            .iter()
            .filter(|cpu| {
                cpu.kind == crate::CpuKind::Performance
                    && other.contains(&cpu.id)
                    && cpu.siblings.iter().all(|id| other.contains(id))
            })
            .map(|cpu| {
                let mut siblings = cpu.siblings.clone();
                siblings.sort_unstable();
                (cpu.core_id, siblings)
            })
            .collect();
        cores.sort_unstable();
        cores.dedup();
        let mut lendable = BTreeSet::new();
        for (_, siblings) in cores {
            if siblings.len() <= left {
                left -= siblings.len();
                lendable.extend(siblings);
            }
        }
        Some(crate::pick_cpus(
            topology,
            &lendable,
            resolved.cpus,
            Self::cpu_policy(&self.config, job.name.as_deref()).kind_policy(),
            false, // Loans only contain complete performance cores.
        ))
    }

    fn admission_wait_reason(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> &'static str {
        if self.fits_in_order(
            job,
            resolved,
            order,
            AdmissionLimit::with_brake(self.any_brake()),
        ) {
            "admission"
        } else {
            "earlier queued job"
        }
    }

    fn fits_in_order(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> bool {
        self.pin_ordered(job, resolved, order, limit).is_some()
    }

    fn pin_ordered(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        let mut blocked = SmallestBlocked::default();
        for earlier in order.iter().take_while(|earlier| earlier.id != job.id) {
            let demand = earlier.demand.resolve(&self.config);
            if earlier.side == job.side
                && demand.cpus <= resolved.cpus
                && !earlier.held
                && self.log_reserve_can_fit(earlier)
                && self
                    .pin_in_order(earlier, &demand, &blocked, limit)
                    .is_none()
            {
                blocked.record(earlier, demand.cpus, &self.config);
            }
        }
        self.pin_in_order(job, resolved, &blocked, limit)
    }

    fn pin_in_order(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        blocked: &SmallestBlocked,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.log_reserve_fits(job) {
            return None;
        }
        if blocked.allows_home(job, resolved.cpus) {
            return self.pin_with_limit(job, resolved, limit);
        }
        // A blocked job that cannot join the lent pool (e.g. CI with lend_ci_as_pool off)
        // must not keep a lent-eligible container off an idle lent pool.
        if job.side == Side::General
            && self.config.lend_tla_as_pool
            && (!job.ci || self.config.lend_ci_as_pool)
            && blocked.allows_lent(job, resolved.cpus)
        {
            if let Some(pin) = self.pin_with_limit(job, resolved, limit) {
                if pin.admission.tests_pool.as_ref().is_some_and(|s| s.lent) {
                    return Some(pin);
                }
            }
        }
        None
    }

    fn host_declared_fits(&self, cpus: u32) -> bool {
        let held: usize = self
            .running
            .iter()
            .map(|a| {
                a.cpu_rounded_from
                    .map_or_else(|| a.cpu_count(), |n| n as usize)
            })
            .sum();
        held + cpus as usize
            <= self.config.home(Side::General).len() + self.config.home(Side::Tla).len()
    }

    fn pool_braked(&self, lent: bool) -> bool {
        if lent {
            self.lent_brake_holding
        } else {
            self.brake_holding
        }
    }

    fn excludes_from_lent(&self, job: &Waiting) -> bool {
        job.ci && !self.config.lend_ci_as_pool
    }

    fn pin_lent_pool(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.config.lend_tla_as_pool
            || self.excludes_from_lent(job)
            || self
                .waiting
                .iter()
                .any(|w| w.side == Side::Tla && !w.held && (!job.critical || w.critical))
            || !self.pool_memory_fits(job, resolved)
        {
            return None;
        }
        let ids = self.idle(Side::Tla);
        if !self.lent_kind_fits(job, &ids)
            || !self.shared_cpu_fits(&job.id, resolved.cpus, &ids, true, limit)
        {
            return None;
        }
        Some(PinResult {
            rounding_notice: None,
            admission: Admission {
                id: job.id.clone(),
                cpu_rounded_from: None,
                cpus: Vec::new(),
                borrowed: Vec::new(),
                memory_mib: resolved.memory_mib,
                tmpfs_mib: resolved.tmpfs_mib,
                log_reserve_mib: job.log_reserve_mib,
                tools_max_bytes: self.config.tools.max_size_bytes,
                tests_pool: Some(TestsShare {
                    ids,
                    cpus: resolved.cpus,
                    lent: true,
                }),
            },
        })
    }

    fn lent_kind_fits(&self, job: &Waiting, ids: &[CpuId]) -> bool {
        let policy = Self::cpu_policy(&self.config, job.name.as_deref()).kind_policy();
        ids.iter()
            .all(|&id| Self::lent_cpu_fits(policy, self.topology.as_ref(), id))
    }

    fn lent_cpu_fits(
        policy: crate::KindPolicy,
        topology: Option<&crate::CpuTopology>,
        id: CpuId,
    ) -> bool {
        match (policy, topology) {
            (crate::KindPolicy::Require(kind), Some(topology))
                if topology.source != crate::CpuTopologySource::Unknown =>
            {
                topology
                    .cpus
                    .iter()
                    .any(|cpu| cpu.id == id && cpu.kind == kind)
            }
            _ => true,
        }
    }

    /// Where `job` would run now: its CPUs and memory must be free, its home CPUs first and then,
    /// where it may, the other side's idle CPUs.
    fn pin(&self, job: &Waiting, resolved: &Resolved) -> Option<PinResult> {
        self.pin_with_brake(job, resolved, self.any_brake())
    }

    fn pin_with_brake(&self, job: &Waiting, resolved: &Resolved, brake: bool) -> Option<PinResult> {
        self.pin_with_limit(job, resolved, AdmissionLimit::with_brake(brake))
    }

    fn pin_with_limit(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        self.pin_with_limited_pools(job, resolved, limit, None)
    }

    fn pin_with_limited_pools(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
        excluded_lent: Option<bool>,
    ) -> Option<PinResult> {
        let brake = limit == AdmissionLimit::Brake && self.brake_holding;
        if job.side == Side::General && excluded_lent != Some(false) {
            let pool = self.config.home(Side::General);
            if excluded_lent != Some(true) {
                if let Some(lent) = self.lent_before_tests_overbooking(job, resolved, pool, limit) {
                    return Some(lent);
                }
            }
            if self.pool_memory_fits(job, resolved)
                && self.shared_cpu_fits(&job.id, resolved.cpus, pool, false, limit)
            {
                return Some(PinResult {
                    rounding_notice: None,
                    admission: Admission {
                        id: job.id.clone(),
                        cpu_rounded_from: None,
                        cpus: Vec::new(),
                        borrowed: Vec::new(),
                        memory_mib: resolved.memory_mib,
                        tmpfs_mib: resolved.tmpfs_mib,
                        log_reserve_mib: job.log_reserve_mib,
                        tools_max_bytes: self.config.tools.max_size_bytes,
                        tests_pool: Some(TestsShare {
                            ids: pool.to_vec(),
                            cpus: resolved.cpus,
                            lent: false,
                        }),
                    },
                });
            }
        }
        if job.side == Side::General && self.config.lend_tla_as_pool {
            return (excluded_lent != Some(true))
                .then(|| self.pin_lent_pool(job, resolved, limit))?;
        }
        if resolved.exclusive_memory_mib > self.free_memory_mib()
            || self.exceeded_tmpfs_cap(resolved, false).is_some()
            || (brake && !self.host_declared_fits(resolved.cpus))
        {
            return None;
        }
        self.pin_exclusive(job, resolved)
    }

    fn lent_before_tests_overbooking(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        tests_ids: &[CpuId],
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.load_overbooking() || self.pool_declaration_fits(resolved.cpus, tests_ids, false) {
            return None;
        }
        let lent = self.pin_lent_pool(job, resolved, limit)?;
        let share = lent.admission.tests_pool.as_ref()?;
        self.pool_declaration_fits(resolved.cpus, &share.ids, true)
            .then_some(lent)
    }

    fn pin_exclusive(&self, job: &Waiting, resolved: &Resolved) -> Option<PinResult> {
        let need = resolved.cpus as usize;
        let (cpus, borrowed) = if job.side == Side::Tla {
            let mut idle = self.idle(Side::Tla);
            idle.retain(|cpu| !self.lent_overlaps(&[*cpu]));
            if idle.len() < need {
                return None;
            }
            (pick_dedicated(&idle, need), Vec::new())
        } else {
            if !resolved.may_borrow || self.waiting.iter().any(|waiting| waiting.side == Side::Tla)
            {
                return None;
            }
            if let Some(loan) = self.topology_loan(job, resolved) {
                let pick = loan.ok()?;
                let notice = pick.rounding_notice();
                return Some(self.exclusive_pin(job, resolved, pick.ids.clone(), pick.ids, notice));
            }
            let mut idle = self.idle(Side::Tla);
            idle.retain(|cpu| !self.lent_overlaps(&[*cpu]));
            if idle.len() < need
                || self.borrowed_tla_cpus() + need > self.config.borrow_tla_max_cpus as usize
            {
                return None;
            }
            let cpus = pick_dedicated(&idle, need);
            (cpus.clone(), cpus)
        };
        Some(self.exclusive_pin(job, resolved, cpus, borrowed, None))
    }

    fn exclusive_pin(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        cpus: Vec<CpuId>,
        borrowed: Vec<CpuId>,
        rounding_notice: Option<String>,
    ) -> PinResult {
        PinResult {
            rounding_notice,
            admission: Admission {
                id: job.id.clone(),
                cpu_rounded_from: None,
                cpus,
                borrowed,
                memory_mib: resolved.exclusive_memory_mib,
                tmpfs_mib: resolved.tmpfs_mib,
                log_reserve_mib: job.log_reserve_mib,
                tools_max_bytes: self.config.tools.max_size_bytes,
                tests_pool: None,
            },
        }
    }

    fn profile_demand<'a>(&'a self, id: &JobId, declared: u32) -> crate::ProfileDemand<'a> {
        let observation = self.cpu_profiles.get(id);
        let declared = u64::from(declared) * 1000;
        crate::ProfileDemand {
            profile: observation.and_then(|o| o.profile.as_deref()),
            declared,
            elapsed_secs: observation.map_or(0, |o| o.elapsed_secs),
            live: observation.map_or(0, |o| o.live.min(declared)),
        }
    }

    fn pool_memory_fits(&self, job: &Waiting, resolved: &Resolved) -> bool {
        self.exceeded_tmpfs_cap(resolved, true).is_none()
            && self.pool_memory(job, resolved).map_or_else(
                || resolved.memory_mib <= self.free_memory_mib(),
                |m| m.fits(self.config.usable_memory_mib()),
            )
    }

    fn load_overbooking(&self) -> bool {
        self.config.admit_by_load.enabled
    }

    /// Record the latest sampled peak for a running pool job.
    pub fn observe_recent_load_use(
        &mut self,
        id: &JobId,
        _declared: u32,
        window: Option<(u64, bool)>,
    ) {
        if let Some(profile) = self.load_profiles.get_mut(id) {
            profile.recent_peak = window.map(|(peak, _)| peak);
        }
    }

    fn is_warming_up(&self, id: &JobId) -> bool {
        let warmup_ms = u64::from(self.config.admit_by_load.warmup_secs) * 1_000;
        if warmup_ms == 0 {
            return false;
        }
        let start = if let Some(&at) = self.ramp_starts_before_reclaim.get(id) {
            at
        } else {
            match self.pool_starts.get(id) {
                Some(&(None, _)) => return true,
                Some(&(Some(at), _)) => at,
                None => return false,
            }
        };
        self.load_at_ms.saturating_sub(start) < warmup_ms
    }

    fn warmup_ramp_cpus(&self, lent: bool, actual_busy: f64) -> f64 {
        let mut unmeasured = 0.0;
        let mut declared_sum = 0.0;
        for (job, share) in self
            .pool_members(lent)
            .filter_map(|job| Some((job, job.tests_pool.as_ref()?)))
        {
            if !self.is_warming_up(&job.id) {
                continue;
            }
            let declared = f64::from(share.cpus);
            let measured = self
                .load_profiles
                .get(&job.id)
                .and_then(|profile| profile.measured_millis)
                .map_or(0.0, |millis| {
                    (f64::from(u32::try_from(millis).unwrap_or(u32::MAX)) / 1000.0).min(declared)
                });
            unmeasured += declared - measured;
            declared_sum += declared;
        }
        let effective_busy = (actual_busy + unmeasured).max(declared_sum);
        (effective_busy - actual_busy).max(0.0)
    }

    fn actual_room(&self, size: u32, lent: bool) -> Option<CpuRoom> {
        let load = self.admission_load(lent)?;
        let high = load.avg10.max(load.avg60);
        let actual_busy = high * f64::from(size) / 100.0;
        let (busy, ramp) = if high >= f64::from(self.config.admit_by_load.target_load_pct) {
            (f64::from(self.pool_used_by(lent)).max(actual_busy), 0.0)
        } else {
            (actual_busy, self.warmup_ramp_cpus(lent, actual_busy))
        };
        Some(CpuRoom {
            target: f64::from(size),
            busy,
            ramp,
            ..CpuRoom::default()
        })
    }

    fn actual_room_reason(&self, size: u32, lent: bool) -> String {
        self.actual_room(size, lent).map_or_else(
            || format!("actual room unknown of {size}"),
            |room| format!(
                "actual room {:.1} of {size} [target {:.1} CPUs - busy {:.1} CPUs - ramp {:.1} CPUs - staged borrowers {:.1} CPUs]",
                room.available(), room.target, room.busy, room.ramp, room.staged,
            ),
        )
    }

    fn target_load_wait(&self, lent: bool) -> Option<String> {
        let load = self.admission_load(lent)?;
        let high = load.avg10.max(load.avg60);
        let target = self.config.admit_by_load.target_load_pct;
        (high >= f64::from(target))
            .then(|| format!("pool load {high:.1}% (admitting below {target}%)"))
    }

    fn best_pool_room(&self, need: u32, sizes: [Option<u32>; 2]) -> String {
        let eligible = sizes.map(|size| size.filter(|&size| size >= need));
        if eligible == [None, None] {
            return format!("needs {need}, no eligible pool has that many CPU IDs");
        }
        let best = [false, true]
            .into_iter()
            .zip(eligible)
            .filter_map(|(lent, size)| Some((self.actual_room(size?, lent)?.available(), lent)))
            .max_by(|(a, _), (b, _)| a.total_cmp(b));
        best.map_or_else(
            || format!("needs {need}, pool room unknown"),
            |(room, lent)| {
                let name = if lent { "lent" } else { "tests" };
                format!("needs {need}, best pool has {room:.1} CPUs ({name} pool)")
            },
        )
    }

    fn shared_pool_wait(&self, job: &Waiting, resolved: &Resolved) -> Option<LoadWait> {
        let explain_cpu = self.config.lend_tla_as_pool || self.no_freeze_ready;
        if job.side != Side::General
            || (!explain_cpu && resolved.tmpfs_mib == 0)
            || self.queue_hold.is_some()
        {
            return None;
        }
        if self.disk_short().is_some() {
            return Some(LoadWait::Plain("disk space".into()));
        }
        if let Some(reason) = self.memory_wait_reason(job, resolved) {
            return Some(LoadWait::Plain(reason));
        }
        if !explain_cpu {
            return None;
        }
        let compact = self.load_overbooking() && self.config.lend_tla_as_pool;
        let tests_wait = self.shared_cpu_wait(
            job,
            resolved,
            self.config.home(Side::General),
            false,
            compact,
        )?;
        let explain = if self.load_overbooking() {
            LoadWait::Room
        } else {
            LoadWait::Plain
        };
        if !self.config.lend_tla_as_pool {
            return Some(explain(format!("tests pool: {tests_wait}")));
        }
        let lent_ids = self.lent_pool_ids();
        let ineligible = self.lent_ineligible(job, &lent_ids);
        let lent_wait = match ineligible {
            Some(reason) => reason.into(),
            None => self.shared_cpu_wait(job, resolved, &lent_ids, true, compact)?,
        };
        if compact {
            let need = resolved.cpus;
            let room = self.best_pool_room(
                need,
                [
                    Some(pool_size(self.config.home(Side::General))),
                    ineligible.is_none().then(|| pool_size(&lent_ids)),
                ],
            );
            return Some(LoadWait::Plain(Self::with_pool_blockers(
                room,
                [Some(tests_wait), Some(lent_wait)],
            )));
        }
        Some(explain(format!(
            "tests pool: {tests_wait}; lent pool: {lent_wait}"
        )))
    }

    fn with_pool_blockers(mut room: String, blockers: [Option<String>; 2]) -> String {
        use std::fmt::Write as _;
        for (pool, reason) in ["tests", "lent"].into_iter().zip(blockers) {
            if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
                write!(room, "; {pool} pool: {reason}").expect("writing to a string");
            }
        }
        room
    }

    fn lent_ineligible(&self, job: &Waiting, ids: &[CpuId]) -> Option<&'static str> {
        if self.excludes_from_lent(job) {
            Some("CI lending disabled")
        } else if !self.lent_kind_fits(job, ids) {
            Some("CPU kind not eligible")
        } else {
            None
        }
    }

    fn shared_cpu_wait(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        ids: &[CpuId],
        lent: bool,
        compact: bool,
    ) -> Option<String> {
        if self.shared_cpu_fits(&job.id, resolved.cpus, ids, lent, AdmissionLimit::Brake) {
            return None;
        }
        let size = pool_size(ids);
        let declared = self.pool_used_by(lent);
        let reason = if let Some(frozen) = self.pool_overload_hold(lent) {
            self.overload_hold_reason(frozen, self.load_at_ms)
        } else if compact && resolved.cpus > size {
            format!("only {size} eligible CPU IDs")
        } else if size == 0 || (self.load_overbooking() && resolved.cpus > size) {
            format!("needs {} CPUs, {size} available", resolved.cpus)
        } else if !lent && self.no_freeze_ready {
            "pool saturated, no freeze-ready job".into()
        } else if self.pool_braked(lent) {
            let load = self.admission_load(lent)?.avg10;
            format!("admission brake holding at {load:.1}% load")
        } else if self.load_overbooking() {
            self.target_load_wait(lent)
                .or_else(|| {
                    (!self.pool_declaration_fits(resolved.cpus, ids, lent))
                        .then(|| self.settle_reason(lent))
                        .flatten()
                })
                .unwrap_or_default()
        } else if self.config.admit_by_history.cpu {
            format!("counted CPU demand exceeds {size} CPUs")
        } else {
            format!("needs {} CPUs", resolved.cpus)
        };
        if compact {
            return Some(reason);
        }
        let declared = format!("{declared} of {size} CPUs declared");
        if self.load_overbooking() {
            let room = self.actual_room_reason(size, lent);
            let detail = if reason.is_empty() {
                declared
            } else {
                format!("{declared}; {reason}")
            };
            return Some(format!("{room} ({detail})"));
        }
        Some(format!("{reason} ({declared})"))
    }

    fn settle_reason(&self, lent: bool) -> Option<String> {
        if let Some(id) = self.pool_members(lent).find_map(|job| {
            matches!(self.pool_starts.get(&job.id), Some(&(None, _))).then_some(&job.id)
        }) {
            return Some(format!("waiting for {id} start confirmation"));
        }
        let secs = self.settling_secs(lent);
        (secs > 0).then(|| format!("settling ({secs} s)"))
    }

    fn pool_overload_hold(&self, lent: bool) -> Option<&Frozen> {
        self.frozen.iter().rev().find(|f| {
            f.overload.is_some()
                && f.admission
                    .tests_pool
                    .as_ref()
                    .is_some_and(|share| share.lent == lent)
        })
    }

    /// Explain the load hold and its thaw threshold for the job page.
    #[must_use]
    pub fn load_freeze_reason(&self, id: &JobId, now: u64) -> Option<String> {
        let frozen = self
            .frozen
            .iter()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())?;
        Some(format!(
            "tests pool: {}",
            self.overload_hold_reason(frozen, now)
        ))
    }

    fn overload_hold_reason(&self, frozen: &Frozen, now: u64) -> String {
        let Some(pct) = frozen.load_pct else {
            return "job frozen on overload".into();
        };
        let age = frozen.load_hold_since_ms.map_or_else(String::new, |since| {
            format!("; load hold {} s", now.saturating_sub(since) / 1000)
        });
        let thaw = if frozen.load_thaw_requested
            || frozen.withdrawing
            || !self.config.admit_by_load.enabled
        {
            "awaiting runner thaw confirmation".into()
        } else {
            let load = self
                .pool_load(self.config.home(Side::General), now)
                .map_or_else(
                    || "waiting for a fresh reading".into(),
                    |p| format!("now {:.1}%", p.avg10),
                );
            format!(
                "thaws at avg10 {}%, {load}",
                self.config.admit_by_load.resume_pressure_pct
            )
        };
        format!("job frozen by load at avg10 {pct:.1}%{age}; {thaw}")
    }

    fn load_wait(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> Option<LoadWait> {
        if job.side == Side::General && !self.config.lend_tla_as_pool {
            if let Some(frozen) = self
                .pool_overload_hold(false)
                .filter(|_| self.pin(job, resolved).is_none())
            {
                let reason = self.overload_hold_reason(frozen, self.load_at_ms);
                return Some(LoadWait::Plain(format!("tests pool: {reason}")));
            }
        }
        if let Some(share) =
            self.share_without(job, resolved, order, AdmissionLimit::IgnoreSettling)
        {
            return self.settle_reason(share.lent).map(LoadWait::Plain);
        }
        let share = self.share_without(job, resolved, order, AdmissionLimit::IgnoreLoad)?;
        let size = pool_size(&share.ids);
        let room = self.actual_room_reason(size, share.lent);
        let pool = if share.lent { "lent" } else { "tests" };
        let detail = self
            .target_load_wait(share.lent)
            .map_or_else(String::new, |reason| format!("; {reason}"));
        Some(LoadWait::Room(format!(
            "needs {}; {pool} pool: {room}{detail}",
            resolved.cpus
        )))
    }

    fn shared_members(&self, lent: bool) -> impl Iterator<Item = (&JobId, u32)> {
        self.pool_members(lent).filter_map(|a| {
            let share = a.tests_pool.as_ref()?;
            Some((&a.id, share.cpus))
        })
    }

    fn waiting_pool_state(&self, job: &Waiting) -> Option<String> {
        if job.side != Side::General || !self.config.lend_tla_as_pool || self.load_overbooking() {
            return None;
        }
        let load = |lent| {
            self.admission_load(lent).map_or_else(
                || "load unknown".into(),
                |load| format!("{:.1}%", load.avg10.max(load.avg60)),
            )
        };
        Some(format!(
            "tests pool {}, lent pool {}, {} free lent CPUs",
            load(false),
            load(true),
            self.lent_pool_ids().len(),
        ))
    }

    fn pending_overbooked_start(&self, lent: bool) -> bool {
        self.pool_members(lent)
            .any(|job| matches!(self.pool_starts.get(&job.id), Some(&(None, _))))
    }

    fn pool_settling(&self, lent: bool) -> bool {
        self.pending_overbooked_start(lent) || self.settling_secs(lent) > 0
    }

    fn settling_secs(&self, lent: bool) -> u64 {
        let last_overbooked = if lent {
            self.last_lent_overbooked_ms
        } else {
            self.last_overbooked_ms
        };
        let last_member = self
            .pool_members(lent)
            .filter_map(|job| self.pool_starts.get(&job.id).and_then(|&(start, _)| start))
            .max();
        let last = match (last_overbooked, last_member) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        last.map_or(0, |last| {
            last.saturating_add(u64::from(self.config.admit_by_load.settle_secs) * 1000)
                .saturating_sub(self.load_at_ms.max(last))
                .div_ceil(1000)
        })
    }

    fn settling_wait(&self, job: &Waiting, resolved: &Resolved, order: &[&Waiting]) -> Option<u64> {
        let share = self.share_without(job, resolved, order, AdmissionLimit::IgnoreSettling)?;
        let secs = self.settling_secs(false);
        (!share.lent && !self.pending_overbooked_start(false) && secs > 0).then_some(secs)
    }

    fn share_without(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> Option<TestsShare> {
        if !self.load_overbooking()
            || job.held
            || self.queue_hold().is_some()
            || self.disk_short().is_some()
            || self.fits_in_order(job, resolved, order, AdmissionLimit::Normal)
        {
            return None;
        }
        self.pin_ordered(job, resolved, order, limit)?
            .admission
            .tests_pool
    }

    fn shared_cpu_fits(
        &self,
        id: &JobId,
        cpus: u32,
        ids: &[CpuId],
        lent: bool,
        limit: AdmissionLimit,
    ) -> bool {
        !ids.is_empty()
            && (limit != AdmissionLimit::Brake || !self.pool_braked(lent))
            && if self.load_overbooking() {
                self.load_cpu_fits(cpus, ids, lent, limit)
            } else {
                self.pool_cpu_fits(id, cpus, lent, u64::from(pool_size(ids)) * 1000)
            }
    }

    fn load_cpu_fits(&self, cpus: u32, ids: &[CpuId], lent: bool, limit: AdmissionLimit) -> bool {
        let size = pool_size(ids);
        if self.pool_overload_hold(lent).is_some() || cpus > size {
            return false;
        }
        if limit == AdmissionLimit::IgnoreLoad {
            return true;
        }
        let Some(load) = self.admission_load(lent) else {
            return self.running.is_empty() && self.pool_declaration_fits(cpus, ids, lent);
        };
        if self.pool_declaration_fits(cpus, ids, lent) {
            return true;
        }
        let high = load.avg10.max(load.avg60);
        if high >= f64::from(self.config.admit_by_load.target_load_pct) {
            return false;
        }
        let actual_busy = high * f64::from(size) / 100.0;
        let ramp = self.warmup_ramp_cpus(lent, actual_busy);
        actual_busy + ramp + f64::from(cpus) <= f64::from(size)
            && (limit == AdmissionLimit::IgnoreSettling || !self.pool_settling(lent))
    }

    fn pool_declaration_fits(&self, cpus: u32, ids: &[CpuId], lent: bool) -> bool {
        self.pool_used_by(lent).saturating_add(cpus) <= pool_size(ids)
    }

    fn pool_cpu_fits(&self, id: &JobId, declared: u32, lent: bool, size: u64) -> bool {
        if self.pool_overload_hold(lent).is_some() {
            return false;
        }
        let members: Vec<_> = self
            .running
            .iter()
            .filter_map(|admission| {
                let share = admission
                    .tests_pool
                    .as_ref()
                    .filter(|share| share.lent == lent)?;
                Some((admission, share))
            })
            .collect();
        if self.config.admit_by_history.cpu_profile {
            let running: Vec<_> = members
                .iter()
                .map(|(a, s)| self.profile_demand(&a.id, s.cpus))
                .collect();
            crate::profile_fits(
                &running,
                &self.profile_demand(id, declared),
                self.config.admit_by_history.cpu_profile_horizon_secs,
                size,
            )
        } else {
            members
                .iter()
                .fold(self.counted_cpu_for(id, declared), |sum, (a, s)| {
                    sum.saturating_add(self.counted_cpu_for(&a.id, s.cpus))
                })
                <= size
        }
    }

    fn counted_cpu_for(&self, id: &JobId, declared: u32) -> u64 {
        let declared = u64::from(declared) * 1000;
        if self.config.admit_by_history.cpu {
            self.counted_cpu
                .get(id)
                .map_or(declared, |&counted| counted.min(declared))
        } else {
            declared
        }
    }

    /// Report admitted or counted CPUs in the pool the job is waiting for.
    fn pool_wait_reason(&self, size: usize) -> String {
        if self.config.admit_by_history.cpu {
            format!(
                "the tests pool ({} of {size} CPUs counted)",
                crate::waiting_numbers::tenths(self.pool_counted_cpu(), true)
            )
        } else {
            format!(
                "the tests pool ({} of {size} CPUs admitted)",
                self.pool_used()
            )
        }
    }

    /// A waiting pool job's counted CPUs and what the pool has left, when admission is by history.
    fn waiting_counted_cpus(
        &self,
        job: &Waiting,
        resolved: &Resolved,
    ) -> Option<crate::WaitingCountedCpus> {
        if job.side != Side::General || !self.config.admit_by_history.cpu {
            return None;
        }
        let size = u64::from(pool_size(self.config.home(Side::General)));
        let held = self.pool_counted_cpu();
        Some(crate::WaitingCountedCpus {
            needs_milli_cpus: self.counted_cpu_for(&job.id, resolved.cpus),
            free_milli_cpus: (size * 1000).saturating_sub(held),
            pool_cpus: size,
            held_milli_cpus: held,
        })
    }

    /// A pool job's observed counted memory, in MiB, capped at its quota; its quota when nothing
    /// was observed. Callers ask only with `admit_by_history.memory` on.
    fn counted_memory_for(&self, id: &JobId, quota_mib: u64) -> u64 {
        self.counted_memory
            .get(id)
            .map_or(quota_mib, |counted| (*counted).min(quota_mib))
    }

    /// What `job` counts to join the tests pool by history, when it may: a container job on a
    /// host with a tests pool and `admit_by_history.memory` on. Frozen jobs keep their memory and
    /// may run again, so they count like running ones.
    fn pool_memory(&self, job: &Waiting, resolved: &Resolved) -> Option<PoolMemory> {
        if !self.config.admit_by_history.memory || job.side != Side::General {
            return None;
        }
        // Observations already include shmem, so they cannot separate tmpfs from base memory.
        // Keep the full grant counted when a job has tmpfs instead of discounting its reservation.
        let needs = if resolved.tmpfs_mib == 0 {
            self.counted_memory_for(&job.id, resolved.memory_mib)
        } else {
            resolved.memory_mib
        };
        let mut memory = PoolMemory {
            needs,
            held: 0,
            margin: resolved.memory_mib.saturating_sub(needs),
        };
        for admission in self
            .running
            .iter()
            .chain(self.frozen.iter().map(|frozen| &frozen.admission))
        {
            memory.include(self, admission);
        }
        Some(memory)
    }

    fn pool_counted_cpu(&self) -> u64 {
        self.running
            .iter()
            .filter(|job| job.tests_pool.as_ref().is_some_and(|share| !share.lent))
            .filter_map(|job| {
                job.tests_pool
                    .as_ref()
                    .map(|share| self.counted_cpu_for(&job.id, share.cpus))
            })
            .fold(0, u64::saturating_add)
    }

    /// The declared CPUs of the running jobs in the tests pool.
    fn pool_used(&self) -> u32 {
        self.pool_used_by(false)
    }

    fn pool_members(&self, lent: bool) -> impl Iterator<Item = &Admission> {
        self.running
            .iter()
            .filter(move |job| job.tests_pool.as_ref().is_some_and(|s| s.lent == lent))
    }

    fn pool_used_by(&self, lent: bool) -> u32 {
        self.pool_members(lent)
            .filter_map(|job| job.tests_pool.as_ref())
            .map(|s| s.cpus)
            .sum()
    }

    fn pool_overbooked_cpus(&self) -> u32 {
        self.pool_used()
            .saturating_sub(pool_size(self.config.home(Side::General)))
    }

    /// The usable memory no running or frozen job holds. It is what is left, not a sum of two
    /// limits, so it cannot overflow; after a reload that shrank the usable memory below what runs,
    /// nothing is left.
    fn free_memory_mib(&self) -> u64 {
        self.config
            .usable_memory_mib()
            .saturating_sub(self.held_memory_mib())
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
