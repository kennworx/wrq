//! Reconcile runner inventory on change, with a bounded idle interval. A hint
//! invalidates the snapshot but never answers a contact or placement check.

use super::{
    needs_scheduling, poll_retired_placements, refresh_retention, retention, Arc, AtomicBool,
    Duration, Instant, Manager, Ordering, Result, RunnerClient, RunnerRequest, Runners, Store,
    Task, Tasks, INVENTORY_INTERVAL, LOAD_INTERVAL,
};
use wrq_runner::clock::std_instant;

pub(crate) struct Inventory {
    changed: Arc<AtomicBool>,
    sent: Instant,
    // Only a successful reply to a request with no protected keys can be reused.
    pub(super) reusable: bool,
    // Do not place new work against a snapshot kept beyond the active interval.
    pub(super) deferred: bool,
}

fn request<S: Store>(
    coordinator: &mut Manager<S>,
    host: &str,
    remote: &Arc<dyn RunnerClient>,
    now: Instant,
) -> Task {
    coordinator.model_info_contact.remove(host);
    let mut request = RunnerRequest::new("runner-info", "");
    request.sweep_build_keys = coordinator.image_checks.protected();
    if let Some(changed) = remote.inventory_changes() {
        changed.store(false, Ordering::Release);
        let deferred = coordinator
            .inventory
            .get(host)
            .is_some_and(|info| info.deferred);
        coordinator.inventory.insert(
            host.into(),
            Inventory {
                changed,
                sent: now,
                reusable: request
                    .sweep_build_keys
                    .as_ref()
                    .is_some_and(std::collections::BTreeSet::is_empty),
                deferred,
            },
        );
    } else if let Some(info) = coordinator.inventory.get_mut(host) {
        // A disconnect does not make an overdue snapshot safe for placement.
        // Keep the hold until the runner answers a fresh inventory request.
        if info.deferred {
            info.reusable = false;
            info.changed.store(false, Ordering::Release);
        } else {
            coordinator.inventory.remove(host);
        }
    }
    let remote = remote.clone();
    Task::periodic(coordinator.background_wake.clone(), move || {
        remote.call(&request)
    })
}

pub(super) fn check_changes<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) {
    if coordinator.inventory.is_empty() {
        return;
    }
    let now = std_instant();
    let active = needs_scheduling(coordinator);
    for (host, remote) in remotes {
        let Some(info) = coordinator.inventory.get(host) else {
            continue;
        };
        // Coalesce bursts. Do not consume a hint while a previous call is in flight.
        let resume = active && info.deferred && info.reusable;
        let notified = info.changed.load(Ordering::Acquire)
            && now.saturating_duration_since(info.sent) >= LOAD_INTERVAL;
        if !resume && !notified {
            continue;
        }
        tasks
            .entry(format!("@{host}"))
            .or_insert_with(|| request(coordinator, host, remote, now));
    }
}

fn defer<S: Store>(
    coordinator: &mut Manager<S>,
    host: &str,
    remote: &Arc<dyn RunnerClient>,
    now: Instant,
) -> bool {
    let Some(info) = coordinator.inventory.get_mut(host) else {
        return false;
    };
    let Some(entry) = coordinator
        .state
        .pool
        .as_ref()
        .and_then(|pool| pool.hosts.get(host))
    else {
        return false;
    };
    let limit = (entry.ledger.config().contact.silent_after / 2).min(Duration::from_secs(15));
    // Round down to a whole check, leaving time for a retry before silence.
    if !info.reusable
        || !entry.available
        || !coordinator.model_runners.contains_key(host)
        || info.changed.load(Ordering::Acquire)
        || now.saturating_duration_since(info.sent).as_secs() + INVENTORY_INTERVAL.as_secs()
            > limit.as_secs()
        || !remote
            .inventory_changes()
            .is_some_and(|current| Arc::ptr_eq(&current, &info.changed))
    {
        return false;
    }
    info.deferred = true;
    true
}

pub(crate) fn refresh<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) -> Result<()> {
    coordinator
        .inventory
        .retain(|name, _| remotes.contains_key(name));
    // History refresh also runs without a placement pool.
    let idle = coordinator.state.pool.is_some()
        && !needs_scheduling(coordinator)
        && coordinator.image_checks.idle();
    retention::prepare(coordinator, remotes, idle);
    let mut complete = idle;
    let mut disconnected = std::collections::BTreeSet::new();
    let now = std_instant();
    for (host, remote) in remotes {
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(format!("@{host}")) {
            if !idle || !defer(coordinator, host, remote, now) {
                entry.insert(request(coordinator, host, remote, now));
            }
        }
        // Keep the inventory contact check above, but resend retention only after reconnect.
        if remote.disconnected() {
            disconnected.insert(host.as_str());
            coordinator.last_retention.remove(host);
            complete = false;
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(format!("${host}")) {
            if let Some(request) = retention::snapshot_due(coordinator, host, now) {
                let remote = remote.clone();
                entry.insert(Task::periodic(
                    coordinator.background_wake.clone(),
                    move || remote.call(&request),
                ));
            }
        } else {
            // This host's in-flight snapshot may predate the current jobs.
            complete = false;
        }
    }
    refresh_retention(coordinator, remotes, tasks, complete, &disconnected);
    poll_retired_placements(coordinator, remotes, tasks);
    coordinator.retain_archives_at(idle.then_some(now), std::time::SystemTime::now())
}
