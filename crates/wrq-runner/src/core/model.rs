//! Persistent facts for one attempt. Times are Unix milliseconds, durations milliseconds, memory
//! bytes, and CPU use thousandths of one CPU. The job tree and attempt directory must survive
//! runner restarts. Each submission has a fresh id and exactly one attempt.
#![allow(
    missing_docs,
    reason = "field units and persistence contract are documented on the module"
)]

use crate::logs::{LogLine, Step};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
use wrq_core::{ContainerJob, UnixMillis};

/// Interval between coordinator poll rounds, in milliseconds.
pub const POLL_EVERY_MS: u64 = 1000;
/// Default deadline for a Docker call on the cap path.
pub const DOCKER_CALL_DEADLINE: Duration = Duration::from_secs(5);
/// Default deadline for copying an ended attempt's state directory.
pub(crate) const STATE_COPY_TIMEOUT: Duration = Duration::from_secs(600);
/// Largest duration representable by the attempt's millisecond counters.
pub(crate) const MAX_ATTEMPT_DURATION: Duration = Duration::from_millis(u64::MAX);
/// Default size cap for a copied state directory.
pub(crate) const STATE_COPY_MAX_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    /// The host's independent image build quota.
    pub build: wrq_core::BuildQuota,
    pub host: String,
    /// TLA home CPU IDs from the runner's startup config.
    pub tla_cpus: Vec<u32>,
    /// Required image references captured for the version record at service startup.
    pub image_names: Vec<String>,
    /// Configured references protected from cleanup, but not required in a version record.
    pub optional_image_names: Vec<String>,
    /// Job image configured for Forgejo, also checked when used as a build base.
    pub job_image: Option<String>,
    /// Number of versions protected by image retention.
    pub image_keep_versions: usize,
    /// Newest versions kept per declared base image.
    pub image_keep_base_versions: usize,
    /// Seconds between automatic image sweeps.
    pub image_sweep_interval_secs: u64,
    /// Warn when the host image count exceeds this value.
    pub image_count_warn: u64,
    /// Maximum number of IDs in an image inventory inspection.
    pub image_inspect_batch: std::num::NonZeroUsize,
    /// Minimum age in seconds for a tagged job image.
    pub image_job_min_age_secs: u64,
    /// Minimum age in seconds for runner-scoped prepared images.
    pub image_prepared_min_age_secs: u64,
    /// Grace after container cleanup before prepared image removal.
    pub image_teardown_grace_secs: u64,
    /// Topology discovered at this runner's startup.
    pub topology: Option<wrq_core::CpuTopology>,
    pub timeout_cap: Duration,
    pub stop_grace: Duration,
    /// Deadline for each Docker call on the cap path.
    pub docker_call_deadline: Duration,
    /// Maximum time allowed to copy an ended attempt's state directory.
    pub state_copy_timeout: Duration,
    /// Maximum size of a copied state directory in bytes.
    pub state_copy_max_bytes: u64,
    /// How frequently a state copy is checked for excess size.
    pub state_copy_poll: Duration,
    /// Backoff between selected-state copy attempts.
    pub state_copy_retry_delays: [Duration; 2],
    pub orphan_grace: Duration,
    pub retention_age: Duration,
    /// Retention age for shared image build logs and their eviction bookkeeping.
    pub build_retention_age: Duration,
    /// Minimum age of unreferenced input archives on a split host.
    pub archive_retention_age: Duration,
    pub log_cap: usize,
    /// Delay between retries of a failed daemon log HTTP request.
    pub log_retry_interval: Duration,
    pub disk_floor: u64,
    /// Host block device name to sample, or none to disable sampling.
    pub disk_device: Option<String>,
    /// Host path for disposable volumes, when configured.
    pub scratch_dir: Option<PathBuf>,
    /// Persistent volume keys explicitly shared across projects; all others are namespaced per project.
    pub shared_volumes: Vec<String>,
    /// Host engine log directory, visible to the runner through the log mount.
    pub log_dir: PathBuf,
    /// The `wrq` binary copied over the engine image's own as every TLA and Quint job's
    /// supervisor, so that a job runs the runner's code; `None` keeps the image's binary.
    pub supervisor: Option<PathBuf>,
    /// How long container-engine polling may go without a fresh listing before the runner
    /// reports the engine as stalled; zero disables the check.
    pub engine_stall_after: Duration,
}

impl RunnerConfig {
    /// Required image references for this version, including the built-in job image pins.
    #[must_use]
    pub fn image_references(config: &wrq_core::HostConfig) -> Vec<String> {
        let mut names = vec![
            "wrq-job:current".into(),
            format!(
                "ghcr.io/martynovs/wrq-model-check:{}",
                include_str!("../../../../docker.compose/model-check-image-tag").trim()
            ),
        ];
        names.extend(
            config
                .forgejo_forges()
                .flat_map(|(_, config)| [config.image.clone(), config.job_image.clone()]),
        );
        names
    }

    /// Config-only forge images that need not exist to record this version.
    pub fn optional_image_references(config: &wrq_core::HostConfig) -> Vec<String> {
        config
            .forges
            .values()
            .flat_map(|forge| match forge {
                wrq_core::ForgeConfig::Github(config) => vec![config.image.clone()],
                wrq_core::ForgeConfig::Gitlab(config) => {
                    vec![config.image.clone(), config.default_job_image.clone()]
                }
                wrq_core::ForgeConfig::Gitea(config) => {
                    vec![config.image.clone(), config.job_image.clone()]
                }
                wrq_core::ForgeConfig::Forgejo(_) => Vec::new(),
            })
            .collect()
    }
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            build: Default::default(),
            host: "local".into(),
            tla_cpus: Vec::new(),
            image_names: Vec::new(),
            optional_image_names: Vec::new(),
            job_image: None,
            image_keep_versions: 2,
            image_keep_base_versions: 3,
            image_sweep_interval_secs: 600,
            image_count_warn: wrq_core::default_image_count_warn(),
            image_inspect_batch: wrq_core::default_image_inspect_batch(),
            image_job_min_age_secs: 3600,
            image_prepared_min_age_secs: 3600,
            image_teardown_grace_secs: 120,
            topology: None,
            timeout_cap: Duration::from_secs(3600),
            stop_grace: Duration::from_secs(10),
            docker_call_deadline: DOCKER_CALL_DEADLINE,
            state_copy_timeout: STATE_COPY_TIMEOUT,
            state_copy_max_bytes: STATE_COPY_MAX_BYTES,
            state_copy_poll: Duration::from_secs(1),
            state_copy_retry_delays: [Duration::from_millis(200), Duration::from_millis(500)],
            orphan_grace: Duration::from_mins(10),
            retention_age: Duration::from_hours(72),
            build_retention_age: Duration::from_hours(168),
            archive_retention_age: Duration::from_hours(72),
            log_cap: 16 * 1024 * 1024,
            log_retry_interval: Duration::from_millis(50),
            disk_floor: 1024 * 1024 * 1024,
            disk_device: None,
            scratch_dir: None,
            shared_volumes: Vec::new(),
            log_dir: wrq_core::LogPolicy::default().dir,
            supervisor: None,
            engine_stall_after: wrq_core::ContactPolicy::default().silent_after,
        }
    }
}

/// A job already admitted by the ledger. `tree` is unpacked and stays on this host. `project` and
/// `worktree` identify the source; their contents are recorded without interpretation.
#[derive(Clone, Copy)]
pub struct RunRequest<'a> {
    pub id: &'a str,
    pub tree: &'a Path,
    pub job: &'a ContainerJob,
    pub cpu_ids: &'a [u32],
    /// The job's share of the tests pool, when the ledger admitted it there; `cpu_ids` is then empty.
    pub tests_pool: Option<&'a wrq_core::TestsShare>,
    pub args: &'a [String],
    pub project: &'a str,
    pub worktree: &'a str,
    /// Unauthenticated submitter label, if known.
    pub owner: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Queued,
    Running,
    Stopping,
    Paused,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Passed,
    Unexpected,
    Failed(i32),
    Oom,
    Timeout,
    Cancelled,
    Paused(crate::Pause),
    Error(String),
}

impl Outcome {
    /// Exit status used by the client when there is no container exit status to pass through.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Passed => 0,
            Self::Unexpected => 1,
            Self::Failed(code) => *code,
            Self::Oom => 137,
            Self::Timeout => 124,
            Self::Cancelled => 130,
            Self::Paused(_) => 75,
            Self::Error(_) => 70,
        }
    }
}

/// Per-container cgroup memory, in whole MiB (rounded down).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerMemory {
    /// Anonymous memory.
    pub anon_mib: u64,
    /// File-backed memory.
    pub file_mib: u64,
    /// Active file-backed memory, included in `file_mib`.
    pub active_file_mib: u64,
    /// Total cgroup memory, including cache.
    pub current_mib: u64,
    /// Runtime name when the map key is a different Compose service name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_name: Option<String>,
}

/// A contiguous interval of measured host CPU stall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPressureSegment {
    /// Interval start in Unix milliseconds.
    pub start_ms: u64,
    /// Interval end in Unix milliseconds.
    pub end_ms: u64,
    /// CPU PSI `some` stalled share in parts per million.
    pub share_ppm: u32,
}

/// One per-container resource reading carried to the coordinator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireSample {
    /// Container runtime identity.
    pub container_id: String,
    /// Job identity, empty when omitted by an older sender.
    #[serde(default)]
    pub job_id: String,
    /// Compose service label, when present.
    #[serde(default)]
    pub service: Option<String>,
    /// Job kind label, when present.
    #[serde(default)]
    pub kind: Option<String>,
    /// CPU pool at sampling time, absent for exclusive CPUs or unknown placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Unix timestamp in milliseconds.
    pub ts_ms: u64,
    /// CPU usage in thousandths of one CPU.
    pub cpu_usage: u64,
    /// Memory usage in bytes.
    pub memory_usage: u64,
    /// Cumulative CPU time in microseconds, when available.
    #[serde(default)]
    pub usage_usec: Option<u64>,
    /// Cumulative throttled time in microseconds, when available.
    #[serde(default)]
    pub throttled_usec: Option<u64>,
    /// Cumulative CPU PSI `some` stall, in microseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pressure_usec: Option<u64>,
    /// Measured host pressure segments; gaps are not included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_cpu_pressure: Vec<HostPressureSegment>,
    /// The cgroup's `memory.peak` in bytes, when the kernel has it.
    #[serde(default)]
    pub memory_peak: Option<u64>,
    /// Highest one-second CPU rate in this interval, in thousandths of a CPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_max: Option<u64>,
    /// Highest sampled memory usage in this interval, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_max: Option<u64>,
    /// Number of readings represented by this sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_count: Option<u64>,
    /// Duration represented by this sample, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    /// Whether this is the last observed reading.
    #[serde(default)]
    pub final_sample: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceUse {
    pub cpu_millis: u64,
    /// Unix milliseconds of the last measured CPU rate, not the time a poll reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_sampled_at_ms: Option<u64>,
    /// Why the latest pass could not measure a complete CPU rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_reading_reason: Option<String>,
    /// The available CPU rate excludes at least one running container.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cpu_reading_partial: bool,
    pub peak_cpu_millis: u64,
    pub memory: u64,
    pub peak_memory: u64,
    /// Bytes written by this attempt, unknown until a readable sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_bytes: Option<u64>,
    /// Observed written bytes by container name for this attempt.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub container_written_bytes: std::collections::BTreeMap<String, u64>,
    /// Per-container readings for the coordinator.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<WireSample>,
    /// Number of attributed containers at the last usage sample, if sampled.
    #[serde(default)]
    pub container_count: Option<usize>,
    /// Ids of all running containers from the usage observation, even if not sampled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_container_ids: Option<Vec<String>>,
    /// Latest available per-container memory readings.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub containers: std::collections::BTreeMap<String, ContainerMemory>,
}

/// Signal evidence for a container's end; unknown is distinct from an observed clean exit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Signal {
    Named(String),
    None,
    Unknown,
}

/// The decision associated with an attempt's end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndReason {
    Exited,
    Cap,
    Paused,
    StoppedByWrq,
    Cancelled,
    Recovered,
}

/// Observations made before the attempt's containers are removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptEnd {
    pub attempt: u32,
    pub exit_code: Option<i64>,
    pub signal: Signal,
    pub oom_killed: bool,
    pub error: Option<String>,
    pub reason: EndReason,
    pub ran_s: u64,
    /// UTC attempt start, when known to the coordinator.
    #[serde(default, with = "wrq_core::optional_utc_text")]
    pub started_at: Option<UnixMillis>,
    /// UTC attempt end, when known to the coordinator.
    #[serde(default, with = "wrq_core::optional_utc_text")]
    pub ended_at: Option<UnixMillis>,
    /// Seconds until the next attempt started, when both timestamps are known.
    #[serde(default)]
    pub waited_s: Option<u64>,
}

/// A container created for an attempt, identified independently of a Docker listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerIdentity {
    pub id: String,
    pub name: String,
}

/// Durable progress of a placement's no-start preparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PlacementPreparation {
    Preparing,
    Prepared,
}

record_time::attempt_formats! {
    #[serde(default)]
    pub(crate) forgejo_cleanup: Option<CiTaskCleanup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) forgejo_task: Option<(u64, String)>,
    /// Sequenced reports replayed to the coordinator; older peers omit them.
    #[serde(default)]
    pub level_facts: Vec<crate::RunnerFact>,
    /// Immutable checkpoint snapshot retained independently of this attempt's logs.
    #[serde(default)]
    pub checkpoint: Option<crate::Checkpoint>,
    /// Bytes the checkpoint snapshot holds on this host, measured when the attempt settled.
    #[serde(default)]
    pub checkpoint_bytes: Option<u64>,
    /// Expected TLA result; absent for an arbitrary container job.
    #[serde(default)]
    pub expectation: Option<wrq_core::Expectation>,
    /// Supervisor facts retained before container cleanup.
    #[serde(default)]
    pub facts: Option<crate::ExecFacts>,
    #[serde(default)]
    pub level_series: Vec<crate::LevelRecord>,
    #[serde(default)]
    pub platforms: Option<Vec<String>>,
    pub id: String,
    pub host: String,
    pub project_name: String,
    /// Disposable volume directory for this attempt, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<PathBuf>,
    pub tree: PathBuf,
    /// Tree-relative for declared Compose files; absolute for generated model Compose files.
    pub compose: PathBuf,
    #[serde(default)]
    pub env: wrq_core::JobEnv,
    pub service: String,
    /// Docker ID of the main container, when recorded at creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_container_id: Option<String>,
    /// Docker name of the main container, when recorded at creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_container_name: Option<String>,
    /// All containers recorded at creation; absent when the record predates this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container_identities: Option<Vec<ContainerIdentity>>,
    pub source_project: String,
    pub source_worktree: String,
    pub cpu_ids: Vec<u32>,
    /// Launch placement for ordinary tests-pool jobs; never implies a lent move succeeded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) launched_in_tests_pool: bool,
    pub memory_limit: u64,
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) placement_preparation: Option<PlacementPreparation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    @[serde(rename = "placement_prepare_until", with = "wrq_core::optional_utc_text")]
    pub(crate) placement_prepare_until_ms: Option<UnixMillis>,
    pub outcome: Option<Outcome>,
    /// End evidence captured before cleanup, absent in older attempts.
    #[serde(default)]
    ~{serde(with = "record_time::end")}
    pub end: Option<AttemptEnd>,
    @[serde(rename = "started_at", with = "wrq_core::utc_millis")]
    ~{serde(default)}
    pub started_ms: u64,
    @[serde(default, rename = "ended_at", with = "wrq_core::utc_millis::optional")]
    pub ended_ms: Option<u64>,
    @[serde(rename = "timeout", with = "wrq_core::duration_text::millis")]
    pub timeout_ms: u64,
    pub boot_id: String,
    pub outputs: Vec<PathBuf>,
    pub stop_reason: Option<Outcome>,
    /// First cap stop request time, retained across retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    @[serde(rename = "cap_stop_requested_at", with = "wrq_core::optional_utc_text")]
    pub(crate) cap_stop_requested_ms: Option<UnixMillis>,
    /// Signal requested for the main container by Docker stop, if known.
    #[serde(default)]
    pub(crate) sent_stop_signal: Option<String>,
    /// The attempt's containers are paused (`docker pause`): its CPUs are free, its memory kept.
    #[serde(default)]
    pub frozen: bool,
    /// Container-job freeze time, retained across runner restarts.
    #[serde(default)]
    ~{serde(with = "record_time::StoredFreezeTime")}
    pub overload_freeze: FreezeTime,
    /// Identity attached by the coordinator after validating a pool observation.
    #[serde(skip)]
    pub observed_instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ~{serde(with = "record_time::intent")}
    pub(crate) freeze_intent: Option<FreezeIntent>,
    /// This reply came from a successful explicit unfreeze, not a lifecycle observation.
    #[serde(skip)]
    pub unfreeze_ack: bool,
    /// The supervisor was asked to stop at its next checkpoint.
    #[serde(default)]
    pub pause_requested: bool,
    /// The runner was stopped while this attempt ran. The next start adopts its containers if they
    /// survived and otherwise ends it `interrupted by a runner stop`.
    #[serde(default)]
    pub runner_stopped: bool,
    /// Why the job ended out of memory when its containers together passed its memory quota, which
    /// no container's own kill shows: the quota and the largest container.
    #[serde(default)]
    pub oom_reason: Option<String>,
    /// Image IDs captured from built services before their containers start.
    #[serde(default)]
    pub built_images: Vec<String>,
    /// Exact prepared image claim held until cleanup of this attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_claim: Option<crate::ClaimToken>,
    /// No outstanding Compose create for this prepared image claim or placement preparation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepared_create_settled: bool,
    /// Docker cleanup is durable. An ordinary attempt may still have a quota slice to retire.
    pub cleaned: bool,
    /// Final sampled disk writes for this settlement, absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_bytes: Option<u64>,
    /// High write counters by container ID and device, retained through runner recovery.
    #[serde(default, skip_serializing_if = "crate::stats::WrittenBytes::is_empty")]
    pub(crate) write_counters: crate::stats::WrittenBytes,
    /// Engine log file bytes before teardown, absent if no tmpfs logs were measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_bytes: Option<u64>,
    pub usage: ResourceUse,
    @[serde(default, rename = "last_output_at", with = "wrq_core::utc_millis::optional")]
    pub last_output_ms: Option<u64>,
    ~{serde(with = "record_time::steps")}
    pub steps: Vec<Step>,
    pub diagnostics: Vec<String>,
    ~{serde(serialize_with = "record_time::empty_log", skip_deserializing)}
    pub(crate) log: Vec<LogLine>,
    #[serde(default)]
    pub(crate) next_log_sequence: u64,
    /// Cursor positions used for omitted middles, not whole output records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) truncated_lines: Option<u64>,
    ~{serde(skip)}
    pub(crate) omitted: u64,
    ~{serde(skip)}
    pub(crate) seen: BTreeMap<String, [usize; 2]>,
    /// Per-stream timestamp cursor for incremental Docker log requests (`&since=`).
    @[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ~{serde(skip)}
    pub(crate) log_cursors: BTreeMap<String, [crate::logs::LogCursor; 2]>,
    /// File generation to which the engine log counts belong, for tmpfs logs only.
    @[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ~{serde(skip)}
    pub(crate) log_generations: BTreeMap<String, crate::job_logs::Generation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FreezeIntent {
    pub(crate) frozen: bool,
    #[serde(rename = "at", with = "wrq_core::utc_text")]
    pub(crate) at_ms: UnixMillis,
}

/// Clock for a container job frozen by overload control.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreezeTime {
    /// Start of the current freeze, if any.
    #[serde(rename = "since", with = "wrq_core::utc_millis::optional", default)]
    pub since_ms: Option<u64>,
    /// Total duration of closed freezes.
    #[serde(rename = "total", with = "wrq_core::duration_text::millis")]
    pub total_ms: u64,
    /// Time of the most recent successful unfreeze.
    #[serde(
        default,
        rename = "last_unfreeze_at",
        with = "wrq_core::utc_millis::optional"
    )]
    pub last_unfreeze_ms: Option<u64>,
    /// Compare-and-set revision for pool load controls, saved before changing containers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_revision: Option<u64>,
    /// Cumulative frozen duration observed at the owning runner, not a wall-clock timestamp.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "observed_elapsed",
        with = "wrq_core::duration_text::optional_millis"
    )]
    pub observed_elapsed_ms: Option<u64>,
}

pub use record_time::{StoredAttemptEnd, StoredFreezeTime, StoredStep};

mod record_time;

impl FreezeTime {
    /// Closed and, if applicable, current frozen time as of `at`.
    pub fn elapsed_ms(&self, at: u64) -> u64 {
        crate::runner::millis(self.elapsed_at(UnixMillis::from_millis(at)))
    }

    pub(crate) fn elapsed_at(&self, at: UnixMillis) -> Duration {
        let current = self.since_ms.map_or(Duration::ZERO, |since| {
            at.saturating_duration_since(UnixMillis::from_millis(since))
        });
        (Duration::from_millis(self.total_ms) + current).min(MAX_ATTEMPT_DURATION)
    }

    /// Whether an exit occurred within one minute of an unfreeze.
    pub fn recently_unfrozen(&self, at: u64) -> bool {
        let at = UnixMillis::from_millis(at);
        self.last_unfreeze_ms.is_some_and(|last| {
            let last = UnixMillis::from_millis(last);
            (last..=last.saturating_add(Duration::from_mins(1))).contains(&at)
        })
    }

    pub(crate) fn close(&mut self, at: UnixMillis) {
        if self.since_ms.is_some() {
            self.total_ms = crate::runner::millis(self.elapsed_at(at));
            self.since_ms = None;
        }
    }
}

impl Attempt {
    pub(crate) fn started_at(&self) -> UnixMillis {
        UnixMillis::from_millis(self.started_ms)
    }

    pub(crate) fn ended_at(&self) -> Option<UnixMillis> {
        self.ended_ms.map(UnixMillis::from_millis)
    }

    pub(crate) fn active_time(&self, at: UnixMillis) -> Duration {
        at.saturating_duration_since(self.started_at())
            .saturating_sub(self.overload_freeze.elapsed_at(at))
    }

    pub(crate) fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    /// The retained output records in capture order.
    pub fn log_lines(&self) -> &[LogLine] {
        &self.log
    }

    /// Task ID and repository from one-job, even after the log expires.
    pub fn forgejo_task(&self) -> Option<(u64, &str)> {
        self.forgejo_task
            .as_ref()
            .map(|(id, repo)| (*id, repo.as_str()))
            .or_else(|| {
                self.log
                    .iter()
                    .take(64)
                    .take_while(|line| line.newline && line.sequence <= 64)
                    .find_map(LogLine::forgejo_task)
            })
    }

    /// Whether the runner confirmed that one-job's exact-handle request got no task.
    pub fn forgejo_claim_refused(&self) -> bool {
        self.forgejo_cleanup
            .as_ref()
            .is_some_and(|state| state.claim_refused)
    }

    /// Whether one-job reported no task without enough evidence to confirm a claim refusal.
    pub fn forgejo_no_task_reported(&self) -> bool {
        self.forgejo_cleanup
            .as_ref()
            .is_some_and(|state| state.no_task_reported == Some(true))
    }

    pub(crate) fn remember_forgejo_task(&mut self) {
        if self.forgejo_cleanup.is_some() && self.forgejo_task.is_none() {
            self.forgejo_task = self.forgejo_task().map(|(id, repo)| (id, repo.to_owned()));
        }
    }

    /// Output records, including wholly omitted records, when truncation history is known.
    pub fn replay_line_count(&self) -> Option<u64> {
        self.truncated_lines
            .and_then(|count| self.next_log_sequence.checked_sub(count))
    }

    /// Drop the level facts the coordinator already stored: those at or below `acknowledged`.
    pub fn retain_facts_after(&mut self, acknowledged: u64) {
        self.level_facts.retain(|fact| match fact {
            crate::RunnerFact::Level { sequence, .. } => *sequence > acknowledged,
        });
    }

    /// The attempt without what grows with its output: its log, the level facts and series, the
    /// steps, the diagnostics and the supervisor's facts. What a sweep and the retention decide by
    /// stays: the phase, the end, the cleaning and the built images.
    pub(crate) fn without_output(mut self) -> Self {
        self.log = Vec::new();
        self.seen = BTreeMap::new();
        self.log_cursors.clear();
        self.log_generations.clear();
        self.level_facts = Vec::new();
        self.level_series = Vec::new();
        self.steps = Vec::new();
        self.diagnostics = Vec::new();
        self.facts = None;
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CiTaskCleanup {
    pub containers: Vec<String>,
    pub volumes: Vec<CiTaskVolume>,
    pub prepared: bool,
    pub reported: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claim_refused: bool,
    // None distinguishes a predecessor's record from an explicit negative decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_task_reported: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CiTaskVolume {
    pub name: String,
    pub created_at: String,
    pub container: String,
    /// Legacy cleanup hint. Mount history alone is no longer evidence for deletion.
    #[serde(default)]
    pub removable: bool,
    /// Removed (or already gone) by this cleanup.
    #[serde(default)]
    pub removed: bool,
}
