//! The lent pool at run time: a reclaim moves its borrowers off the TLA ids a waiting model job
//! needs, and growth moves them onto the ids that came back. A borrower is never stopped.
use crate::{Coordinator, Store};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use wrq_core::{Admission, CpuId, JobId, Ledger, ReclaimPlan};

const RECLAIM_DEADLINE: Duration = Duration::from_secs(60);

/// One clock per continuously selected host and model. This is diagnostic state, not a fence.
#[derive(Default)]
pub(crate) struct Deadlines(BTreeMap<(String, JobId), Wait>);

struct Wait {
    since: Instant,
    selected: bool,
    escalated: bool,
}

impl Deadlines {
    pub(crate) fn finish_round(&mut self) {
        self.0.retain(|_, wait| std::mem::take(&mut wait.selected));
    }

    pub(crate) fn waiting(
        &mut self,
        host: &str,
        ledger: &mut Ledger,
        plan: &ReclaimPlan,
        times: (Instant, Instant),
        result: Result<(), String>,
    ) {
        let (started, now) = times;
        let wait = self
            .0
            .entry((host.into(), plan.job.clone()))
            .or_insert(Wait {
                since: started,
                selected: false,
                escalated: false,
            });
        wait.selected = true;
        let context = format!(
            "reclaim on host {host} for TLA CPUs {}",
            cpuset(&plan.model_cpus)
        );
        let detail = match &result {
            Ok(()) => "waiting for runner confirmation",
            Err(reason) => reason,
        };
        let expired = now.saturating_duration_since(wait.since) >= RECLAIM_DEADLINE;
        let note = if expired {
            let borrowers = plan
                .borrowers
                .iter()
                .map(JobId::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let seconds = RECLAIM_DEADLINE.as_secs();
            format!("{context}: reclaim deadline exceeded ({seconds} s); CPUs remain reserved; check borrower(s) {borrowers} on the runner: {detail}")
        } else {
            format!("{context}: {detail}")
        };
        if expired && !std::mem::replace(&mut wait.escalated, true) {
            eprintln!("reclaim job={}: {note}", plan.job);
        }
        if result.is_err() {
            if !expired {
                eprintln!("reclaim job={}: {note}", plan.job);
            }
            ledger.note_reclaim(&plan.job, Some(note));
        } else {
            ledger.note_reclaim_wait(&plan.job, note);
        }
    }
}

/// Moves the containers of one job's attempt to a cpuset such as `"4,5,6"`.
pub(crate) type Mover<'a> = &'a mut dyn FnMut(&crate::Job, &str) -> Result<()>;

/// Move `job`'s containers to `cpuset` through the local runner.
pub(crate) fn move_job(
    runner: &wrq_runner::Runner,
    job: &crate::Job,
    cpuset: &str,
    lent: bool,
) -> Result<()> {
    let id = job.attempt_id();
    runner.move_sample_pool(&id, lent, || {
        if job.is_ci() {
            runner.set_ci_cpuset(&id, cpuset)
        } else {
            runner.set_cpuset(&id, cpuset)
        }
    })?;
    Ok(())
}

pub(crate) fn cpuset(ids: &[CpuId]) -> String {
    ids.iter()
        .map(CpuId::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Persist the launch CPUs before the runner can create a lent borrower.
pub(crate) fn record_lent_start<S: Store>(coordinator: &mut Coordinator<S>, admission: &Admission) {
    if let Some(job) = coordinator.state.jobs.get_mut(&admission.id.to_string()) {
        record_launch_cpus(job, admission);
    }
}

pub(crate) fn record_launch_cpus(job: &mut crate::Job, admission: &Admission) {
    if let Some(share) = admission.tests_pool.as_ref().filter(|share| share.lent) {
        job.direct_lent_launch_cpus = Some(share.ids.clone());
    }
}

/// Reconstruct a legacy staged start in reclaim tests.
#[cfg(test)]
pub(crate) fn stage_start<S: Store>(coordinator: &mut Coordinator<S>, admission: &mut Admission) {
    coordinator
        .state
        .ledger
        .note_borrower_may_be_on_tests(&admission.id);
    let Some(share) = admission.tests_pool.as_mut().filter(|share| share.lent) else {
        return;
    };
    let key = admission.id.to_string();
    let job = coordinator
        .state
        .jobs
        .get_mut(&key)
        .expect("lent job exists");
    let pool = coordinator
        .state
        .ledger
        .config()
        .tests_pool()
        .expect("lent pool requires tests pool");
    job.lent_growth_pending = Some(share.ids.clone());
    share.ids.clone_from(&pool.cpus);
    share.lent = false; // The launch copy names the actual cpuset, unlike the ledger reservation.
    job.lent_launch_cpus = Some(share.ids.clone());
    coordinator.lent_starts.insert(key);
}

/// Move every borrower's containers to `ids`, trying all of them.
fn move_all<S: Store>(
    coordinator: &mut Coordinator<S>,
    borrowers: &[wrq_core::JobId],
    ids: &[CpuId],
    mover: Mover,
    reclaim: bool,
    changed: &mut bool,
) -> std::result::Result<(), String> {
    let set = cpuset(ids);
    let mut failures = Vec::new();
    for id in borrowers {
        let key = id.to_string();
        match coordinator.state.jobs.get(&key) {
            Some(job) if reclaim && can_skip_move(coordinator, job, ids) => {}
            Some(job) if job.attempt.is_some() => {
                if reclaim {
                    // Even an error can leave some containers on tests CPUs.
                    coordinator.lent_moves.insert(
                        key.clone(),
                        (ids.to_vec(), Some("reclaim attempted".into())),
                    );
                    *changed |= coordinator.state.ledger.note_borrower_may_be_on_tests(id);
                }
                // Clearing a startup invalidation also changes the published placement,
                // even if revalidation confirms the same IDs as the last recorded move.
                *changed |= job
                    .pool_placement_stale
                    .swap(true, std::sync::atomic::Ordering::SeqCst);
                let result = mover(job, &set);
                let job = coordinator
                    .state
                    .jobs
                    .get_mut(&key)
                    .expect("moved job exists");
                job.pool_placement_stale = Default::default();
                let was_unknown = job.lent_placement_unknown;
                job.lent_placement_unknown = result.is_err();
                *changed |= was_unknown != job.lent_placement_unknown;
                if let Err(error) = result {
                    failures.push(format!("{id}: {error}"));
                } else if reclaim {
                    if was_unknown || job.lent_move.as_ref().is_none_or(|m| m.cpu_ids != ids) {
                        job.lent_move = Some(crate::model::LentMove {
                            at_ms: crate::service::now(),
                            cpu_ids: ids.to_vec(),
                        });
                        *changed = true;
                    }
                    *changed |= job.lent_growth_pending.take().is_some();
                }
            }
            _ if coordinator.state.ledger.starts_on_lent_cpus(id) => {
                failures.push(format!("{id}: still starting on lent CPUs"));
            }
            _ => failures.push(format!("{id}: no confirmed start on the tests pool")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// A refused growth may have moved some containers, so even a failed attempt rules out skipping.
fn can_skip_move<S: Store>(
    coordinator: &Coordinator<S>,
    job: &crate::Job,
    target: &[CpuId],
) -> bool {
    coordinator.lent_starts.contains(&job.id)
        && !coordinator.lent_moves.contains_key(&job.id)
        && job
            .lent_launch_cpus
            .as_ref()
            .is_some_and(|ids| ids.iter().all(|id| target.contains(id)))
}

/// Record the pool allocation a borrower now holds.
fn record_pool<S: Store>(
    coordinator: &mut Coordinator<S>,
    borrowers: &[wrq_core::JobId],
    size: usize,
    lent: bool,
) {
    for id in borrowers {
        if let Some(admitted) = coordinator
            .state
            .jobs
            .get_mut(&id.to_string())
            .and_then(|job| job.admitted.as_mut())
        {
            admitted.pool_size = u32::try_from(size).ok();
            admitted.pool_lent = lent;
        }
    }
}

fn record_move<S: Store>(coordinator: &mut Coordinator<S>, id: &str, ids: &[CpuId], now: u64) {
    coordinator
        .state
        .jobs
        .get_mut(id)
        .expect("moved job exists")
        .lent_move = Some(crate::model::LentMove {
        at_ms: now,
        cpu_ids: ids.to_vec(),
    });
}

/// Reclaim for the first waiting TLA or Quint job that only the lent pool holds back, and admit it.
/// The job starts only after every borrower has moved off its ids; if one could not be moved, the
/// job waits with the reason shown and the next tick tries again.
pub(crate) fn reclaim_with_changes<S: Store>(
    coordinator: &mut Coordinator<S>,
    mover: Mover,
) -> (Option<Admission>, bool) {
    reclaim_timed(coordinator, mover, Instant::now)
}

pub(crate) fn reclaim_timed<S: Store>(
    coordinator: &mut Coordinator<S>,
    mover: Mover,
    clock: impl Fn() -> Instant,
) -> (Option<Admission>, bool) {
    coordinator.state.ledger.clear_reclaim_notes();
    let result = reclaim_round(coordinator, mover, clock);
    coordinator.reclaim_deadlines.finish_round();
    result
}

fn reclaim_round<S: Store>(
    coordinator: &mut Coordinator<S>,
    mover: Mover,
    clock: impl Fn() -> Instant,
) -> (Option<Admission>, bool) {
    let Some(plan) = coordinator.state.ledger.select_reclaim() else {
        return (None, false);
    };
    let started = clock();
    let mut changed = false;
    if let Err(reason) = move_all(
        coordinator,
        &plan.borrowers,
        &plan.general_cpus,
        mover,
        true,
        &mut changed,
    ) {
        let ledger = &mut coordinator.state.ledger;
        let host = coordinator.local_host.as_deref().unwrap_or("local");
        coordinator
            .reclaim_deadlines
            .waiting(host, ledger, &plan, (started, clock()), Err(reason));
        coordinator.unsaved = true;
        return (None, changed);
    }
    coordinator.state.ledger.note_reclaim(&plan.job, None);
    if !coordinator
        .state
        .ledger
        .apply_reclaim_at(&plan, crate::service::now())
    {
        return (None, changed);
    }
    coordinator
        .state
        .ledger
        .record_overbooking(crate::service::now());
    for id in &plan.borrowers {
        let job = coordinator
            .state
            .jobs
            .get_mut(&id.to_string())
            .expect("reclaimed job exists");
        job.lent_growth_pending = None;
        job.direct_lent_launch_cpus = None;
    }
    record_pool(coordinator, &plan.borrowers, plan.general_cpus.len(), false);
    (
        coordinator
            .state
            .ledger
            .admit_matching(|id| id == &plan.job),
        true,
    )
}

#[cfg(test)]
pub(crate) fn reclaim<S: Store>(
    coordinator: &mut Coordinator<S>,
    mover: Mover,
) -> Option<Admission> {
    reclaim_with_changes(coordinator, mover).0
}

/// Grow each lent borrower onto eligible idle TLA ids, durably before any container moves.
/// `true` when the ledger changed.
///
/// The wider cpuset is recorded and saved first: a move that fails part way, or a crash after one,
/// may have left a container on the new ids, and a ledger that says narrower would let a model job
/// take them without a reclaim. The moves follow, and a borrower that could not be moved (still
/// starting, a refused update) is tried again on every later tick.
pub(crate) fn grow<S: Store>(
    coordinator: &mut Coordinator<S>,
    now: u64,
    mover: Mover,
) -> Result<bool> {
    let widened = widen(&mut coordinator.state.ledger, &mut coordinator.state.jobs);
    if widened {
        coordinator.save_when_due(true, now)?;
    }
    let moved = settle(coordinator, mover);
    if moved {
        coordinator.save_when_due(true, now)?;
    }
    Ok(widened)
}

/// Record each borrower's eligible growth and queue the matching cpuset move.
pub(crate) fn widen(ledger: &mut wrq_core::Ledger, jobs: &mut crate::jobs::Jobs) -> bool {
    let changed =
        ledger.grow_lent_pool(|id| jobs.get(&id.to_string()).map(|job| job.name.as_str()));
    let widened = !changed.is_empty();
    for (id, ids) in changed {
        let Some(job) = jobs.get_mut(&id.to_string()) else {
            continue;
        };
        if let Some(admitted) = &mut job.admitted {
            admitted.pool_size = u32::try_from(ids.len()).ok();
        }
        job.lent_growth_pending = Some(ids);
    }
    widened
}

/// Move the containers of each started lent borrower to the cpuset the ledger records for it,
/// unless they were moved to it already.
fn settle<S: Store>(coordinator: &mut Coordinator<S>, mover: Mover) -> bool {
    let mut changed = false;
    let lent: Vec<(wrq_core::JobId, Vec<CpuId>)> = coordinator
        .state
        .ledger
        .running()
        .iter()
        .filter_map(|admission| {
            let share = admission.tests_pool.as_ref().filter(|share| share.lent)?;
            Some((admission.id.clone(), share.ids.clone()))
        })
        .collect();
    coordinator
        .lent_moves
        .retain(|id, _| lent.iter().any(|(lent, _)| &lent.to_string() == id));
    coordinator.lent_starts.retain(|id| {
        coordinator
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase != wrq_runner::Phase::Ended)
    });
    for (id, ids) in lent {
        let key = id.to_string();
        let up_to_date = matches!(coordinator.lent_moves.get(&key), Some((to, None)) if to == &ids);
        let Some(job) = coordinator.state.jobs.get(&key) else {
            continue;
        };
        if job.attempt.is_none() || up_to_date {
            continue;
        }
        let was_unknown = job.lent_placement_unknown;
        let failure = if coordinator.state.ledger.starts_on_lent_cpus(&id)
            && job.lent_growth_pending.is_none()
        {
            None // The observed start already used these ids.
        } else {
            move_all(
                coordinator,
                std::slice::from_ref(&id),
                &ids,
                mover,
                false,
                &mut changed,
            )
            .err()
        };
        if failure.is_none() {
            changed |= coordinator
                .state
                .ledger
                .confirm_pool_start(&id, crate::service::now());
            coordinator.lent_starts.remove(&key);
            let job = coordinator
                .state
                .jobs
                .get_mut(&key)
                .expect("lent job exists");
            changed |= job.lent_launch_cpus.take().is_some();
        }
        let previous = coordinator
            .lent_moves
            .get(&key)
            .and_then(|(_, text)| text.clone());
        if failure.is_some() && failure != previous {
            eprintln!(
                "lent pool growth of {key} not complete, retried: {}",
                failure.as_deref().unwrap_or_default()
            );
        }
        let job = &coordinator.state.jobs[&key];
        let moved_back = job.lent_move.as_ref().is_some_and(|m| m.cpu_ids != ids);
        if failure.is_none()
            && (job.lent_growth_pending.as_ref() == Some(&ids) || moved_back || was_unknown)
        {
            record_move(coordinator, &key, &ids, crate::service::now());
            coordinator
                .state
                .jobs
                .get_mut(&key)
                .expect("moved job exists")
                .lent_growth_pending = None;
            changed = true;
        }
        coordinator.lent_moves.insert(key, (ids, failure));
    }
    changed
}
