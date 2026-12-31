//! The history of TLA runs: one entry per run, written when it settles, with its level series
//! kept apart so listing runs never reads a series.
#![allow(
    missing_docs,
    reason = "entry fields and their units are documented on the types"
)]
use crate::{Job, Manager, Source, Store};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use wrq_core::UnixMillis;
use wrq_runner::{Counts, LevelRecord, Outcome, Phase};

/// The numeric history fields saturate at the largest `u64` millisecond span.
pub(super) fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What a run's configuration is called: its project, the job file's job name and the
/// configuration, as everywhere else in wrq.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunKey {
    pub project: String,
    pub job: String,
    pub configuration: String,
}

use wrq_core::utc_millis;

stored_record! {
{
    /// One run of a configuration. Start and end are Unix timestamps; sizes are bytes.
    /// A run is `complete` when the engine finished (passed or unexpected).
    /// Resuming a paused run rewrites the entry, including the time spent paused.
    #[derive(Debug, Clone, PartialEq, Eq)]
}
pub struct RunEntry as RunEntryRecord : "RunEntry" {
    /// The run's id: the attempt id of its first attempt.
    pub run: String,
    pub key: RunKey,
    /// The job's content id.
    pub job_id: String,
    /// The engine's name, and its full identity (tlx revision or TLC jar).
    pub engine: String,
    pub identity: String,
    /// Hashes of the model's sources and of its configuration; a change makes two runs'
    /// curves not comparable. Absent for a run submitted before they were kept.
    pub spec_hash: Option<String>,
    pub config_hash: Option<String>,
    pub size: Option<wrq_core::Size>,
    pub host: String,
    pub source: Source,
    @[serde(rename = "started_at", with = "utc_millis")]
    pub started_ms: u64,
    @[serde(rename = "ended_at", with = "utc_millis")]
    pub ended_ms: u64,
    pub outcome: Outcome,
    pub complete: bool,
    @[serde(rename = "running", with = "wrq_core::duration_text::millis")]
    pub running_ms: u64,
    pub counts: Counts,
    pub peak_memory: u64,
    pub peak_disk: u64,
    /// Final sampled bytes written, absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_bytes: Option<u64>,
    @[serde(rename = "paused", with = "wrq_core::duration_text::millis")]
    pub paused_ms: u64,
}
}

stored_record! {
{
    /// What a job remembers for its history entry that its current attempt does not hold: the
    /// hashes of its package, and the run so far across resumes.
    #[derive(Debug, Clone, Default)]
}
pub(crate) struct RunTrack as RunTrackRecord : "RunTrack" {
    /// The run id once a resume made it differ from the current attempt id; empty before.
    pub id: String,
    /// When the run's first attempt started, once a resume made it differ from the current one.
    #[serde(default)]
    @[serde(rename = "started_at", with = "utc_millis::optional")]
    pub started_ms: Option<u64>,
    @[serde(rename = "paused", with = "wrq_core::duration_text::millis")]
    pub paused_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    @[serde(rename = "resumed_at", with = "utc_millis::optional")]
    pub resumed_ms: Option<u64>,
    pub spec_hash: Option<String>,
    pub config_hash: Option<String>,
}
}

impl RunTrack {
    /// Hash the package: every file but the configuration for the spec, and the configuration
    /// with the checker's options for the configuration. Quint has no configuration file.
    pub(crate) fn of_package(contents: &wrq_core::TlaContents, options: &[String]) -> Self {
        let mut files: Vec<_> = contents.files().iter().collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let (config, sources): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|file| file.path == "model/job.cfg");
        let sources = sources
            .iter()
            .map(|file| format!("{} {}", file.path, wrq_core::sha256(&file.bytes)))
            .collect::<Vec<_>>()
            .join("\n");
        let mut settings: Vec<u8> = config.iter().flat_map(|file| file.bytes.clone()).collect();
        settings.extend(options.join("\n").bytes());
        Self {
            spec_hash: Some(wrq_core::sha256(sources.as_bytes())),
            config_hash: Some(wrq_core::sha256(&settings)),
            ..Self::default()
        }
    }
}

impl Job {
    pub(crate) fn queued_since(&self) -> u64 {
        self.run.resumed_ms.unwrap_or(self.submitted_ms)
    }

    /// A paused run is queued again: remember where it began and how long it waited.
    pub(crate) fn track_resume(&mut self, now: u64) {
        self.run.resumed_ms = Some(now);
        if self.run.id.is_empty() {
            self.run.id = self.attempt_id();
        }
        if let Some(attempt) = &self.attempt {
            self.run.started_ms.get_or_insert(attempt.started_ms);
        }
        if let Some(paused_since) = self.ended_ms {
            let pause = UnixMillis::from_millis(now)
                .saturating_duration_since(UnixMillis::from_millis(paused_since));
            self.run.paused_ms = duration_millis(Duration::from_millis(self.run.paused_ms) + pause);
        }
    }

    /// The entry and level series of a TLA run whose attempt just settled, ended or paused.
    pub(crate) fn run_entry(&self) -> Option<(RunEntry, Vec<LevelRecord>)> {
        let input = self.tla.as_ref()?;
        let attempt = self.attempt.as_ref()?;
        let outcome = self.outcome.clone()?;
        let series = attempt.level_series.clone();
        let last = series.last();
        let elapsed = attempt.facts.as_ref().map_or(Duration::ZERO, |facts| {
            Duration::from_millis(facts.elapsed_ms)
        });
        let recorded_running = last.map_or(Duration::ZERO, |record| {
            Duration::from_millis(record.running_ms)
        });
        let running = Duration::from_millis(self.prior_running_ms) + elapsed;
        let counts = attempt
            .facts
            .as_ref()
            .and_then(|facts| facts.tla.counts)
            .or_else(|| last.map(|record| record.counts))
            .unwrap_or_default();
        let peak = |value: fn(&LevelRecord) -> u64| series.iter().map(value).max().unwrap_or(0);
        let entry = RunEntry {
            run: self.run_id(),
            key: RunKey {
                project: self.source.project.clone(),
                job: self.name.clone(),
                configuration: input.configuration.clone(),
            },
            job_id: self.id.clone(),
            engine: input
                .identity
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .into(),
            identity: input.identity.clone(),
            spec_hash: self.run.spec_hash.clone(),
            config_hash: self.run.config_hash.clone(),
            size: self.size,
            host: attempt.host.clone(),
            source: self.source.clone(),
            started_ms: self.run.started_ms.unwrap_or(attempt.started_ms),
            ended_ms: self.ended_ms.or(attempt.ended_ms)?,
            complete: matches!(outcome, Outcome::Passed | Outcome::Unexpected),
            outcome,
            running_ms: duration_millis(running.max(recorded_running)),
            counts,
            peak_memory: attempt
                .usage
                .peak_memory
                .max(peak(|record| record.resources.memory_peak.unwrap_or(0))),
            peak_disk: peak(|record| record.resources.disk_bytes),
            written_bytes: self.written_bytes,
            paused_ms: self.run.paused_ms,
        };
        Some((entry, series))
    }
}

impl<S: Store> Manager<S> {
    /// Write the history entry of a job whose attempt just settled; a job still running has none.
    pub(crate) fn record_settled(&mut self, id: &str) -> Result<()> {
        let settled = self
            .state
            .jobs
            .get(id)
            .filter(|job| matches!(job.phase, Phase::Ended | Phase::Paused))
            .and_then(Job::run_entry);
        if let Some((entry, series)) = settled {
            self.store.record_run(&entry, &series)?;
            // Dropping a run also drops its committed facts and acknowledgement.
            if !self.pending_history.contains(&entry.key) {
                self.pending_history.push(entry.key);
            }
        }
        Ok(())
    }
}
