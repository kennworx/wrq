//! The TLA kind's comparison with earlier runs of the same configuration.
use crate::{
    tla_history_estimate::{estimate_from_history, reaching, EarlierRun},
    tla_progress::span,
    HistoryEstimate, LevelRecord,
};
use serde::{Deserialize, Serialize};

/// An earlier run at the level this run has reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    /// Its running time when it reached the level, in milliseconds.
    pub running_ms: u64,
    /// This run's time at the level minus that, negative when this run is ahead.
    pub difference_ms: i64,
    /// The difference as a whole percentage of that time.
    pub percent: i64,
    /// Its time comes from a record covering several levels, or from an engine that prints
    /// progress less often than tlx.
    pub coarse: bool,
}

/// Where a run stands against the earlier runs of its configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunComparison {
    /// The level this run has reached.
    pub depth: u64,
    /// Its running time at that level, in milliseconds.
    pub running_ms: u64,
    /// The newest comparable complete earlier run that reached the level, when one did.
    pub previous: Option<Previous>,
    /// The estimate from those runs, or why there is none.
    pub estimate: HistoryEstimate,
}

/// A time as it stands, to the second: `45s`, `9m12s`, `1h05m`.
fn elapsed(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// `difference` as a whole percentage of `base`, halves away from zero; `base` is not zero.
fn percentage(difference: i128, base: u64) -> i64 {
    let base = i128::from(base);
    let scaled = difference * 100;
    let half = if scaled < 0 { -base } else { base };
    i64::try_from((scaled * 2 + half) / (base * 2)).unwrap_or(i64::MAX)
}

/// The newest comparable complete run's time at the level `now` stands at.
fn previous_of(now: &LevelRecord, earlier: &[EarlierRun]) -> Option<Previous> {
    earlier
        .iter()
        .filter(|run| run.complete && run.comparable)
        .find_map(|run| {
            let then = run.series.get(reaching(run.series, now.to_depth)?)?;
            let difference = i128::from(now.running_ms) - i128::from(then.running_ms);
            (then.running_ms > 0).then(|| Previous {
                running_ms: then.running_ms,
                difference_ms: i64::try_from(difference).unwrap_or(i64::MAX),
                percent: percentage(difference, then.running_ms),
                coarse: then.coarse,
            })
        })
}

/// Compare a run's latest level with `earlier` runs, newest first: its time there against the
/// newest comparable complete run that reached the level, and the estimate from all of them.
/// None while the run has no level record.
#[must_use]
pub fn compare_with_history(
    series: &[LevelRecord],
    earlier: &[EarlierRun],
) -> Option<RunComparison> {
    let now = series.iter().rfind(|record| record.kind == "level")?;
    Some(RunComparison {
        depth: now.to_depth,
        running_ms: now.running_ms,
        previous: previous_of(now, earlier),
        estimate: estimate_from_history(series, earlier),
    })
}

impl RunComparison {
    /// The line text: `level 41, 9m12s (prev 7m05s, +30%), est 38m ±6m from 4 runs`. With no
    /// comparable complete run it is only the sentence that says there is no estimate.
    #[must_use]
    pub fn render(&self) -> String {
        let estimate = match self.estimate {
            HistoryEstimate::Withheld { reason } => reason.message().to_owned(),
            HistoryEstimate::Eta(from) => format!(
                "est {}{} from {} run{}{}",
                span(from.eta_ms.mid),
                if from.runs > 1 {
                    format!(" ±{}", span(from.eta_ms.half))
                } else {
                    String::new()
                },
                from.runs,
                if from.runs == 1 { "" } else { "s" },
                if from.coarse { " (coarse)" } else { "" },
            ),
        };
        match self.previous {
            Some(previous) => format!(
                "level {}, {} (prev {}, {:+}%), {estimate}",
                self.depth,
                elapsed(self.running_ms),
                elapsed(previous.running_ms),
                previous.percent,
            ),
            None => estimate,
        }
    }
}
