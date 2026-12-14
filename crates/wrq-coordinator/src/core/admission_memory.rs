//! Memory figures used for admission by history, in MiB. The history count, the minimum number of
//! attempts and the live window are the CPU settings of `admit_by_history`.
use crate::admission_cpu::recent_samples;
use crate::run_figures::RunFigures;
use crate::sample_store::SampleStore;
use crate::{Coordinator, Store};

const MIB: u64 = 1024 * 1024;

/// The largest memory peak of the eligible attempts plus 10%, at most the quota; the quota with
/// fewer than `minimum` attempts. Only figures whose peak sums the job's containers count, as the
/// older ones may undercount a job with a sidecar; until `minimum` newer ones are among the
/// attempts read, the quota stands.
pub(crate) fn measured_memory(figures: &[RunFigures], quota_mib: u64, minimum: u32) -> u64 {
    let trusted: Vec<_> = figures
        .iter()
        .filter(|figure| figure.memory_summed)
        .collect();
    if trusted.len() < usize::try_from(minimum).unwrap_or(usize::MAX) {
        return quota_mib;
    }
    let peak = trusted
        .iter()
        .map(|figure| figure.memory_peak)
        .max()
        .unwrap_or(0)
        .div_ceil(MIB);
    peak.saturating_add(peak.div_ceil(10)).min(quota_mib)
}

/// Refresh the local ledger's counted memory of the waiting container jobs and of the running
/// ones in the tests pool before admission.
pub(crate) fn refresh_memory<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let config = coordinator.state.ledger.config();
    if !config.admit_by_history.memory || config.tests_pool().is_none() {
        return;
    }
    let history = config.admit_by_history.clone();
    for id in coordinator.state.ledger.waiting_ids() {
        let Some(quota) = coordinator.state.ledger.waiting_declared_memory_mib(&id) else {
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
                Some(measured_memory(&figures, quota, history.cpu_min_attempts))
            })
            .unwrap_or(quota);
        coordinator
            .state
            .ledger
            .observe_counted_memory(&id, counted);
    }
    let running: Vec<_> = coordinator
        .state
        .ledger
        .running()
        .iter()
        .chain(coordinator.state.ledger.frozen())
        .filter(|admission| admission.tests_pool.is_some())
        .map(|admission| (admission.id.clone(), admission.memory_mib))
        .collect();
    for (id, quota) in running {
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
                    measured_memory(&figures, quota, history.cpu_min_attempts)
                } else {
                    quota
                };
                let (samples, from) =
                    recent_samples(&*store, &job.id, now, history.cpu_live_window_secs)?;
                let live = crate::run_figures::live_memory_peak(&samples, from)
                    .map_or(0, |bytes| bytes.div_ceil(MIB));
                Some(measured.max(live).min(quota))
            })
            .unwrap_or(quota);
        coordinator
            .state
            .ledger
            .observe_counted_memory(&id, counted);
    }
}

/// Refresh each pool host ledger's counted memory for waiting and running pool jobs.
pub(crate) fn refresh_pool_memory<S: Store>(coordinator: &mut Coordinator<S>, now: u64) {
    let Some(pool) = &mut coordinator.state.pool else {
        return;
    };
    let waiting: Vec<_> = pool
        .waiting_requests()
        .filter_map(|r| {
            (r.kind == wrq_core::JobKind::Container).then_some((r.id.clone(), r.memory_mib?))
        })
        .collect();
    let store = coordinator.samples.as_ref().and_then(|s| s.lock().ok());
    for host in pool.hosts.values_mut().filter(|host| {
        let config = host.ledger.config();
        config.admit_by_history.memory && config.tests_pool().is_some()
    }) {
        let history = host.ledger.config().admit_by_history.clone();
        for (id, quota) in &waiting {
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
                    Some(measured_memory(&figures, *quota, history.cpu_min_attempts))
                })
                .unwrap_or(*quota);
            host.ledger.observe_counted_memory(id, counted);
        }
        let running: Vec<_> = host
            .ledger
            .running()
            .iter()
            .chain(host.ledger.frozen())
            .filter(|admission| admission.tests_pool.is_some())
            .map(|admission| (admission.id.clone(), admission.memory_mib))
            .collect();
        for (id, quota) in running {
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
                        measured_memory(&figures, quota, history.cpu_min_attempts)
                    } else {
                        quota
                    };
                    let (samples, from) =
                        recent_samples(store, &job.id, now, history.cpu_live_window_secs)?;
                    let live = crate::run_figures::live_memory_peak(&samples, from)
                        .map_or(0, |bytes| bytes.div_ceil(MIB));
                    Some(measured.max(live).min(quota))
                })
                .unwrap_or(quota);
            host.ledger.observe_counted_memory(&id, counted);
        }
    }
}
