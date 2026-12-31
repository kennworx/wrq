//! Records observed attempt status and its retained resource readings.
//! Converts runner attempts into bounded status, resource series and CPU history.

use super::{Attempt, Deserialize, PathBuf, Phase, ResourceUse, Serialize, Step};
use crate::db_records::Stored;
use std::time::Duration;
use wrq_core::UnixMillis;

stored_record! {
{
    /// Public attempt facts. Logs and Docker replay counts remain in the runner's files, never in
    /// SQLite or in status/list responses.
    #[derive(Debug, Clone)]
}
pub struct AttemptStatus as AttemptStatusRecord : "AttemptStatus" {
    /// At most one thousand rows: older adjacent levels are merged.
    #[serde(default)]
    pub level_series: Vec<wrq_runner::LevelRecord>,
    /// The latest level fact sequence the coordinator has stored for the attempt.
    #[serde(default)]
    pub level_sequence: u64,
    #[serde(default)]
    pub facts: Option<wrq_runner::ExecFacts>,
    pub host: String,
    /// Scratch directory used by the active attempt, absent once it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<PathBuf>,
    @[serde(rename = "started_at", with = "wrq_core::utc_millis")]
    pub started_ms: u64,
    /// The enforced timeout of this attempt, absent from older observations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    @[serde(rename = "timeout", with = "super::optional_duration_millis")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    @[serde(rename = "ended_at", with = "wrq_core::utc_millis::optional")]
    pub ended_ms: Option<u64>,
    pub memory_limit: u64,
    #[serde(deserialize_with = "restore_usage")]
    pub usage: ResourceUse,
    #[serde(default)]
    @[serde(with = "wrq_core::optional_utc_text")]
    ~[serde(rename = "last_output_ms")]
    pub last_output_at: Option<UnixMillis>,
    ~[serde(with = "crate::db_records::sequence")]
    pub steps: Vec<Step>,
    pub diagnostics: Vec<String>,
    #[serde(default)]
    pub series: Vec<ResourceSample>,
    #[serde(default, skip_serializing_if = "CpuHistory::is_empty")]
    ~[serde(with = "crate::db_records")]
    pub(crate) cpu_history: CpuHistory,
    /// The runner has paused the attempt's containers.
    #[serde(default)]
    pub frozen: bool,
    /// Time spent frozen by overload control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ~[serde(with = "crate::db_records::optional")]
    pub overload_freeze: Option<wrq_runner::FreezeTime>,
    /// Instance that reported the pool attempt, retained until the next observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runner_instance: Option<String>,
    /// The runner has delivered the pause request to the supervisor.
    #[serde(default)]
    pub pause_requested: bool,
    /// Why the attempt ended out of memory when its containers together passed the job's quota.
    #[serde(default)]
    pub oom_reason: Option<String>,
    /// The lines of the attempt's log when it ended, counted once so the job list never reads the
    /// attempt's file to show them; none while it runs and for one that ended before this.
    #[serde(default)]
    pub log_lines: Option<u64>,
}
}

/// A bounded history of observed usage; timestamp is Unix milliseconds, CPU use thousandths
/// of a CPU and memory bytes. At most 120 samples are retained per attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSample {
    pub timestamp_ms: u64,
    pub cpu_millis: u64,
    pub memory: u64,
    /// Per-container cgroup memory in MiB, absent for older samples.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub containers: std::collections::BTreeMap<String, wrq_runner::ContainerMemory>,
}

stored_record! {
    {
        /// One CPU reading per elapsed-time bucket. Double the width when the attempt outgrows
        /// the buckets, keeping the earliest reading in merged buckets. The latest detail reading
        /// uses the remaining slot in the list response.
        #[derive(Debug, Default, Clone)]
    }
    pub(crate) struct CpuHistory as CpuHistoryRecord : "CpuHistory" {
        @[serde(with = "wrq_core::duration_text")]
        ~[serde(rename = "width_ms", with = "duration_millis")]
        width: Duration,
        pub(crate) points: Vec<(u64, u64)>,
    }
}

mod duration_millis {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::time::Duration;

    pub(super) fn serialize<S: Serializer>(value: &Duration, output: S) -> Result<S::Ok, S::Error> {
        if !value.subsec_nanos().is_multiple_of(1_000_000) {
            return Err(serde::ser::Error::custom(
                "expected a whole-millisecond duration",
            ));
        }
        let millis = u64::try_from(value.as_millis()).map_err(serde::ser::Error::custom)?;
        output.serialize_u64(millis)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Duration, D::Error> {
        u64::deserialize(input).map(Duration::from_millis)
    }
}

impl Stored for Step {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        wrq_runner::StoredStep::serialize(self, serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        wrq_runner::StoredStep::deserialize(deserializer)
    }
}

impl Stored for wrq_runner::FreezeTime {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        wrq_runner::StoredFreezeTime::serialize(self, serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        wrq_runner::StoredFreezeTime::deserialize(deserializer)
    }
}

impl CpuHistory {
    pub(crate) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    fn push(&mut self, timestamp: UnixMillis, cpu_millis: u64) {
        const BUCKETS: u128 = 59;
        let origin = self
            .points
            .first()
            .map_or(timestamp, |point| UnixMillis::from_millis(point.0));
        let bucket_at = |time: UnixMillis, width: Duration| {
            time.saturating_duration_since(origin).as_millis() / width.as_millis()
        };
        let mut width = self.width.max(Duration::from_secs(1));
        while bucket_at(timestamp, width) >= BUCKETS {
            width *= 2;
        }
        if width != self.width {
            self.points
                .dedup_by_key(|point| bucket_at(UnixMillis::from_millis(point.0), width));
            self.width = width;
        }
        let bucket = bucket_at(timestamp, width);
        if self
            .points
            .last()
            .is_none_or(|point| bucket_at(UnixMillis::from_millis(point.0), width) < bucket)
        {
            self.points.push((timestamp.as_millis(), cpu_millis));
        }
    }
}

pub(crate) const ATTEMPT_CLEANUP_PENDING: &str = "attempt cleanup is not complete";

impl AttemptStatus {
    pub(crate) fn started_at(&self) -> UnixMillis {
        UnixMillis::from_millis(self.started_ms)
    }

    pub(crate) fn ended_at(&self) -> Option<UnixMillis> {
        self.ended_ms.map(UnixMillis::from_millis)
    }

    pub(crate) fn record_usage(
        &mut self,
        previous: Option<&mut Self>,
        sampled_at: Option<UnixMillis>,
        running: bool,
    ) {
        if let Some(previous) = previous {
            self.series = std::mem::take(&mut previous.series);
            if running {
                self.cpu_history = std::mem::take(&mut previous.cpu_history);
            }
        }
        if running && self.cpu_history.is_empty() {
            // Older saved attempts have only the detail series. Seed from all available readings
            // before the next sample can evict one.
            for sample in &self.series {
                self.cpu_history.push(
                    UnixMillis::from_millis(sample.timestamp_ms),
                    sample.cpu_millis,
                );
            }
        }
        if let Some(timestamp) = sampled_at.filter(|at| {
            self.series.last().is_none_or(|sample| {
                at.saturating_duration_since(UnixMillis::from_millis(sample.timestamp_ms))
                    >= Duration::from_secs(1)
            })
        }) {
            if running {
                self.cpu_history.push(timestamp, self.usage.cpu_millis);
            }
            self.series.push(ResourceSample {
                timestamp_ms: timestamp.as_millis(),
                cpu_millis: self.usage.cpu_millis,
                memory: self.usage.memory,
                containers: self.usage.containers.clone(),
            });
            if self.series.len() > 120 {
                self.series.remove(0);
            }
        }
    }
}

fn restore_usage<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ResourceUse, D::Error> {
    let mut usage = ResourceUse::deserialize(deserializer)?;
    usage.running_container_ids = None;
    Ok(usage)
}

impl From<&Attempt> for AttemptStatus {
    fn from(attempt: &Attempt) -> Self {
        Self {
            level_series: attempt.level_series.clone(),
            level_sequence: 0,
            facts: attempt.facts.clone(),
            host: attempt.host.clone(),
            scratch_dir: (attempt.phase != Phase::Ended)
                .then(|| attempt.scratch_dir.clone())
                .flatten(),
            started_ms: attempt.started_ms,
            timeout_ms: Some(attempt.timeout_ms),
            ended_ms: attempt.ended_ms,
            memory_limit: attempt.memory_limit,
            usage: attempt.usage.clone(),
            last_output_at: attempt.last_output_ms.map(UnixMillis::from_millis),
            steps: attempt.steps.clone(),
            diagnostics: attempt.diagnostics.clone(),
            series: Vec::new(),
            cpu_history: CpuHistory::default(),
            frozen: attempt.frozen,
            overload_freeze: (attempt.overload_freeze != Default::default())
                .then(|| attempt.overload_freeze.clone()),
            runner_instance: attempt.observed_instance.clone(),
            pause_requested: attempt.pause_requested,
            oom_reason: attempt.oom_reason.clone(),
            log_lines: None,
        }
    }
}
