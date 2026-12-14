//! Exit facts shared by container waiters and the runner.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

/// The first exit reported for a container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitNote {
    /// Docker container identity this note describes.
    pub container_id: String,
    /// Milliseconds since the Unix epoch when the exit was noted.
    pub exit_ms: u64,
    /// Exit status, when the waiter obtained one.
    pub code: Option<i64>,
}

/// The facts needed to decide whether a note can accelerate a poll.
#[derive(Clone, Copy)]
pub struct AttemptView<'a> {
    /// Container identities registered for this attempt.
    pub containers: &'a [&'a str],
    /// Whether the noted container is still registered.
    pub registered: bool,
    /// Whether a poll task is already in flight.
    pub poll_in_flight: bool,
    /// Whether cancellation takes precedence.
    pub cancel_pending: bool,
}

/// Why the ordinary poll path is required.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// There is no exit note.
    NoNote,
    /// The attempt has multiple registered containers.
    Sidecars,
    /// An existing poll must finish first.
    PollInFlight,
    /// Cancellation takes precedence.
    CancelPending,
    /// The noted container is no longer registered.
    ContainerGone,
    /// The note identifies another container.
    NoteStale,
}

/// The poll path selected for an exit note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastSettle {
    /// A note can make the poll due immediately.
    FromNote,
    /// Use the ordinary round.
    UseRound(Reason),
}

/// Decide from a snapshot, without performing any I/O.
#[must_use]
pub fn fast_settle_decision(view: &AttemptView<'_>, note: Option<&ExitNote>) -> FastSettle {
    let Some(note) = note else {
        return FastSettle::UseRound(Reason::NoNote);
    };
    let reason = if view.poll_in_flight {
        Some(Reason::PollInFlight)
    } else if view.cancel_pending {
        Some(Reason::CancelPending)
    } else if !view.registered || view.containers.is_empty() {
        Some(Reason::ContainerGone)
    } else if view.containers.len() > 1 {
        Some(Reason::Sidecars)
    } else if view
        .containers
        .first()
        .is_none_or(|id| *id != note.container_id)
    {
        Some(Reason::NoteStale)
    } else {
        None
    };
    reason.map_or(FastSettle::FromNote, FastSettle::UseRound)
}

/// First exit facts keyed by container identity.
#[derive(Default)]
pub struct ExitNotes(Mutex<HashMap<String, ExitNote>>);

impl ExitNotes {
    /// Record the first exit for an identity, leaving an existing note unchanged.
    pub fn note(&self, id: &str, code: Option<i64>) {
        let mut notes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        notes.entry(id.into()).or_insert_with(|| ExitNote {
            container_id: id.into(),
            exit_ms: crate::runner::now(),
            code,
        });
    }

    /// Read an exit without consuming it.
    #[must_use]
    pub fn peek(&self, id: &str) -> Option<ExitNote> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Remove and return an exit.
    pub fn take(&self, id: &str) -> Option<ExitNote> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }
}
