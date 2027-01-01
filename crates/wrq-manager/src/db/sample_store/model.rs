//! Metric-store sample identities, retained readings and storage contract.
//! Keeps container samples, rollups and attempt figures independent of the SQLite backend.
use super::StoreError;
use crate::runner_usage::UsageMinute;

/// Stable identity of a container within a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerId {
    /// Runtime container identifier.
    pub container_id: String,
    /// Job identifier.
    pub job_id: String,
}

/// One measurement of a container.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// Identity of the measured container.
    pub container: ContainerId,
    /// Sampling time in Unix milliseconds.
    pub ts_ms: i64,
    /// `container.cpu.usage`.
    pub cpu_usage: f64,
    /// `container.memory.usage` in bytes.
    pub memory_usage: u64,
    /// Interval duration in milliseconds, or none for a legacy five-second sample.
    pub interval_ms: Option<u64>,
    /// Number of one-second readings in the interval, if known.
    pub reading_count: Option<u64>,
    /// Maximum one-second CPU use, in CPUs.
    pub cpu_max: Option<f64>,
    /// Maximum sampled memory use in bytes.
    pub memory_max: Option<u64>,
    /// Job name (`wrq.job.name`).
    pub job_name: Option<String>,
    /// Source project (`wrq.source.project`).
    pub source_project: Option<String>,
    /// Job kind (`wrq.kind`).
    pub kind: Option<String>,
    /// Host (`wrq.host`).
    pub host: Option<String>,
    /// Named CPU pool at sampling time (`wrq.pool`), when known.
    pub pool: Option<String>,
    /// Service (`wrq.service`).
    pub service: Option<String>,
    /// Cumulative throttled time in microseconds, when available.
    pub cpu_throttled_usec: Option<u64>,
    /// Cumulative cgroup CPU PSI `some` stall, in microseconds.
    pub cpu_pressure_usec: Option<u64>,
    /// Host CPU PSI `some` stalled shares over measured intervals.
    pub host_cpu_pressure: Vec<wrq_runner::HostPressureSegment>,
    /// The cgroup's `memory.peak` in bytes, when the kernel has it.
    pub memory_peak: Option<u64>,
    /// Final cumulative CPU time in microseconds, when known.
    pub final_cpu_usec: Option<u64>,
    /// Whether this is the container's last reading.
    #[expect(
        clippy::struct_field_names,
        reason = "matches the runner's final_sample field"
    )]
    pub final_sample: bool,
}

/// Sampled resource use in a time window, grouped by host or by host and pool.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowTotal {
    /// Host, when known.
    pub host: Option<String>,
    /// Named pool when the query groups by pool.
    pub pool: Option<String>,
    /// First included sample timestamp or rollup minute start.
    pub since_ms: i64,
    /// CPU-hours summed from sample intervals.
    pub cpu_hours: f64,
    /// GiB-hours summed from sample intervals.
    pub memory_gib_hours: f64,
    /// Sum of per-container throttled counter differences in seconds.
    pub throttled_seconds: f64,
    /// Whether retained rollups leave the throttled total incomplete.
    pub throttled_incomplete: bool,
}

/// One complete UTC minute of readings. Queries include a whole minute whenever it overlaps the
/// requested inclusive range; its end is `minute_start_ms + 60_000` (exclusive).
#[derive(Clone, Debug, PartialEq)]
pub struct Rollup {
    /// Container and job identity.
    pub container: ContainerId,
    /// Host on which the container was sampled.
    pub host: Option<String>,
    /// Inclusive UTC minute start, in Unix milliseconds.
    pub minute_start_ms: i64,
    /// Mean CPU use in CPUs.
    pub cpu_mean: f64,
    /// Maximum CPU use in CPUs.
    pub cpu_max: f64,
    /// Number of CPU readings.
    pub cpu_count: u64,
    /// Mean memory use in bytes.
    pub memory_mean: f64,
    /// Maximum memory use in bytes.
    pub memory_max: u64,
    /// Number of memory readings.
    pub memory_count: u64,
}

/// One host or tests-pool allocation observation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AllocationRecord {
    pub ts_ms: u64,
    pub host_name: String,
    pub scope: String,
    pub figures: crate::allocation_snapshot::AllocationFigures,
    /// Waiting jobs are host candidates, not pool members.
    pub cpu_waiting: Option<usize>,
    pub memory_waiting: Option<usize>,
}

/// Identity and end time of an eligible attempt with saved figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecentAttempt {
    pub job: String,
    pub attempt: u64,
    pub ended_ms: u64,
}

/// Durable access to resource samples and rollups.
pub(crate) trait SampleStore {
    /// Store a process minute and all its thread rows atomically.
    fn write_runner_usage(&self, minute: &UsageMinute<'_>) -> Result<(), StoreError>;
    /// Commit all hosts and ticks in the batch together.
    fn record_allocation(
        &self,
        snapshots: &[crate::allocation_snapshot::AllocationSnapshot],
    ) -> Result<(), StoreError>;
    fn read_allocations(&self, from: i64, to: i64) -> Result<Vec<AllocationRecord>, StoreError>;
    fn pool_contention(
        &self,
        job: &crate::Job,
        attempt: &wrq_runner::Attempt,
        from: i64,
        to: i64,
        pct: u32,
    ) -> Result<Vec<(i64, i64, bool)>, StoreError>;
    /// Store samples atomically in one transaction.
    fn write_batch(&self, samples: &[Sample]) -> Result<(), StoreError>;
    /// Store one sample.
    fn write(&self, sample: &Sample) -> Result<(), StoreError> {
        self.write_batch(std::slice::from_ref(sample))
    }
    /// Read samples in the inclusive time range, ordered by time.
    fn read(&self, id: &ContainerId, from: i64, to: i64) -> Result<Vec<Sample>, StoreError>;
    /// Sum sampled use per host over an inclusive time window.
    fn window_totals(&self, from: i64, to: i64) -> Result<Vec<WindowTotal>, StoreError> {
        self.grouped_window_totals(from, to, false)
    }
    /// With `by_pool`, return only named pools, separately for each known host.
    fn grouped_window_totals(
        &self,
        from: i64,
        to: i64,
        by_pool: bool,
    ) -> Result<Vec<WindowTotal>, StoreError>;
    /// Identify the containers of a job with retained samples.
    fn containers(&self, job_id: &str) -> Result<Vec<ContainerId>, StoreError>;
    /// Save figures once for a settled attempt.
    fn save_figures(
        &self,
        job: &str,
        attempt: u64,
        key: Option<&crate::run_figures::FiguresKey>,
        outcome: &str,
        ended: u64,
        figures: &crate::run_figures::RunFigures,
    ) -> Result<(), StoreError>;
    /// Read the newest eligible figures for a grouping key.
    fn last_figures(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
    ) -> Result<Vec<crate::run_figures::RunFigures>, StoreError> {
        self.figures_below_contention(key, limit, None)
    }
    fn figures_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        max_share: Option<f64>,
    ) -> Result<Vec<crate::run_figures::RunFigures>, StoreError>;
    /// Read identities of the newest eligible attempts for a grouping key.
    fn last_attempts(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
    ) -> Result<Vec<RecentAttempt>, StoreError>;
    /// Save an attempt's elapsed CPU buckets once, preserving missing buckets.
    fn store_profile(
        &self,
        job: &str,
        attempt: u64,
        profile: &[Option<f64>],
    ) -> Result<(), StoreError>;
    /// Combine the newest eligible attempts' stored profiles.
    fn last_profile(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError> {
        self.profile_below_contention(key, limit, minimum, percentile, declared_cpus, None)
    }
    /// Filter by known contention before taking the newest attempts.
    fn profile_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
        max_share: Option<f64>,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError>;
    /// Read figures by job id and attempt.
    fn attempt_figures(
        &self,
        job: &str,
        attempt: u64,
    ) -> Result<Option<crate::run_figures::RunFigures>, StoreError>;
    /// Read whole minute rollups overlapping the inclusive range, ordered by minute. Raw rows
    /// may also exist for a minute with a rollup if late samples await maintenance.
    fn read_rollups(&self, id: &ContainerId, from: i64, to: i64)
        -> Result<Vec<Rollup>, StoreError>;
    /// [`read`](Self::read) and [`read_rollups`](Self::read_rollups) of one range from one
    /// snapshot, so a retention pass committed meanwhile neither drops nor doubles a minute.
    fn read_with_rollups(
        &self,
        id: &ContainerId,
        from: i64,
        to: i64,
    ) -> Result<(Vec<Sample>, Vec<Rollup>), StoreError>;
    /// Atomically roll up and prune complete minutes outside the raw window and old rollups.
    fn retain(&self, now: i64, raw_ms: i64, rollup_ms: i64) -> Result<(), StoreError>;
}
