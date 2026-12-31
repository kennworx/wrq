//! Pure overload freeze policy for one tests pool.
use crate::{JobId, OverloadThresholds, UnixMillis};
use std::cmp::Reverse;

/// A tests pool member as seen by overload control.
pub struct OverloadJob {
    /// Identity of the job.
    pub id: JobId,
    /// Lower values freeze first.
    pub priority: i32,
    /// Start time in Unix milliseconds; newest first within a priority.
    pub started_ms: u64,
    /// Measured demand in thousandths of a CPU.
    pub measured_millis: u64,
    /// Whether this job is not opted in or cannot currently be frozen.
    pub never_freeze: bool,
}

impl OverloadJob {
    fn started_at(&self) -> UnixMillis {
        UnixMillis::from_millis(self.started_ms)
    }
}

/// The next single change to make to the pool.
#[derive(Debug, PartialEq, Eq)]
pub enum OverloadAction {
    /// Freeze this running job.
    Freeze(JobId),
    /// Unfreeze this frozen job.
    Unfreeze(JobId),
    /// The pool needs a freeze but no running member is eligible.
    NoCandidate,
}

/// Choose one action for an enabled pool. Capacity and window-mean live use are in
/// thousandths of a CPU. `running` excludes frozen jobs; `frozen` is in freeze order.
pub fn overload_action(
    limits: &OverloadThresholds,
    capacity: u64,
    live_mean: u64,
    running: &[OverloadJob],
    frozen: &[OverloadJob],
) -> Option<OverloadAction> {
    if capacity == 0 {
        return None;
    }
    let demand: u128 = running
        .iter()
        .map(|job| u128::from(job.measured_millis))
        .sum();
    let threshold = |percent| u128::from(capacity) * u128::from(percent);
    if u128::from(live_mean) * 100 >= threshold(limits.live_percent)
        && demand * 100 > threshold(limits.freeze_percent)
    {
        if running.iter().all(|job| job.never_freeze) {
            return Some(OverloadAction::NoCandidate);
        }
        return running
            .iter()
            .filter(|job| {
                !job.never_freeze
                    && u128::from(job.measured_millis) * 100 <= threshold(limits.unfreeze_percent)
            })
            .min_by_key(|job| (job.priority, Reverse(job.started_at()), &job.id))
            .map(|job| OverloadAction::Freeze(job.id.clone()));
    }
    frozen
        .last()
        .filter(|job| {
            running.is_empty()
                || (u128::from(live_mean) * 100 < threshold(limits.live_percent)
                    && (demand + u128::from(job.measured_millis)) * 100
                        <= threshold(limits.unfreeze_percent))
        })
        .map(|job| OverloadAction::Unfreeze(job.id.clone()))
}
