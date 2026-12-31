//! Pure rendering of a waiting job's ledger snapshot.
use crate::{JobId, QueueHold, UnixMillis};
use std::fmt::Write;
use std::time::Duration;

/// A running holder's time cap and elapsed running time, in seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderInfo {
    /// The admitted job's id.
    pub id: JobId,
    /// Running time cap.
    pub cap_secs: u64,
    /// Running time already spent.
    pub elapsed_secs: u64,
}

impl HolderInfo {
    pub(crate) fn remaining(&self) -> Duration {
        Duration::from_secs(self.cap_secs).saturating_sub(Duration::from_secs(self.elapsed_secs))
    }
}

/// Cap and elapsed time of the first resource holder expected to end.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FirstEnd {
    /// Running time cap, in seconds.
    pub cap_secs: u64,
    /// Time already run, in seconds.
    pub elapsed_secs: u64,
    /// Seconds until the cap, if computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_secs: Option<u64>,
}

/// A first-position estimate and the assumptions that limit it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WaitingEstimate {
    /// The estimate or its reason for being unavailable.
    pub result: crate::StartEstimate,
    /// The estimate assumes CPUs are interchangeable.
    pub interchangeable_cpus: bool,
    /// The estimate ignores lending.
    pub ignores_lending: bool,
    /// The estimate ignores tests-pool shares.
    pub ignores_shares: bool,
    /// The estimate treats this job as first in the queue.
    pub first_position_only: bool,
}

/// A tests-pool job's CPUs as counted when `admit_by_history.cpu` is on, in thousandths of a CPU.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WaitingCountedCpus {
    /// The waiting job's counted CPUs: its measured demand, or its declared CPUs without history.
    pub needs_milli_cpus: u64,
    /// The pool's CPUs not counted for a running job.
    pub free_milli_cpus: u64,
    /// The pool's size in CPUs.
    pub pool_cpus: u64,
    /// The CPUs counted for the pool's running jobs.
    pub held_milli_cpus: u64,
}

/// A tests-pool job's memory as counted when `admit_by_history.memory` is on, in MiB. The job's
/// counted memory is `needs_memory_mib` of the numbers and the free memory is what no running job's
/// counted memory holds.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WaitingCountedMemory {
    /// The job's declared memory.
    pub declared_mib: u64,
    /// The overrun margin that admission keeps free besides the counted memory.
    pub margin_mib: u64,
}

/// Numbers captured for one waiting job on one host, in MiB and CPU counts.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WaitingNumbers {
    /// CPUs needed.
    pub needs_cpus: u32,
    /// The home CPU set the job needs.
    pub cpu_side: crate::Side,
    /// Free TLA CPUs.
    pub free_tla: usize,
    /// Total TLA CPUs.
    pub total_tla: usize,
    /// Free general CPUs.
    pub free_general: usize,
    /// Total general CPUs.
    pub total_general: usize,
    /// TLA CPUs lent to container jobs.
    pub lent_tla: usize,
    /// Cap on lending TLA CPUs.
    pub lending_cap: usize,
    /// Number of jobs holding lent TLA CPUs.
    pub lent_holders: usize,
    /// Memory needed in MiB.
    pub needs_memory_mib: u64,
    /// Free usable memory in MiB.
    pub free_memory_mib: u64,
    /// Total usable memory in MiB.
    pub total_memory_mib: u64,
    /// Number of jobs holding general CPUs.
    pub cpu_holders: usize,
    /// Number of jobs holding memory.
    pub memory_holders: usize,
    /// First holder's cap and elapsed time, when known.
    pub first_end: Option<FirstEnd>,
    /// One-based queue position.
    pub position: usize,
    /// Number of waiting jobs.
    pub total_waiting: usize,
    /// Higher priority jobs ahead.
    pub higher_priority: usize,
    /// Whole queue hold, if any.
    pub hold: Option<QueueHold>,
    /// First-position estimate and its assumptions, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<WaitingEstimate>,
    /// Counted CPUs of a tests-pool job, when admission is by history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_cpus: Option<WaitingCountedCpus>,
    /// Counted memory of a tests-pool job, when admission is by history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted_memory: Option<WaitingCountedMemory>,
    /// Host CPU pressure reason when the brake prevents admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brake_reason: Option<String>,
    /// Declared CPUs admitted to the tests pool, when the job waits for that pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_declared_cpus: Option<u32>,
    /// Declared CPUs exceeding the tests pool's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_overbooked_cpus: Option<u32>,
    /// Seconds left before pressure has settled enough to consider this admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle_secs: Option<u64>,
    /// Pool load or CPU headroom blocking an overbooked admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_reason: Option<String>,
    #[serde(skip)]
    pub(crate) load_reason_has_room: bool,
    /// Both pool loads and available lent CPUs, independent of the waiting reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_state: Option<String>,
    /// Whether CPUs prevent admission.
    pub waits_for_cpus: bool,
    /// Whether memory prevents admission.
    pub waits_for_memory: bool,
    /// Alternative quota if the job gets tests pool CPUs instead of exclusive CPUs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_alternative_mib: Option<u64>,
}

impl WaitingNumbers {
    /// Whether the rendered sentence includes the ledger's actual-room accounting.
    #[must_use]
    pub fn sentence_has_room(&self) -> bool {
        self.load_reason_has_room
            && self.hold.is_none()
            && (self.pool_state.is_some()
                || (self.settle_secs.is_none() && self.brake_reason.is_none()))
    }
}

pub(crate) fn pool_or_exclusive(pool: u64, exclusive: u64, free: u64) -> String {
    let words = crate::MemoryCap::words;
    format!(
        "tests pool CPUs or exclusive memory ({} pool quota; {} needed exclusively, {} free)",
        words(pool),
        words(exclusive),
        words(free)
    )
}

/// Median of up to the 20 most recent holder durations, or its cap with fewer than three.
/// Durations are ordered oldest first and expressed in seconds; an even median rounds down.
///
/// # Errors
/// Returns a reason when fewer than three durations and no cap are known.
pub fn typical_wait_holder_duration(
    samples: &[u64],
    cap_secs: Option<u64>,
) -> Result<u64, &'static str> {
    typical_holder_span(
        samples.iter().copied().map(Duration::from_secs),
        cap_secs.map(Duration::from_secs),
    )
    .map(|span| span.as_secs())
}

#[expect(
    clippy::indexing_slicing,
    reason = "a median needs at least three values"
)]
pub(crate) fn typical_holder_span(
    samples: impl DoubleEndedIterator<Item = Duration>,
    cap: Option<Duration>,
) -> Result<Duration, &'static str> {
    let mut recent: Vec<_> = samples.rev().take(20).collect();
    if recent.len() < 3 {
        return cap.ok_or("— no cap and fewer than three durations");
    }
    recent.sort_unstable();
    let high = recent[recent.len() / 2];
    let low = recent[(recent.len() - 1) / 2];
    let midpoint = low.saturating_add(high.saturating_sub(low) / 2);
    Ok(Duration::from_secs(midpoint.as_secs()))
}

/// Render the snapshot without reading the clock or the ledger.
#[must_use]
pub fn waiting_sentence(n: &WaitingNumbers) -> String {
    if let Some(hold) = &n.hold {
        let mut text = queue_hold_prefix(hold.since);
        if !hold.reason.is_empty() {
            write!(text, " ({})", hold.reason).expect("writing to a string");
        }
        if let Some(counted) = &n.counted_cpus {
            counted_need(&mut text, n, counted);
        }
        if let Some(estimate) = &n.estimate {
            write!(text, "; {}", crate::render_start_estimate(&estimate.result))
                .expect("writing to a string");
        }
        return text;
    }
    let mut text = format!(
        "#{} of {}, behind {} {} of higher priority",
        n.position,
        n.total_waiting,
        n.higher_priority,
        plural(n.higher_priority, "job", "jobs")
    );
    if let (Some(declared), Some(overbooked)) = (n.pool_declared_cpus, n.pool_overbooked_cpus) {
        write!(
            text,
            "; tests pool: {declared} CPUs declared, {overbooked} overbooked"
        )
        .expect("writing to a string");
    }
    if let Some(state) = &n.pool_state {
        write!(text, "; {state}").expect("writing to a string");
    }
    // The shared-pool explanation includes both blockers, unlike the single-pool fields.
    if let (Some(_), Some(reason)) = (&n.pool_state, &n.load_reason) {
        return format!("{text}; {reason}");
    }
    if let Some(seconds) = n.settle_secs {
        return format!("{text}; settling ({seconds} s)");
    }
    if let Some(reason) = n.brake_reason.as_ref().or(n.load_reason.as_ref()) {
        return format!("{text}; {reason}");
    }
    if let Some(pool) = n.pool_alternative_mib {
        return format!(
            "{text}; waiting for {}",
            pool_or_exclusive(pool, n.needs_memory_mib, n.free_memory_mib)
        );
    }
    if let (false, Some(counted)) = (n.waits_for_cpus, &n.counted_cpus) {
        // Waiting for memory or a place in the queue, the job still shows what it counts.
        counted_need(&mut text, n, counted);
    }
    if n.waits_for_cpus {
        match (n.cpu_side, &n.counted_cpus) {
            (crate::Side::General, Some(counted)) => {
                counted_need(&mut text, n, counted);
                counted_holders(&mut text, n, counted);
            }
            (crate::Side::General, None) => {
                let held = n.total_general.saturating_sub(n.free_general);
                write!(
                    text,
                    "; needs {} {}; {} free of {} general; {} of {} TLA CPUs lent",
                    n.needs_cpus,
                    plural(n.needs_cpus as usize, "CPU", "CPUs"),
                    n.free_general,
                    n.total_general,
                    n.lent_tla,
                    n.lending_cap
                )
                .expect("writing to a string");
                if n.lent_holders > 0 {
                    write!(
                        text,
                        " by {} {}",
                        n.lent_holders,
                        plural(n.lent_holders, "job", "jobs")
                    )
                    .expect("writing to a string");
                }
                write!(
                    text,
                    "; {} general {} held by {} {}",
                    held,
                    plural(held, "CPU", "CPUs"),
                    n.cpu_holders,
                    plural(n.cpu_holders, "job", "jobs")
                )
                .expect("writing to a string");
            }
            (crate::Side::Tla, _) => {
                let held = n.total_tla.saturating_sub(n.free_tla);
                write!(
                    text,
                    "; needs {} TLA {}; {} free of {} TLA; {} TLA {} held by {} {}",
                    n.needs_cpus,
                    plural(n.needs_cpus as usize, "CPU", "CPUs"),
                    n.free_tla,
                    n.total_tla,
                    held,
                    plural(held, "CPU", "CPUs"),
                    n.cpu_holders,
                    plural(n.cpu_holders, "job", "jobs")
                )
                .expect("writing to a string");
            }
        }
    }
    if n.waits_for_memory {
        match &n.counted_memory {
            Some(counted) if counted.declared_mib == n.needs_memory_mib => write!(
                text,
                "; needs {} GiB declared plus {} GiB overrun margin",
                gib(n.needs_memory_mib),
                gib(counted.margin_mib)
            ),
            Some(counted) => write!(
                text,
                "; needs {} GiB measured ({} declared) plus {} GiB overrun margin",
                gib(n.needs_memory_mib),
                gib(counted.declared_mib),
                gib(counted.margin_mib)
            ),
            None => write!(text, "; needs {} GiB", gib(n.needs_memory_mib)),
        }
        .expect("writing to a string");
        write!(
            text,
            "; {} GiB free of {} GiB; memory held by {} {}",
            gib(n.free_memory_mib),
            gib(n.total_memory_mib),
            n.memory_holders,
            plural(n.memory_holders, "job", "jobs")
        )
        .expect("writing to a string");
    }
    if let Some(end) = &n.first_end {
        let cap = Duration::from_secs(end.cap_secs);
        let elapsed = Duration::from_secs(end.elapsed_secs);
        write!(
            text,
            "; the first ends in about {} (cap {}, ran {})",
            duration(cap.saturating_sub(elapsed)),
            duration(cap),
            duration(elapsed)
        )
        .expect("writing to a string");
    }
    if let Some(estimate) = &n.estimate {
        write!(text, "; {}", crate::render_start_estimate(&estimate.result))
            .expect("writing to a string");
    }
    text
}

/// What a pool job counted by history needs, measured or declared, and what the pool has left. Its
/// own figure rounds up and the pool's down, so a shown fit is a real one.
fn counted_need(text: &mut String, n: &WaitingNumbers, counted: &WaitingCountedCpus) {
    let needs = tenths(counted.needs_milli_cpus, true);
    let declared = u64::from(n.needs_cpus) * 1000;
    if counted.needs_milli_cpus == declared {
        write!(
            text,
            "; needs {} {} declared",
            n.needs_cpus,
            plural(n.needs_cpus as usize, "CPU", "CPUs")
        )
    } else {
        write!(
            text,
            "; needs {} {} measured ({} declared)",
            needs,
            plural(if needs == "1.0" { 1 } else { 2 }, "CPU", "CPUs"),
            n.needs_cpus
        )
    }
    .expect("writing to a string");
    write!(
        text,
        "; {} free of {} in pool",
        tenths(counted.free_milli_cpus, false),
        counted.pool_cpus
    )
    .expect("writing to a string");
}

/// The lent TLA CPUs and the CPUs counted for the pool's running jobs.
fn counted_holders(text: &mut String, n: &WaitingNumbers, counted: &WaitingCountedCpus) {
    write!(text, "; {} of {} TLA CPUs lent", n.lent_tla, n.lending_cap)
        .expect("writing to a string");
    if n.lent_holders > 0 {
        write!(
            text,
            " by {} {}",
            n.lent_holders,
            plural(n.lent_holders, "job", "jobs")
        )
        .expect("writing to a string");
    }
    write!(
        text,
        "; {} counted CPUs held by {} {}",
        tenths(counted.held_milli_cpus, true),
        n.cpu_holders,
        plural(n.cpu_holders, "job", "jobs")
    )
    .expect("writing to a string");
}

/// Thousandths of a CPU in tenths, rounded up or down.
pub(crate) fn tenths(milli: u64, up: bool) -> String {
    let tenths = if up { milli.div_ceil(100) } else { milli / 100 };
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 {
        one
    } else {
        many
    }
}

pub(crate) fn gib(mib: u64) -> String {
    let tenths = (u128::from(mib) * 10 + 512) / 1024;
    format!("{}.{}", tenths / 10, tenths % 10)
}

fn queue_hold_prefix(time: UnixMillis) -> String {
    let seconds = time.as_millis() / 1000 % 86_400;
    format!(
        "queue held since {:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(crate) fn duration(span: Duration) -> String {
    let seconds = span.as_secs();
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    let mut text = String::new();
    if hours > 0 {
        write!(text, "{hours}h").expect("writing to a string");
    }
    if minutes > 0 {
        write!(text, "{minutes}m").expect("writing to a string");
    }
    if seconds > 0 || text.is_empty() {
        write!(text, "{seconds}s").expect("writing to a string");
    }
    text
}
