//! What the service does when it is told to stop: finish its in-flight calls within a time budget,
//! record on every job still running that the runner stopped, and save the ledger. The jobs'
//! containers are siblings and keep running; the next start adopts them, or, if a host stop took
//! them, ends the job `interrupted by a runner stop`. Nothing here waits past the budget, so the
//! process exits inside the stop timeout.
use crate::{Coordinator, Store};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wrq_runner::{Attempt, Phase};

/// A per-attempt call of the service, keyed by job id.
pub(crate) type Calls = BTreeMap<String, JoinHandle<Result<Attempt>>>;

/// Settle the in-flight `calls` that finish before `budget` ends with `settle`, call `mark` with the
/// attempt id of every other running job, and save the ledger. A call still running at the end of
/// the budget is left alone: the next start settles that job from the attempt's files and Docker.
/// A job `mark` cannot reach is left as it is; the next start reads it from Docker as after a kill.
pub(crate) fn drain<S: Store>(
    coordinator: &mut Coordinator<S>,
    calls: Calls,
    budget: Duration,
    mark: impl Fn(&str) -> Result<()>,
    mut settle: impl FnMut(&mut Coordinator<S>, &str, Result<Attempt>) -> Result<()>,
) -> Result<()> {
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline && calls.values().any(|call| !call.is_finished()) {
        thread::sleep(Duration::from_millis(50));
    }
    let mut open = Vec::new();
    for (id, call) in calls {
        if call.is_finished() {
            settle(coordinator, &id, crate::service::join(call))?;
        } else {
            open.push(id);
        }
    }
    for job in coordinator.state.jobs.values() {
        if matches!(job.phase, Phase::Queued | Phase::Ended | Phase::Paused)
            || open.contains(&job.id)
        {
            continue;
        }
        if let Err(error) = mark(&job.attempt_id()) {
            eprintln!("wrq: cannot record the stop on {}: {error}", job.id);
        }
    }
    if coordinator.unsaved {
        coordinator.store.save_as(&coordinator.state, "drain")?;
        coordinator.unsaved = false;
        coordinator.urgent_unsaved = false;
    }
    Ok(())
}
