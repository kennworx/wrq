//! The TLA kind's estimate from earlier runs of the same configuration: the rest of each
//! comparable complete run's curve from this run's level, scaled by this run's pace against it.
use crate::{LevelRecord, MIN_LEVELS};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// A value with the distance to the farthest run that made it: `mid ± half`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spread {
    /// The mean over the runs.
    pub mid: u64,
    /// The largest distance of any run's value from the mean.
    pub half: u64,
}

/// Why no estimate from earlier runs is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoHistoryEstimate {
    /// No comparable complete run reaches the level this run is at.
    NoComparableRun,
    /// This run has fewer than [`MIN_LEVELS`] levels: its pace says nothing yet.
    TooFewLevels,
    /// No running time had passed at this run's current level.
    NoElapsedTime,
}

impl NoHistoryEstimate {
    /// The sentence to show instead of an estimate.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::NoComparableRun => "no estimate: no comparable complete run to estimate from",
            Self::TooFewLevels => "no estimate yet: too few levels searched",
            Self::NoElapsedTime => "no estimate yet: no time has passed at this level",
        }
    }
}

/// An earlier run of the same key, as the estimate reads it.
#[derive(Debug, Clone, Copy)]
pub struct EarlierRun<'a> {
    /// The run finished (passed or unexpected).
    pub complete: bool,
    /// Its spec and configuration hashes equal this run's.
    pub comparable: bool,
    /// Its whole running time in milliseconds.
    pub running_ms: u64,
    /// Its level series.
    pub series: &'a [LevelRecord],
}

/// The estimate and how many runs it rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromRuns {
    /// The runs it rests on.
    pub runs: u64,
    /// Remaining running time in milliseconds.
    pub eta_ms: Spread,
    /// Peak memory of the whole run in bytes, when the series has any.
    pub peak_memory: Option<Spread>,
    /// Peak disk of the whole run in bytes.
    pub peak_disk: Option<Spread>,
    /// A time it rests on is coarser than tlx's.
    pub coarse: bool,
}

/// The estimate from earlier runs, or why none is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HistoryEstimate {
    /// An estimate.
    Eta(FromRuns),
    /// No estimate, and why.
    Withheld {
        /// Why.
        reason: NoHistoryEstimate,
    },
}

/// What one earlier run says about the rest of this one.
struct Reading {
    eta: Duration,
    peak_memory: Option<u64>,
    peak_disk: u64,
    coarse: bool,
}

/// What this run has used so far.
struct Own {
    memory: Option<u64>,
    disk: u64,
}

/// Memory as a record's peak so far says it: the cgroup peak never falls.
fn memory_so_far(record: &LevelRecord) -> Option<u64> {
    record
        .resources
        .memory_peak
        .max(record.resources.memory_current)
}

/// Memory at a record's moment, for the part of an earlier run still ahead of this one: the
/// peak of the whole run so far would count what that run used before this run's level.
fn memory_then(record: &LevelRecord) -> Option<u64> {
    record
        .resources
        .memory_current
        .or(record.resources.memory_peak)
}

/// The level record of `series` that first reaches `depth`: a record covering several levels
/// reaches all of them at its own time, so the time is a step, never an invented point.
pub(crate) fn reaching(series: &[LevelRecord], depth: u64) -> Option<usize> {
    series
        .iter()
        .position(|record| record.kind == "level" && record.to_depth >= depth)
}

/// The rest of `run` from the level `now` stands at, at this run's pace against it so far.
fn read_run(depth: u64, running: Duration, own: &Own, run: &EarlierRun) -> Option<Reading> {
    let at = reaching(run.series, depth)?;
    let then = run.series.get(at)?;
    let elapsed = Duration::from_millis(then.running_ms);
    if elapsed.is_zero() {
        return None;
    }
    let total = Duration::from_millis(run.running_ms).max(
        run.series.last().map_or(Duration::ZERO, |last| {
            Duration::from_millis(last.running_ms)
        }),
    );
    let left = total.saturating_sub(elapsed);
    let ahead = run.series.get(at..)?;
    // Scale in whole milliseconds in widened arithmetic; clamp each ETA before averaging.
    let eta_ms = left.as_millis() * running.as_millis() / elapsed.as_millis();
    Some(Reading {
        eta: Duration::from_millis(u64::try_from(eta_ms).unwrap_or(u64::MAX)),
        peak_memory: ahead.iter().filter_map(memory_then).max().max(own.memory),
        peak_disk: ahead
            .iter()
            .map(|record| record.resources.disk_bytes)
            .max()
            .unwrap_or(0)
            .max(own.disk),
        coarse: then.coarse,
    })
}

/// The mean of `values` and the distance to the one farthest from it.
fn spread(values: &[u64]) -> Option<Spread> {
    let count = u128::try_from(values.len())
        .ok()
        .filter(|count| *count > 0)?;
    let mid =
        u64::try_from(values.iter().map(|value| u128::from(*value)).sum::<u128>() / count).ok()?;
    let half = values.iter().map(|value| value.abs_diff(mid)).max()?;
    Some(Spread { mid, half })
}

/// The estimate of a run's finish and peaks from its series and the earlier runs of its key.
///
/// Only complete runs with the same spec and configuration count. Each is read at the level this
/// run has reached: what it still had to do from there, in time, is scaled by how long this run
/// took to reach the level against how long that run did. Its memory and disk from there on, and
/// this run's own so far, give the peaks. The estimate is the mean over those runs, with how far
/// the farthest one is from it, and says how many it rests on. A run that never reached the level,
/// or reached it in no time, is left out. The coarse flag is set when this run's latest level
/// or the earlier level it was set against comes from an engine that prints progress less often
/// than tlx.
#[must_use]
pub fn estimate_from_history(series: &[LevelRecord], earlier: &[EarlierRun]) -> HistoryEstimate {
    let withheld = |reason| HistoryEstimate::Withheld { reason };
    let usable: Vec<_> = earlier
        .iter()
        .filter(|run| run.complete && run.comparable)
        .collect();
    if usable.is_empty() {
        return withheld(NoHistoryEstimate::NoComparableRun);
    }
    let Some(now) = series.iter().rfind(|record| record.kind == "level") else {
        return withheld(NoHistoryEstimate::TooFewLevels);
    };
    if now.to_depth < MIN_LEVELS {
        return withheld(NoHistoryEstimate::TooFewLevels);
    }
    let running = Duration::from_millis(now.running_ms);
    if running.is_zero() {
        return withheld(NoHistoryEstimate::NoElapsedTime);
    }
    let own = Own {
        memory: series.iter().filter_map(memory_so_far).max(),
        disk: series
            .iter()
            .map(|record| record.resources.disk_bytes)
            .max()
            .unwrap_or(0),
    };
    let readings: Vec<Reading> = usable
        .iter()
        .filter_map(|run| read_run(now.to_depth, running, &own, run))
        .collect();
    let times: Vec<u64> = readings
        .iter()
        .map(|reading| crate::runner::millis(reading.eta))
        .collect();
    let memory: Vec<u64> = readings
        .iter()
        .filter_map(|reading| reading.peak_memory)
        .collect();
    let disk: Vec<u64> = readings.iter().map(|reading| reading.peak_disk).collect();
    let Some(eta_ms) = spread(&times) else {
        return withheld(NoHistoryEstimate::NoComparableRun);
    };
    HistoryEstimate::Eta(FromRuns {
        runs: u64::try_from(readings.len()).unwrap_or(u64::MAX),
        eta_ms,
        peak_memory: spread(&memory),
        peak_disk: spread(&disk),
        coarse: now.coarse || readings.iter().any(|reading| reading.coarse),
    })
}
