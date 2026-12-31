//! Independent Docker observations, published without holding the snapshot lock during I/O.

use crate::docker::{self, Docker};
use std::{
    sync::{Arc, Condvar, Mutex, PoisonError, Weak},
    time::Duration,
};
use wrq_core::UnixMillis;

/// An inspected container in an observation.
#[derive(Clone, Debug)]
pub struct ContainerView(pub(crate) docker::Container);

impl ContainerView {
    /// Docker's full container id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.0.id
    }
}

/// One immutable read of this runner's containers. Times are milliseconds from the clock.
#[derive(Clone, Debug)]
pub struct Observation {
    /// The last successful inspection.
    pub containers: Vec<ContainerView>,
    /// When that inspection completed, or zero before the first success.
    pub taken_at: u64,
    /// The most recent read failed, or no read has succeeded yet.
    pub stale: bool,
}

impl Observation {
    /// Time elapsed since the last successful read, saturating on a backwards clock.
    #[must_use]
    pub fn age(&self, now: u64) -> Duration {
        UnixMillis::from_millis(now)
            .saturating_duration_since(UnixMillis::from_millis(self.taken_at))
    }
}

struct Signal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

struct Shared {
    current: Mutex<Arc<Observation>>,
    signal: Arc<Signal>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        *self
            .signal
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        self.signal.wake.notify_one();
    }
}

/// A reader of the latest published observation. Dropping the last handle stops its thread.
#[derive(Clone)]
pub struct ObservationHandle(Arc<Shared>);

impl ObservationHandle {
    /// Clone the current immutable snapshot; no Docker operation holds this lock.
    #[must_use]
    pub fn latest(&self) -> Arc<Observation> {
        Arc::clone(
            &self
                .0
                .current
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

/// Starts an independent observation thread.
pub struct ObservationThread;

impl ObservationThread {
    /// Start reading immediately, then at most once per cadence. The injected clock returns
    /// Unix milliseconds for both the snapshot stamp and the elapsed part of the cadence;
    /// the injected Docker read lists and inspects the runner's containers.
    pub fn spawn(
        mut docker: impl FnMut() -> Result<Vec<ContainerView>, String> + Send + 'static,
        clock: impl Fn() -> u64 + Send + 'static,
        cadence: Duration,
    ) -> ObservationHandle {
        let signal = Arc::new(Signal {
            stopped: Mutex::new(false),
            wake: Condvar::new(),
        });
        let shared = Arc::new(Shared {
            current: Mutex::new(Arc::new(Observation {
                containers: Vec::new(),
                taken_at: 0,
                stale: true,
            })),
            signal: Arc::clone(&signal),
        });
        let weak = Arc::downgrade(&shared);
        let clock = move || UnixMillis::from_millis(clock());
        crate::spawn_named("docker-observe", move || loop {
            let started = clock();
            let result = docker();
            if !publish(&weak, result, &clock) {
                break;
            }
            let elapsed = clock().saturating_duration_since(started);
            let stopped = signal
                .stopped
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (stopped, _) = signal
                .wake
                .wait_timeout_while(stopped, cadence.saturating_sub(elapsed), |stopped| {
                    !*stopped
                })
                .unwrap_or_else(PoisonError::into_inner);
            if *stopped {
                break;
            }
        });
        ObservationHandle(shared)
    }
}

fn publish(
    weak: &Weak<Shared>,
    result: Result<Vec<ContainerView>, String>,
    clock: &impl Fn() -> UnixMillis,
) -> bool {
    let Some(shared) = weak.upgrade() else {
        return false;
    };
    let previous = Arc::clone(
        &shared
            .current
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let next = match result {
        Ok(containers) => Observation {
            containers,
            taken_at: clock().as_millis(),
            stale: false,
        },
        Err(_) => Observation {
            containers: previous.containers.clone(),
            taken_at: previous.taken_at,
            stale: true,
        },
    };
    let next = Arc::new(next);
    let old = std::mem::replace(
        &mut *shared
            .current
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
        next,
    );
    drop(old);
    true
}

/// Read and inspect all containers labelled for one runner.
pub fn local_observation(instance: &str) -> Result<Vec<ContainerView>, String> {
    let ids = docker::Local
        .list_runner("container", instance, None)
        .map_err(|error| error.to_string())?;
    docker::inspect(&ids)
        .map(|containers| containers.into_iter().map(ContainerView).collect())
        .map_err(|error| error.to_string())
}
