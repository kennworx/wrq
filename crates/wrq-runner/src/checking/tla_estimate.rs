//! The TLA kind's `estimate`: the time a check has left, from its level series.
use crate::{model::MAX_ATTEMPT_DURATION, LevelRecord};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Fewer levels than this and the growth of the search says nothing yet.
pub const MIN_LEVELS: u64 = 6;

/// One progress sample of a level series, as the estimate reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Depth of the last level the sample covers.
    pub depth: u64,
    /// Distinct states found by then.
    pub distinct: u64,
    /// States found but not yet expanded.
    pub queue: u64,
    /// Running time of the check by then, in milliseconds.
    pub running_ms: u64,
    /// How often the engine prints progress, in milliseconds: a time is known to within it.
    pub resolution_ms: u64,
    /// The engine prints progress less often than tlx, so times are coarser.
    pub coarse: bool,
}

/// How far the remaining time can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Measured on tlx's ten second resolution.
    Firm,
    /// Measured on once-a-minute progress (TLC): the times it rests on are coarse.
    Coarse,
}

/// Why no remaining time is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Withheld {
    /// The series has fewer than [`MIN_LEVELS`] levels.
    TooFewLevels,
    /// The queue is not shrinking, so the search has no end in sight yet.
    QueueGrowing,
    /// No running time passed between the samples used.
    NoElapsedTime,
}

impl Withheld {
    /// The sentence to show instead of an estimate.
    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::TooFewLevels => "no estimate yet: too few levels searched",
            Self::QueueGrowing => "no honest estimate: the queue is still growing",
            Self::NoElapsedTime => "no estimate yet: no time has passed between samples",
        }
    }
}

/// The time a check has left, or why none is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Estimate {
    /// Milliseconds of running time left, with how far to trust them.
    Eta {
        /// Remaining running time in milliseconds.
        eta_ms: u64,
        /// How far to trust it.
        confidence: Confidence,
    },
    /// No estimate, and why.
    Withheld {
        /// Why.
        reason: Withheld,
    },
}

/// The window of samples a rate is measured over spans at least this many levels...
const WINDOW_LEVELS: u64 = 4;
/// ...and this many progress resolutions of running time, so that times known only to within
/// one resolution still give a rate to within a sixth.
const WINDOW_RESOLUTIONS: u32 = 6;

/// States already expanded: found, and no longer waiting on the queue.
fn expanded(sample: &Sample) -> u64 {
    sample.distinct.saturating_sub(sample.queue)
}

/// The remaining time of a check from its samples, oldest first.
///
/// Over a recent window, the states found divided by the states expanded is the average number
/// of new states one expansion yields. Below one the queue shrinks, by the expansions minus the
/// finds, and runs out after the queue divided by that shrinkage, at the window's own pace.
#[must_use]
pub fn estimate_levels(samples: &[Sample]) -> Estimate {
    let withheld = |reason| Estimate::Withheld { reason };
    let Some((last, earlier)) = samples.split_last() else {
        return withheld(Withheld::TooFewLevels);
    };
    if earlier.is_empty() || last.depth < MIN_LEVELS {
        return withheld(Withheld::TooFewLevels);
    }
    let running = Duration::from_millis(last.running_ms);
    let window =
        (Duration::from_millis(last.resolution_ms) * WINDOW_RESOLUTIONS).min(MAX_ATTEMPT_DURATION);
    let start = earlier
        .iter()
        .rposition(|at| {
            last.depth.saturating_sub(at.depth) >= WINDOW_LEVELS
                && running.saturating_sub(Duration::from_millis(at.running_ms)) >= window
        })
        .unwrap_or(0);
    let first = earlier.get(start).unwrap_or(last);
    let elapsed = running.saturating_sub(Duration::from_millis(first.running_ms));
    if elapsed.is_zero() {
        return withheld(Withheld::NoElapsedTime);
    }
    let found = last.distinct.saturating_sub(first.distinct);
    let done = expanded(last).saturating_sub(expanded(first));
    let Some(shrink) = done.checked_sub(found).filter(|shrink| *shrink > 0) else {
        return withheld(Withheld::QueueGrowing);
    };
    let eta_ms = u128::from(last.queue) * elapsed.as_millis() / u128::from(shrink);
    Estimate::Eta {
        eta_ms: u64::try_from(eta_ms).unwrap_or(u64::MAX),
        confidence: if earlier
            .iter()
            .skip(start)
            .chain(std::iter::once(last))
            .any(|sample| sample.coarse)
        {
            Confidence::Coarse
        } else {
            Confidence::Firm
        },
    }
}

/// The TLA kind's `estimate`: the remaining time from a run's level series. Heartbeat, resume
/// and memory markers carry no new level and are skipped, as is a record that repeats a depth.
#[must_use]
pub fn estimate_tla(series: &[LevelRecord]) -> Estimate {
    let mut samples: Vec<Sample> = Vec::new();
    for record in series
        .iter()
        .filter(|record| record.kind == "level" && record.counts_known)
    {
        if samples
            .last()
            .is_some_and(|last| record.to_depth <= last.depth)
        {
            continue;
        }
        samples.push(Sample {
            depth: record.to_depth,
            distinct: record.counts.distinct,
            queue: record.counts.queue,
            running_ms: record.running_ms,
            resolution_ms: record.resolution_ms,
            coarse: record.coarse,
        });
    }
    estimate_levels(&samples)
}
