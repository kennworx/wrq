//! Independent container exit waits, cancelled and cleaned up before a runner stops.
//!
//! Each wait runs as a lightweight async task (`POST /containers/{id}/wait`) on
//! `wrq-io` through the active [`ContainerEngine`] with zero subprocesses and
//! zero extra OS threads.

use crate::{engine::container_engine::ContainerEngine, ExitNotes};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
        Arc, Mutex, PoisonError,
    },
};

type Waiter = tokio::task::JoinHandle<()>;

#[derive(Default)]
pub(crate) struct Waiters {
    pub(crate) notes: Arc<ExitNotes>,
    pub(crate) pending: Arc<AtomicBool>,
    wake: Mutex<Option<Sender<()>>>,
    engine: Mutex<Option<Arc<dyn ContainerEngine>>>,
    jobs: Mutex<HashMap<(String, String), Option<Waiter>>>,
}

impl Drop for Waiters {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Waiters {
    pub(crate) fn set_wake(&self, wake: Sender<()>) {
        *self.wake.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
    }

    pub(crate) fn wake_service(&self) {
        if let Some(wake) = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            let _sent = wake.send(());
        }
    }

    #[cfg(test)]
    pub(crate) fn set_engine(&self, engine: Arc<dyn ContainerEngine>) {
        *self.engine.lock().unwrap_or_else(PoisonError::into_inner) = Some(engine);
    }

    pub(crate) fn start(&self, job: &str, container: &str) {
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(wake) = wake else { return };
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let key = (job.to_owned(), container.to_owned());
        if jobs.contains_key(&key) {
            return;
        }
        jobs.insert(key.clone(), None);
        let notes = Arc::clone(&self.notes);
        let pending = Arc::clone(&self.pending);
        let id = job.to_owned();
        let container_owned = container.to_owned();

        let engine: Option<Arc<dyn ContainerEngine>> = self
            .engine
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .or_else(crate::engine::container_engine::active_engine);

        let Some(engine) = engine else {
            eprintln!("wrq: wait {container_owned}: no container engine socket available");
            return;
        };
        let fut = engine.wait_container(&container_owned);
        let task = crate::io_runtime().spawn(async move {
            match fut.await {
                Ok(code) => {
                    crate::runner::phase_mark(&id, "wait_returned", crate::clock::now_unix());
                    notes.note(&container_owned, Some(code));
                    crate::runner::phase_mark(&id, "exit_noted", crate::clock::now_unix());
                    pending.store(true, Ordering::Release);
                    let _sent = wake.send(());
                }
                Err(error) => eprintln!("wrq: wait {container_owned}: {error}"),
            }
        });
        jobs.insert(key, Some(task));
    }

    pub(crate) fn note_for_poll(&self, job: &str) -> Option<crate::ExitNote> {
        let jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let containers: Vec<&str> = jobs
            .keys()
            .filter(|(id, _)| id == job)
            .map(|(_, container)| container.as_str())
            .collect();
        let note = containers.iter().find_map(|id| self.notes.peek(id));
        let view = crate::AttemptView {
            containers: &containers,
            registered: true,
            poll_in_flight: false,
            cancel_pending: false,
        };
        (crate::fast_settle_decision(&view, note.as_ref()) == crate::FastSettle::FromNote)
            .then_some(note)
            .flatten()
    }

    #[cfg(test)]
    pub(crate) fn is_finished(&self, job: &str, container: &str) -> bool {
        self.jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(job.to_owned(), container.to_owned()))
            .is_some_and(|waiter| {
                waiter
                    .as_ref()
                    .is_none_or(tokio::task::JoinHandle::is_finished)
            })
    }

    pub(crate) fn finish(&self, job: &str) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        let keys: Vec<_> = jobs.keys().filter(|(id, _)| id == job).cloned().collect();
        let waiters: Vec<_> = keys
            .iter()
            .filter_map(|key| jobs.remove(key).flatten())
            .collect();
        drop(jobs);
        Self::join(waiters);
        for (_, container) in keys {
            self.notes.take(&container);
        }
    }

    pub(crate) fn shutdown(&self) {
        let waiters: Vec<_> = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .filter_map(|(_, waiter)| waiter)
            .collect();
        Self::join(waiters);
    }

    fn join(waiters: Vec<Waiter>) {
        for task in waiters {
            task.abort();
        }
    }
}
