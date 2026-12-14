//! CPU figures used for admission by history.
use crate::run_figures::RunFigures;
use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
use crate::{Coordinator, Store};
use std::collections::BTreeMap;
use wrq_core::{CpuPercentile, RAMP_QUIET_SECS};

const LOAD_SAMPLE_MAX_AGE_SECS: u32 = 15;

/// The median of the selected figure from eligible attempts, in thousandths of a CPU.
pub(crate) fn measured_cpu(
    figures: &[RunFigures],
    percentile: CpuPercentile,
    declared: u32,
    minimum: u32,
) -> u64 {
    attempt_cpu_percentile(figures, percentile, declared, minimum, 50)
}

fn attempt_cpu_percentile(
    figures: &[RunFigures],
    percentile: CpuPercentile,
    declared: u32,
    minimum: u32,
    across_attempts: usize,
) -> u64 {
    if figures.len() < usize::try_from(minimum).unwrap_or(usize::MAX) {
        return u64::from(declared) * 1000;
    }
    let mut values: Vec<_> = figures
        .iter()
        .map(|figure| match percentile {
            CpuPercentile::Median => figure.cpu_median,
            CpuPercentile::P90 => figure.cpu_p90,
            CpuPercentile::Peak => figure.cpu_peak,
        })
        .collect();
    values.sort_by(f64::total_cmp);
    let demand = crate::stats::percentile(&values, across_attempts).clamp(0.0, f64::from(declared));
    milli_cpus(demand)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "CPU use is nonnegative and bounded by u64"
)]
fn milli_cpus(value: f64) -> u64 {
    (value.max(0.0) * 1000.0).ceil() as u64
}

/// A job's readings of the live window ending at `now` (Unix milliseconds), and where it starts.
/// The readings begin 10 seconds earlier, so each container's last one before the window counts.
pub(crate) fn recent_samples(
    store: &SqliteSampleStore,
    job_id: &str,
    now: u64,
    window_secs: u32,
) -> Option<(Vec<Sample>, i64)> {
    let end = i64::try_from(now).unwrap_or(i64::MAX);
    let from = end.saturating_sub(i64::from(window_secs) * 1000);
    let start = from.saturating_sub(10_000);
    let mut samples = Vec::new();
    for container in store.recent_containers(job_id, start, end).ok()? {
        samples.extend(store.read(&container, start, end).ok()?);
    }
    Some((samples, from))
}

fn profile_observation<S: Store>(
    coordinator: &Coordinator<S>,
    settings: &wrq_core::AdmitByHistory,
    id: &wrq_core::JobId,
    declared: u32,
    now: u64,
    running: bool,
) -> (Option<Vec<Option<u64>>>, u64, u64) {
    coordinator
        .state
        .jobs
        .get(&id.to_string())
        .map_or((None, 0, 0), |job| {
            let elapsed = if running {
                job.attempt
                    .as_ref()
                    .map_or(0, |a| now.saturating_sub(a.started_ms) / 1000)
            } else {
                0
            };
            let Some(store) = coordinator.samples.as_ref().and_then(|s| s.lock().ok()) else {
                return (None, elapsed, 0);
            };
            let key = if running {
                job.figures_key()
            } else {
                job.waiting_figures_key()
            };
            let profile = key
                .filter(|_| !running || job.attempt.is_some())
                .and_then(|key| {
                    store
                        .last_profile(
                            &key,
                            settings.cpu_history_attempts,
                            settings.cpu_min_attempts,
                            settings.cpu_percentile,
                            f64::from(declared),
                        )
                        .ok()
                        .flatten()
                })
                .map(|values| values.into_iter().map(|v| v.map(milli_cpus)).collect());
            let live = if running {
                recent_samples(&*store, &job.id, now, settings.cpu_live_window_secs)
                    .and_then(|(samples, from)| crate::run_figures::live_cpu_peak(&samples, from))
                    .map_or(0, milli_cpus)
                    .min(u64::from(declared) * 1000)
            } else {
                0
            };
            (profile, elapsed, live)
        })
}

fn refresh_profile<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &wrq_core::JobId,
    declared: u32,
    now: u64,
    running: bool,
) {
    let settings = &coordinator.state.ledger.config().admit_by_history;
    if settings.cpu_profile {
        let (profile, elapsed, live) =
            profile_observation(coordinator, settings, id, declared, now, running);
        coordinator
            .state
            .ledger
            .observe_cpu_profile(id, profile, elapsed, live);
    }
}

/// Refresh host ledgers before global pool admission.
pub(crate) fn refresh_pool<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    refresh_pool_counted_cpu(coordinator, now);
    refresh_pool_load_demand(coordinator, now);
    let Some(pool) = coordinator.state.pool.as_ref() else {
        return;
    };
    let mut hosts = Vec::new();
    for (name, host) in &pool.hosts {
        let settings = &host.ledger.config().admit_by_history;
        if !settings.cpu_profile {
            continue;
        }
        let waiting = pool.waiting_requests().filter_map(|r| {
            (r.kind == wrq_core::JobKind::Container).then_some((r.id.clone(), r.cpus?, false))
        });
        let running = host
            .ledger
            .running()
            .iter()
            .filter_map(|a| a.tests_pool.as_ref().map(|s| (a.id.clone(), s.cpus, true)));
        let observations: Vec<_> = waiting
            .chain(running)
            .map(|(id, declared, running)| {
                let (profile, elapsed, live) =
                    profile_observation(coordinator, settings, &id, declared, now, running);
                (id, profile, elapsed, live)
            })
            .collect();
        hosts.push((name.clone(), observations));
    }
    let pool = coordinator
        .state
        .pool
        .as_mut()
        .expect("pool remains present");
    for (name, observations) in hosts {
        let ledger = &mut pool
            .hosts
            .get_mut(&name)
            .expect("host remains present")
            .ledger;
        ledger.clear_cpu_profiles();
        for (id, profile, elapsed, live) in observations {
            ledger.observe_cpu_profile(&id, profile, elapsed, live);
        }
    }
}

fn refresh_pool_counted_cpu<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let Some(pool) = &mut coordinator.state.pool else {
        return;
    };
    let waiting: Vec<_> = pool
        .waiting_requests()
        .filter_map(|r| (r.kind == wrq_core::JobKind::Container).then_some((r.id.clone(), r.cpus?)))
        .collect();
    let store = coordinator.samples.as_ref().and_then(|s| s.lock().ok());
    for host in pool
        .hosts
        .values_mut()
        .filter(|host| host.ledger.config().admit_by_history.cpu)
    {
        let history = host.ledger.config().admit_by_history.clone();
        for (id, declared) in &waiting {
            let counted = coordinator
                .state
                .jobs
                .get(&id.to_string())
                .and_then(|job| {
                    let key = job.waiting_figures_key()?;
                    let store = store.as_deref()?;
                    let figures = store
                        .last_figures(&key, history.cpu_history_attempts)
                        .ok()?;
                    Some(measured_cpu(
                        &figures,
                        history.cpu_percentile,
                        *declared,
                        history.cpu_min_attempts,
                    ))
                })
                .unwrap_or(u64::from(*declared) * 1000);
            host.ledger.observe_counted_cpu(id, counted);
        }
        let running: Vec<_> = host
            .ledger
            .running()
            .iter()
            .chain(host.ledger.frozen())
            .filter_map(|admission| {
                admission
                    .tests_pool
                    .as_ref()
                    .map(|share| (admission.id.clone(), share.cpus))
            })
            .collect();
        for (id, declared) in running {
            let counted = coordinator
                .state
                .jobs
                .get(&id.to_string())
                .and_then(|job| {
                    let store = store.as_deref()?;
                    let measured = if let Some(key) = job.figures_key() {
                        let figures = store
                            .last_figures(&key, history.cpu_history_attempts)
                            .ok()?;
                        measured_cpu(
                            &figures,
                            history.cpu_percentile,
                            declared,
                            history.cpu_min_attempts,
                        )
                    } else {
                        u64::from(declared) * 1000
                    };
                    let (samples, from) =
                        recent_samples(store, &job.id, now, history.cpu_live_window_secs)?;
                    let live =
                        crate::run_figures::live_cpu_peak(&samples, from).map_or(0, milli_cpus);
                    Some(measured.max(live).min(u64::from(declared) * 1000))
                })
                .unwrap_or(u64::from(declared) * 1000);
            host.ledger.observe_counted_cpu(&id, counted);
        }
    }
}

fn refresh_pool_load_demand<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let Some(pool) = &mut coordinator.state.pool else {
        return;
    };
    if !pool
        .hosts
        .values()
        .any(|host| host.ledger.config().admit_by_load.enabled)
    {
        return;
    }
    let waiting: Vec<_> = pool
        .waiting_requests()
        .filter_map(|r| (r.kind == wrq_core::JobKind::Container).then_some((r.id.clone(), r.cpus?)))
        .collect();
    let store = coordinator.samples.as_ref().and_then(|s| s.lock().ok());
    for host in pool
        .hosts
        .values_mut()
        .filter(|host| host.ledger.config().admit_by_load.enabled)
    {
        let ledger = &mut host.ledger;
        let before = (ledger.brake_totals(), ledger.overbooking_totals());
        ledger.update_load_brake(now);
        ledger.record_overbooking(now);
        coordinator.unsaved |= (ledger.brake_totals(), ledger.overbooking_totals()) != before;
        refresh_load_demand_for(
            ledger,
            &coordinator.state.jobs,
            store.as_deref(),
            waiting.iter().cloned(),
            now,
            |_| None, // Remote ramps use the coordinator's start confirmation, not the runner clock.
        );
    }
}

/// Refresh live CPU use and clean ramp history when either pool has room or may thaw.
pub(crate) fn refresh_load_demand<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let ledger = &mut coordinator.state.ledger;
    let waiting: Vec<_> = ledger
        .waiting_ids()
        .into_iter()
        .filter_map(|id| {
            let declared = ledger.waiting_declared_cpus(&id)?;
            Some((id, declared))
        })
        .collect();
    let store = coordinator.samples.as_ref().and_then(|s| s.lock().ok());
    refresh_load_demand_for(
        ledger,
        &coordinator.state.jobs,
        store.as_deref(),
        waiting.into_iter(),
        now,
        |job| job.attempt.as_ref().map(|a| a.started_ms),
    );
}

fn refresh_load_demand_for(
    ledger: &mut wrq_core::Ledger,
    jobs: &crate::jobs::Jobs,
    store: Option<&crate::sample_store::SqliteSampleStore>,
    waiting: impl Iterator<Item = (wrq_core::JobId, u32)>,
    now: u64,
    attempt_start: impl Fn(&crate::Job) -> Option<u64>,
) {
    if !ledger.load_history_enabled() {
        ledger.observe_load_demand(BTreeMap::new());
        return;
    }
    let history = &ledger.config().admit_by_history;
    let max_share = ledger.config().admit_by_load.contention_max_share;
    let mut expected = BTreeMap::new();
    let waiting = waiting.map(|(id, declared)| (id, declared, false));
    let frozen = ledger
        .overload_frozen()
        .filter(|a| ledger.load_frozen_pct(&a.id).is_some());
    let running = ledger.running().iter().chain(frozen).filter_map(|a| {
        let share = a.tests_pool.as_ref()?;
        Some((a.id.clone(), share.cpus, true))
    });
    let mut profiles = Vec::new();
    for (id, declared, running) in waiting.chain(running) {
        let Some(job) = jobs.get(&id.to_string()) else {
            continue;
        };
        let key = if running && job.attempt.is_some() {
            job.figures_key()
        } else {
            job.waiting_figures_key()
        };
        let mut profile = None;
        let mut estimate = u64::from(declared) * 1000;
        let mut burst = estimate;
        if let Some((store, key)) = store.zip(key) {
            if let Ok(figures) =
                store.figures_below_contention(&key, history.cpu_history_attempts, Some(max_share))
            {
                estimate = measured_cpu(
                    &figures,
                    CpuPercentile::Median,
                    declared,
                    history.cpu_min_attempts,
                );
                burst = attempt_cpu_percentile(
                    &figures,
                    CpuPercentile::P90,
                    declared,
                    history.cpu_min_attempts,
                    90,
                );
            }
            profile = store
                .profile_below_contention(
                    &key,
                    history.cpu_history_attempts,
                    history.cpu_min_attempts,
                    history.cpu_percentile,
                    f64::from(declared),
                    Some(max_share),
                )
                .ok()
                .flatten()
                .map(|values| values.into_iter().map(|v| v.map(milli_cpus)).collect());
        }
        let usage = job.attempt.as_ref().filter(|_| running).map(|a| &a.usage);
        let live = usage.and_then(|u| u.running_container_ids.as_deref());
        let (measured, sampled) = attempt_load(store, &job.id, live, now, profile.is_some());
        expected.insert(id.clone(), (estimate, burst));
        let project = job
            .forgejo
            .as_ref()
            .map_or(job.source.project.as_str(), |ci| ci.project.as_str());
        profiles.push((
            id,
            format!("{project}/{}", job.name),
            attempt_start(job),
            profile,
            measured,
            declared,
            sampled,
        ));
    }
    ledger.observe_load_demand(expected);
    for (id, name, started, profile, measured, declared, sampled) in profiles {
        ledger.observe_load_profile(id.clone(), name, started, profile, measured);
        ledger.observe_recent_load_use(&id, declared, sampled);
    }
}

pub(crate) fn attempt_load(
    store: Option<&crate::sample_store::SqliteSampleStore>,
    job_id: &str,
    live: Option<&[String]>,
    now: u64,
    has_profile: bool,
) -> (Option<u64>, Option<(u64, bool)>) {
    let Some(live) = live.filter(|live| !live.is_empty()) else {
        return (None, None);
    };
    let Some(store) = store else {
        return (None, None);
    };
    let Some(samples) = attempt_samples(store, job_id, live, now, has_profile) else {
        return (None, None);
    };
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    let measured = fresh_attempt_cpu(&samples, live, now);
    let sampled = has_profile
        .then(|| load_usage_window(&samples, live, now))
        .flatten()
        .map(|(peak, complete)| (peak.max(measured.unwrap_or(0)), complete));
    (measured, sampled)
}

fn attempt_samples(
    store: &SqliteSampleStore,
    job_id: &str,
    live: &[String],
    now: u64,
    has_profile: bool,
) -> Option<Vec<Sample>> {
    if has_profile {
        // The quiet-ramp peak also counts sidecars that exited inside the window.
        return recent_samples(
            store,
            job_id,
            now,
            LOAD_SAMPLE_MAX_AGE_SECS + RAMP_QUIET_SECS,
        )
        .map(|(samples, _)| samples);
    }
    let end = i64::try_from(now).unwrap_or(i64::MAX);
    let start = end.saturating_sub(i64::from(LOAD_SAMPLE_MAX_AGE_SECS) * 1000);
    let mut samples = Vec::new();
    for container_id in live {
        let id = ContainerId {
            job_id: job_id.to_owned(),
            container_id: container_id.clone(),
        };
        samples.extend(store.read(&id, start, end).ok()?);
    }
    Some(samples)
}

fn fresh_attempt_cpu(samples: &[Sample], live: &[String], now: i64) -> Option<u64> {
    let max_age = i64::from(LOAD_SAMPLE_MAX_AGE_SECS) * 1000;
    let total = live.iter().try_fold(0.0, |total, id| {
        let last = samples
            .iter()
            .filter(|s| &s.container.container_id == id)
            .max_by_key(|s| s.ts_ms)?;
        (!last.final_sample
            && last.interval_ms != Some(0)
            && (0..=max_age).contains(&now.saturating_sub(last.ts_ms)))
        .then_some(total + last.cpu_usage)
    })?;
    Some(milli_cpus(total))
}

/// Peak CPU across overlapping sample intervals, including recently exited containers.
/// Each live container needs a fresh sample; a quiet ramp needs 60 seconds of common coverage.
pub(crate) fn load_usage_window(
    samples: &[Sample],
    live: &[String],
    now: i64,
) -> Option<(u64, bool)> {
    let max_age = i64::from(LOAD_SAMPLE_MAX_AGE_SECS) * 1000;
    let window = i64::from(RAMP_QUIET_SECS) * 1000;
    let mut by_container = BTreeMap::<&str, Vec<&Sample>>::new();
    for sample in samples.iter().filter(|s| s.interval_ms.unwrap_or(5000) > 0) {
        by_container
            .entry(&sample.container.container_id)
            .or_default()
            .push(sample);
    }
    if live.is_empty() {
        return None;
    }
    let (mut start, mut end) = (i64::MIN, now);
    for id in live {
        let samples = by_container.get_mut(id.as_str())?;
        samples.sort_unstable_by_key(|s| s.ts_ms);
        let last = samples.last()?;
        if last.final_sample || now.saturating_sub(last.ts_ms) > max_age {
            return None;
        }
        end = end.min(last.ts_ms);
        start = start.max(continuous_sample_start(samples, last.ts_ms));
    }
    let cutoff = end.saturating_sub(window);
    let recent: Vec<_> = samples
        .iter()
        .filter(|s| s.ts_ms > cutoff)
        .cloned()
        .map(|mut s| {
            let since_cutoff = u64::try_from(s.ts_ms.saturating_sub(cutoff)).unwrap_or(0);
            s.interval_ms = Some(s.interval_ms.unwrap_or(5000).min(since_cutoff));
            s
        })
        .collect();
    let peak = crate::run_figures::segments(&recent, cutoff, true)
        .into_iter()
        .map(|(cpu, _, _)| cpu)
        .reduce(f64::max)?;
    Some((milli_cpus(peak), start <= cutoff))
}

fn continuous_sample_start(samples: &[&Sample], mut start: i64) -> i64 {
    // A sample's nominal interval counts successful one-second reads. Allow time
    // spent collecting them, but less than one full missed sampler pass.
    const CADENCE_SLACK_MS: i64 = 750;
    for sample in samples.iter().rev() {
        if start.saturating_sub(sample.ts_ms) > CADENCE_SLACK_MS {
            break;
        }
        let interval = i64::try_from(sample.interval_ms.unwrap_or(5000)).unwrap_or(i64::MAX);
        start = start.min(sample.ts_ms.saturating_sub(interval));
    }
    start
}

/// Refresh the local ledger's running pool jobs before thaw and admission.
pub(crate) fn refresh_running<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let config = coordinator.state.ledger.config();
    if !config.admit_by_history.cpu {
        return;
    }
    let history = config.admit_by_history.clone();
    for id in coordinator.state.ledger.waiting_ids() {
        let Some(declared) = coordinator.state.ledger.waiting_declared_cpus(&id) else {
            continue;
        };
        let counted = coordinator
            .state
            .jobs
            .get(&id.to_string())
            .and_then(|job| {
                let key = job.waiting_figures_key()?;
                let store = coordinator.samples.as_ref()?.lock().ok()?;
                let figures = store
                    .last_figures(&key, history.cpu_history_attempts)
                    .ok()?;
                Some(measured_cpu(
                    &figures,
                    history.cpu_percentile,
                    declared,
                    history.cpu_min_attempts,
                ))
            })
            .unwrap_or(u64::from(declared) * 1000);
        coordinator.state.ledger.observe_counted_cpu(&id, counted);
        refresh_profile(coordinator, &id, declared, now, false);
    }
    let running: Vec<_> = coordinator
        .state
        .ledger
        .running()
        .iter()
        .chain(coordinator.state.ledger.frozen())
        .filter_map(|admission| {
            admission
                .tests_pool
                .as_ref()
                .map(|share| (admission.id.clone(), share.cpus))
        })
        .collect();
    for (id, declared) in running {
        let counted = coordinator
            .state
            .jobs
            .get(&id.to_string())
            .and_then(|job| {
                let store = coordinator.samples.as_ref()?.lock().ok()?;
                let measured = if let Some(key) = job.figures_key() {
                    let figures = store
                        .last_figures(&key, history.cpu_history_attempts)
                        .ok()?;
                    measured_cpu(
                        &figures,
                        history.cpu_percentile,
                        declared,
                        history.cpu_min_attempts,
                    )
                } else {
                    u64::from(declared) * 1000
                };
                let (samples, from) =
                    recent_samples(&*store, &job.id, now, history.cpu_live_window_secs)?;
                let live = crate::run_figures::live_cpu_peak(&samples, from).map_or(0, milli_cpus);
                Some(measured.max(live).min(u64::from(declared) * 1000))
            })
            .unwrap_or(u64::from(declared) * 1000);
        coordinator.state.ledger.observe_counted_cpu(&id, counted);
        refresh_profile(coordinator, &id, declared, now, true);
    }
}
