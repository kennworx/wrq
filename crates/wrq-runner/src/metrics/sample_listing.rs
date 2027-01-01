//! Listing and path discovery can block independently of the sampler's own cadence.
//! A promptly completed empty listing permits a short pause between reconciliations.

use super::{docker, Groups, Sampler};
use crate::runner::Result;
use std::{
    path::Path,
    sync::{mpsc, Arc, OnceLock},
    time::{Duration, Instant},
};
use wrq_core::UnixMillis;

/// Healthy listings usually complete in this window. It bounds the pass's wait, not Docker's.
const LISTING_WAIT: Duration = Duration::from_millis(250);

/// Keep discovering containers that have no corresponding launch or poll in this process.
const IDLE_RECONCILE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
pub(super) struct PassTrace(UnixMillis);

impl PassTrace {
    pub(super) fn start() -> Self {
        let trace = Self(crate::clock::now_unix());
        trace.event(format_args!("start"));
        trace
    }

    pub(super) fn event(self, detail: std::fmt::Arguments<'_>) {
        log(format_args!(
            "wrq: sampler pass={} {detail}",
            self.0.as_millis()
        ));
    }
}

pub(super) fn log(detail: std::fmt::Arguments<'_>) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        std::env::var("WRQ_TRACE_SAMPLING")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    });
    if enabled {
        eprintln!("{detail}");
    }
}

#[derive(Default)]
pub(super) struct Listing {
    in_flight: Option<mpsc::Receiver<Result<Inventory>>>,
    last: Arc<[docker::RunningJob]>,
    idle_since: Option<Instant>,
}

struct Inventory {
    jobs: Vec<docker::RunningJob>,
    groups: Groups,
    pressure: (Option<u64>, Instant, UnixMillis),
}

pub(super) enum InventoryState {
    Fresh(Option<crate::cpu_pressure::HostInterval>),
    Waiting,
    Failed,
}

impl Listing {
    pub(super) fn can_wait(&self, stall_after: Duration) -> bool {
        let Some(since) = self.idle_since else {
            return false;
        };
        let interval = if stall_after.is_zero() {
            IDLE_RECONCILE
        } else {
            IDLE_RECONCILE.min(stall_after / 2)
        };
        crate::clock::std_instant().saturating_duration_since(since) < interval
    }

    pub(super) fn refresh(
        &mut self,
        instance: &str,
        sampler: &Arc<dyn Sampler>,
        groups: &mut Groups,
        clock: &mut crate::cpu_pressure::HostClock,
        trace: PassTrace,
    ) -> (Arc<[docker::RunningJob]>, InventoryState) {
        // Never defer retries after a failure, a timeout or a result from an earlier pass.
        self.idle_since = None;
        let started = self.in_flight.is_none().then(crate::clock::std_instant);
        let receive = self.in_flight.get_or_insert_with(|| {
            fetch(
                instance.to_owned(),
                Arc::clone(sampler),
                groups.clone(),
                trace,
            )
        });
        let state = match receive.recv_timeout(LISTING_WAIT) {
            Ok(Ok(inventory)) => {
                self.in_flight = None;
                self.last = inventory.jobs.into();
                if self.last.is_empty() {
                    self.idle_since = started;
                }
                *groups = inventory.groups;
                let (total, instant, at) = inventory.pressure;
                InventoryState::Fresh(clock.observe(total, instant, at))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                trace.event(format_args!(
                    "inventory pending; using {} cached containers",
                    self.last.len()
                ));
                InventoryState::Waiting
            }
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.in_flight = None;
                trace.event(format_args!(
                    "inventory failed; using {} cached containers",
                    self.last.len()
                ));
                InventoryState::Failed
            }
        };
        (Arc::clone(&self.last), state)
    }
}

fn fetch(
    instance: String,
    sampler: Arc<dyn Sampler>,
    mut groups: Groups,
    trace: PassTrace,
) -> mpsc::Receiver<Result<Inventory>> {
    let (send, receive) = mpsc::channel();
    crate::spawn_named("sample-inventory", move || {
        let started = Instant::now();
        trace.event(format_args!("listing start"));
        let jobs = docker::running_jobs(&instance);
        let elapsed = started.elapsed().as_millis();
        if let Err(error) = &jobs {
            trace.event(format_args!("listing failed elapsed_ms={elapsed}: {error}"));
        } else {
            trace.event(format_args!("listing ok elapsed_ms={elapsed}"));
        }
        let inventory = jobs.map(|jobs| {
            let started = Instant::now();
            trace.event(format_args!("discovery start"));
            let ids = jobs
                .iter()
                .map(|container| container.id.clone())
                .collect::<Vec<_>>();
            sampler.discover(&ids, &mut groups);
            trace.event(format_args!(
                "discovery end elapsed_ms={}",
                started.elapsed().as_millis()
            ));
            let total = crate::cpu_pressure::total(Path::new("/proc"));
            Inventory {
                jobs,
                groups,
                pressure: (total, Instant::now(), crate::clock::now_unix()),
            }
        });
        drop(send.send(inventory));
    });
    receive
}
