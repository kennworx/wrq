//! Reconcile overload decisions through the ordinary per-attempt runner controls.
use crate::admission_cpu::{measured_cpu, recent_samples};
use crate::forge_adapter::{Forgejo, LegacyCi};
use crate::jobs::Jobs;
use crate::sample_store::{SampleStore, SqliteSampleStore};
use crate::{Coordinator, Store};
use std::collections::BTreeMap;
use wrq_core::{Admission, JobId, Ledger, OverloadAction, OverloadJob};
use wrq_runner::Phase;

struct FreezeCaps<'a> {
    legacy_ci: &'a LegacyCi,
    // Capture only the cap values so the placement ledgers can be updated independently.
    forges: BTreeMap<String, u32>,
}

pub(crate) fn refresh<S: Store>(coordinator: &mut Coordinator<S>, now: u64) -> bool {
    let state = &mut coordinator.state;
    let store = coordinator.samples.as_ref().and_then(|s| s.lock().ok());
    let caps = FreezeCaps {
        legacy_ci: &state.legacy_ci,
        forges: Forgejo::host_config(state)
            .into_iter()
            .flat_map(|(config, _)| config.forgejo_forges())
            .map(|(name, config)| (name.to_owned(), config.freeze_cap_secs.get()))
            .collect(),
    };
    if let Some(pool) = &mut state.pool {
        let mut changed = false;
        for host in pool.hosts.values_mut().filter(|h| h.available) {
            changed |= update(
                &mut host.ledger,
                &mut state.jobs,
                &caps,
                store.as_deref(),
                now,
                true,
            );
        }
        changed
    } else {
        update(
            &mut state.ledger,
            &mut state.jobs,
            &caps,
            store.as_deref(),
            now,
            false,
        )
    }
}

fn update(
    ledger: &mut Ledger,
    jobs: &mut Jobs,
    caps: &FreezeCaps<'_>,
    store: Option<&SqliteSampleStore>,
    now: u64,
    remote: bool,
) -> bool {
    ledger.note_no_freeze_ready(false);
    let last = ledger.overload_frozen().last().map(|a| a.id.clone());
    if last
        .as_ref()
        .is_some_and(|id| ledger.load_frozen_pct(id).is_some())
    {
        return reconcile_load(ledger, jobs, caps, now, remote);
    }
    let mut changed = false;
    if let Some(id) = last {
        let Some(job) = jobs.get(&id.to_string()).filter(|job| {
            job.phase == Phase::Running
                && job.attempt.as_ref().is_some_and(|a| a.frozen == job.frozen)
        }) else {
            return false;
        };
        changed = ledger.confirm_overload(&id, job.frozen);
        if changed {
            ledger.record_overbooking(now);
        }
    }
    if ledger.overload_frozen().next().is_none()
        && update_load(ledger, jobs, caps, now, None, remote)
    {
        return true;
    }
    let Some(action) = decision(ledger, jobs, store, now) else {
        return changed;
    };
    let (id, freeze) = match action {
        OverloadAction::Freeze(id) => {
            ledger.freeze_overload(&id);
            ledger.record_overbooking(now);
            (id, true)
        }
        OverloadAction::Unfreeze(id) => (id, false),
        OverloadAction::NoCandidate => {
            let marked = ledger.running().iter().any(|a| {
                a.tests_pool.as_ref().is_some_and(|share| !share.lent)
                    && jobs
                        .get(&a.id.to_string())
                        .is_some_and(overload_freeze_ready)
            });
            ledger.note_no_freeze_ready(!marked);
            return changed;
        }
    };
    if let Some(job) = jobs.get_mut(&id.to_string()) {
        job.frozen = freeze;
    }
    true
}

fn ci_freeze_expired(
    job: &crate::Job,
    ledger: &Ledger,
    caps: &FreezeCaps<'_>,
    now: u64,
    remote: bool,
) -> bool {
    job.is_ci()
        && job.attempt.as_ref().is_some_and(|a| {
            a.overload_freeze.as_ref().is_some_and(|clock| {
                let elapsed = if remote {
                    clock.observed_elapsed_ms.unwrap_or(clock.total_ms)
                } else {
                    clock.elapsed_ms(now)
                };
                let name = caps.legacy_ci.job_forge_name(job, ledger.config());
                let cap = if Forgejo::uses_registration_secret(job) {
                    name.and_then(|name| caps.forges.get(name).copied())
                } else {
                    None
                }
                .unwrap_or_else(|| ledger.config().ci_freeze_cap_secs_for(name));
                elapsed >= u64::from(cap) * 1000
            })
        })
}

fn reconcile_load(
    ledger: &mut Ledger,
    jobs: &mut Jobs,
    caps: &FreezeCaps<'_>,
    now: u64,
    remote: bool,
) -> bool {
    let ids: Vec<_> = ledger.overload_frozen().map(|a| a.id.clone()).collect();
    let mut changed = false;
    let mut pending = false;
    let disabled = !ledger.config().admit_by_load.enabled;
    for id in ids.iter().rev() {
        let Some(job) = jobs.get_mut(&id.to_string()) else {
            pending = true;
            continue;
        };
        if disabled {
            changed |= ledger.withdraw_load_freeze(id);
        }
        let withdrawing = ledger.withdrawing_load_freeze(id);
        if job.phase == Phase::Running
            && !job.ci_freeze_cap_reached
            && ci_freeze_expired(job, ledger, caps, now, remote)
        {
            job.ci_freeze_cap_reached = true;
            changed = true;
        }
        if job.phase == Phase::Running && job.frozen && (withdrawing || job.ci_freeze_cap_reached) {
            job.frozen = false;
            ledger.note_load_thaw_requested(id);
            changed = true;
        }
        if withdrawing
            || job.phase != Phase::Running
            || job.attempt.as_ref().is_none_or(|a| a.frozen != job.frozen)
        {
            pending = true;
        } else if ledger.confirm_overload(id, job.frozen) {
            ledger.record_overbooking(now);
            mark_confirmation(ledger, remote);
            changed = true;
        }
    }
    let top = ledger.overload_frozen().last().map(|a| a.id.clone());
    (!pending && update_load(ledger, jobs, caps, now, top, remote)) || changed
}

pub(crate) fn withdraw_on_startup(ledger: &Ledger, id: &JobId) -> bool {
    ledger.withdrawing_load_freeze(id)
        || (!ledger.config().admit_by_load.enabled && ledger.load_frozen_pct(id).is_some())
}

fn mark_confirmation(ledger: &mut Ledger, remote: bool) {
    if remote {
        ledger.mark_remote_load_transition();
    } else {
        ledger.mark_load_transition();
    }
}

pub(crate) fn step(ledger: &Ledger, job: &crate::Job) -> crate::controls::Step {
    if job.phase == Phase::Running && ledger.withdrawing_load_freeze(&JobId::new(&job.id)) {
        crate::controls::Step::Freeze(false)
    } else {
        job.next_step()
    }
}

pub(crate) fn acknowledge_withdrawal<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    result: &anyhow::Result<wrq_runner::Attempt>,
) {
    let Ok(attempt) = result else { return };
    if !attempt.unfreeze_ack {
        return;
    }
    let remote = coordinator.state.pool.is_some();
    let ledger = match &mut coordinator.state.pool {
        Some(pool) => {
            &mut pool
                .hosts
                .get_mut(&attempt.host)
                .expect("observed host")
                .ledger
        }
        None => &mut coordinator.state.ledger,
    };
    let id = JobId::new(id);
    if ledger.withdrawing_load_freeze(&id) && ledger.confirm_overload(&id, false) {
        mark_confirmation(ledger, remote);
        ledger.record_overbooking(crate::service::now());
        coordinator.unsaved = true;
    }
}

fn update_load(
    ledger: &mut Ledger,
    jobs: &mut Jobs,
    caps: &FreezeCaps<'_>,
    now: u64,
    top: Option<JobId>,
    remote: bool,
) -> bool {
    let Some(load) = ledger.load_freeze_sample(now) else {
        return false;
    };
    let settings = &ledger.config().admit_by_load;
    // The fresh ten-second average is the recovery window. Admission's burst
    // forecasts must not keep a paused job out of an already recovered pool.
    if let Some(id) = top.filter(|_| load.avg10 <= f64::from(settings.resume_pressure_pct)) {
        return jobs.get_mut(&id.to_string()).is_some_and(|job| {
            job.frozen = false;
            ledger.note_load_thaw_requested(&id);
            true
        });
    }
    if load.avg10 < f64::from(settings.hold_pressure_pct) {
        return false;
    }
    let Some(id) = ledger
        .load_freeze_candidate(|id| {
            jobs.get(&id.to_string()).is_some_and(|job| {
                job.phase == Phase::Running
                    && job.attempt.is_some()
                    && (!remote || observed_runner(job).is_some())
                    && job.freeze_ready()
                    && !job.ci_freeze_cap_reached
                    && !ci_freeze_expired(job, ledger, caps, now, remote)
            })
        })
        .cloned()
    else {
        let any = ledger
            .load_freeze_candidate(|id| jobs.contains_key(&id.to_string()))
            .is_some();
        let marked = ledger
            .load_freeze_candidate(|id| {
                jobs.get(&id.to_string())
                    .is_some_and(crate::Job::freeze_ready)
            })
            .is_some();
        ledger.note_no_freeze_ready(any && !marked);
        return false;
    };
    let runner = jobs
        .get(&id.to_string())
        .and_then(observed_runner)
        .map(str::to_owned);
    ledger.freeze_by_load(&id, load.avg10, runner, now);
    ledger.record_overbooking(now);
    if let Some(job) = jobs.get_mut(&id.to_string()) {
        job.frozen = true;
    }
    true
}

fn observed_runner(job: &crate::Job) -> Option<&str> {
    job.attempt.as_ref()?.runner_instance.as_deref()
}

fn overload_freeze_ready(job: &crate::Job) -> bool {
    // Only load freeze enforces the cumulative Forgejo pause limit.
    !job.is_ci() && job.freeze_ready()
}

fn decision(
    ledger: &Ledger,
    jobs: &Jobs,
    store: Option<&SqliteSampleStore>,
    now: u64,
) -> Option<OverloadAction> {
    let config = ledger.config();
    if !config.freeze_on_overload {
        return ledger
            .overload_frozen()
            .last()
            .map(|a| OverloadAction::Unfreeze(a.id.clone()));
    }
    let store = store?;
    let capacity = config.tests_pool()?.cpus.len() as u64 * 1000;
    let settings = &config.admit_by_history;
    let member = |a: &Admission| -> Option<OverloadJob> {
        let share = a.tests_pool.as_ref().filter(|s| !s.lent)?;
        let job = jobs.get(&a.id.to_string())?;
        let demand = job
            .figures_key()
            .and_then(|key| store.last_figures(&key, settings.cpu_history_attempts).ok())
            .map_or(u64::from(share.cpus) * 1000, |figures| {
                measured_cpu(
                    &figures,
                    settings.cpu_percentile,
                    share.cpus,
                    settings.cpu_min_attempts,
                )
            });
        Some(OverloadJob {
            id: a.id.clone(),
            measured_millis: demand,
            priority: job
                .priority
                .unwrap_or_else(|| wrq_core::JobKind::Container.default_priority()),
            started_ms: job.attempt.as_ref().map_or(0, |a| a.started_ms),
            never_freeze: !overload_freeze_ready(job)
                || job.phase != Phase::Running
                || job.attempt.is_none(),
        })
    };
    let running: Vec<_> = ledger.running().iter().filter_map(member).collect();
    let secs = config.overload_freeze.window_secs;
    let live = running
        .iter()
        .map(|job| mean_millis(store, &job.id.to_string(), now, secs))
        .sum();
    let frozen: Vec<_> = ledger.overload_frozen().filter_map(member).collect();
    wrq_core::overload_action(&config.overload_freeze, capacity, live, &running, &frozen)
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "intervals and CPU use are small and nonnegative"
)]
fn mean_millis(store: &SqliteSampleStore, id: &str, now: u64, secs: u32) -> u64 {
    let Some((samples, from)) = recent_samples(store, id, now, secs) else {
        return 0;
    };
    let integral: f64 = samples
        .iter()
        .map(|sample| {
            let inside = u64::try_from(sample.ts_ms.saturating_sub(from)).unwrap_or(0);
            sample.cpu_usage * inside.min(sample.interval_ms.unwrap_or(5000)) as f64
        })
        .sum();
    (integral / f64::from(secs)).round() as u64
}
