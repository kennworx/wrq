//! Pure estimate of when declared resources are released.

use crate::waiting_numbers::{duration, typical_holder_span};
use std::time::Duration;

/// Timing and recent history supplied for one admitted job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstimateTiming {
    /// Admitted job id.
    pub id: crate::JobId,
    /// Job name.
    pub name: String,
    /// Time run so far, in seconds.
    pub elapsed_secs: u64,
    /// Time cap, if known.
    pub cap_secs: Option<u64>,
    /// Recent durations in seconds, oldest first.
    pub durations_secs: Vec<u64>,
}

impl EstimateTiming {
    pub(crate) fn typical_duration(&self) -> Option<Duration> {
        typical_holder_span(
            self.durations_secs.iter().copied().map(Duration::from_secs),
            self.cap_secs.map(Duration::from_secs),
        )
        .ok()
    }
}

/// A holder's resource counts and typical end, expressed as running seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstimateHolder {
    /// Job name.
    pub name: String,
    /// CPUs released when this job ends.
    pub cpus: u32,
    /// Memory released in MiB.
    pub memory_mib: u64,
    /// Running seconds so far.
    pub elapsed_secs: u64,
    /// Whether a timing record exists for this holder.
    pub timing_available: bool,
    /// Typical running duration from history or cap, if known.
    pub typical_secs: Option<u64>,
    /// Number of history samples used; fewer than three identifies a cap.
    pub samples: usize,
}

/// A holder converted from seconds at the estimation boundary.
#[derive(Clone, Copy)]
pub(crate) struct TimedHolder<'a> {
    pub(crate) name: &'a str,
    pub(crate) cpus: u32,
    pub(crate) memory_mib: u64,
    pub(crate) elapsed: Duration,
    pub(crate) timing_available: bool,
    pub(crate) typical: Option<Duration>,
    pub(crate) samples: usize,
}

/// The resource ask, free resources, and the holders expected to release more.
#[derive(Debug, Clone, Copy)]
pub struct EstimateInput<'a> {
    /// CPUs needed.
    pub needs_cpus: u32,
    /// Memory needed in MiB.
    pub needs_memory_mib: u64,
    /// CPUs free now.
    pub free_cpus: u32,
    /// Memory free now in MiB.
    pub free_memory_mib: u64,
    /// Current holders and their typical ends.
    pub holders: &'a [EstimateHolder],
}

/// An estimate and its source, or why it cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StartEstimate {
    /// Both demands already fit.
    Now,
    /// First simulated time that both demands fit.
    Available {
        /// Seconds from now.
        in_secs: u64,
        /// Name of the holder whose release made the job fit.
        source: String,
        /// Holder's median or cap in seconds.
        typical_secs: u64,
        /// Number of recent durations (under three means cap).
        samples: usize,
        /// How long the first released overdue holder is past its typical end.
        overdue_secs: u64,
    },
    /// No defensible estimate, with an explanation.
    Unavailable {
        /// Explanation.
        reason: String,
    },
}

/// Render the estimate, labelling its source and any overdue holder.
#[must_use]
pub fn render_start_estimate(estimate: &StartEstimate) -> String {
    use std::fmt::Write;
    match estimate {
        StartEstimate::Unavailable { reason } => format!("— {}", reason.strip_prefix("— ").unwrap_or(reason)),
        StartEstimate::Now => "expected start any moment (estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds)".into(),
        StartEstimate::Available {
            in_secs,
            source,
            typical_secs,
            samples,
            overdue_secs,
        } => {
            let mut text = format!(
                "expected start in about {} (estimate from ",
                duration(Duration::from_secs(*in_secs))
            );
            if *samples >= 3 {
                write!(
                    text,
                    "the last {samples} runs of {source}: median {}",
                    duration(Duration::from_secs(*typical_secs))
                )
                .expect("writing to a string");
            } else {
                write!(
                    text,
                    "the cap: {}",
                    duration(Duration::from_secs(*typical_secs))
                )
                .expect("writing to a string");
                if source.is_empty() {
                    text.push_str("; holder name unavailable");
                }
            }
            text.push(')');
            if *overdue_secs > 0 {
                write!(
                    text,
                    "; the first is past its typical end by {}",
                    duration(Duration::from_secs(*overdue_secs))
                )
                .expect("writing to a string");
            }
            text.push_str("; estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
            text
        }
    }
}

/// Simulate releases for a job as if it were first, assuming CPUs are interchangeable and each
/// holder ends after its supplied typical duration (a median, or cap with fewer than three runs).
/// A holder past its typical duration frees resources now. This does not model queued jobs, host
/// eligibility, lending, pool shares, holds or frozen jobs; callers must account for them. A
/// relevant holder without a typical duration makes the estimate unavailable, since it might end
/// earlier than a holder with a known time.
#[must_use]
pub fn estimate_start(input: &EstimateInput<'_>) -> StartEstimate {
    estimate_start_with_holders(
        input.needs_cpus,
        input.needs_memory_mib,
        input.free_cpus,
        input.free_memory_mib,
        input.holders.iter().map(|holder| TimedHolder {
            name: &holder.name,
            cpus: holder.cpus,
            memory_mib: holder.memory_mib,
            elapsed: Duration::from_secs(holder.elapsed_secs),
            timing_available: holder.timing_available,
            typical: holder.typical_secs.map(Duration::from_secs),
            samples: holder.samples,
        }),
    )
}

pub(crate) fn estimate_start_with_holders<'a>(
    needs_cpus: u32,
    needs_memory_mib: u64,
    mut free_cpus: u32,
    mut free_memory_mib: u64,
    holders: impl ExactSizeIterator<Item = TimedHolder<'a>> + Clone,
) -> StartEstimate {
    if free_cpus >= needs_cpus && free_memory_mib >= needs_memory_mib {
        return StartEstimate::Now;
    }
    let (total_cpus, total_memory) =
        holders
            .clone()
            .fold((free_cpus, free_memory_mib), |(cpus, memory), holder| {
                (
                    cpus.saturating_add(holder.cpus),
                    memory.saturating_add(holder.memory_mib),
                )
            });
    if total_cpus < needs_cpus || total_memory < needs_memory_mib {
        return StartEstimate::Unavailable { reason: format!("no holder will free enough: needs {needs_cpus} CPUs and {} GiB; at most {total_cpus} CPUs and {} GiB available", crate::waiting_numbers::gib(needs_memory_mib), crate::waiting_numbers::gib(total_memory)) };
    }
    let mut events = Vec::with_capacity(holders.len());
    for holder in holders {
        let contributes = (free_cpus < needs_cpus && holder.cpus > 0)
            || (free_memory_mib < needs_memory_mib && holder.memory_mib > 0);
        if !contributes {
            continue;
        }
        if !holder.timing_available {
            return StartEstimate::Unavailable {
                reason: "holder timing unavailable".into(),
            };
        }
        let Some(typical) = holder.typical else {
            return StartEstimate::Unavailable {
                reason: "no cap and fewer than three durations".into(),
            };
        };
        events.push((typical.saturating_sub(holder.elapsed), typical, holder));
    }
    events.sort_by_key(|event| event.0);
    let mut overdue = Duration::ZERO;
    for (remaining, typical, holder) in events {
        if overdue.is_zero() {
            overdue = holder.elapsed.saturating_sub(typical);
        }
        free_cpus = free_cpus.saturating_add(holder.cpus);
        free_memory_mib = free_memory_mib.saturating_add(holder.memory_mib);
        if free_cpus >= needs_cpus && free_memory_mib >= needs_memory_mib {
            return StartEstimate::Available {
                in_secs: remaining.as_secs(),
                source: holder.name.to_owned(),
                typical_secs: typical.as_secs(),
                samples: holder.samples.min(20),
                overdue_secs: overdue.as_secs(),
            };
        }
    }
    StartEstimate::Unavailable {
        reason: "no holder will free enough".into(),
    }
}
