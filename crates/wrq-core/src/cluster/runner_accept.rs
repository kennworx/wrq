//! Sans-IO accept, concurrency backpressure, and drain state machine for `runner.sock`.
//!
//! Tracks in-flight request count, concurrency limit, listener open state, and shutdown
//! drain without performing any socket or runtime I/O.

/// Input events for [`RunnerAcceptState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptEvent {
    /// A new connection is ready on `runner.sock`.
    ConnectionArrived,
    /// One previously dispatched request finished (or unwound).
    RequestFinished,
    /// Runner shutdown or restart was requested.
    StopRequested,
}

/// Pure decisions returned by [`RunnerAcceptState::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptAction {
    /// Dispatch the arrived connection immediately onto a blocking task.
    Dispatch,
    /// Do not dispatch because concurrency is at the limit or shutdown started.
    Defer,
    /// Close the listening socket immediately and wait for in-flight requests to drain.
    CloseListener,
    /// The listener is closed and all in-flight requests have finished.
    Drained,
    /// Keep running with no extra side effect.
    Continue,
}

/// Sans-IO state machine governing `runner.sock` accept concurrency and shutdown drain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerAcceptState {
    limit: usize,
    in_flight: usize,
    stopping: bool,
    listener_open: bool,
}

impl RunnerAcceptState {
    /// Create an open accept state with a maximum of `limit` concurrent requests.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            in_flight: 0,
            stopping: false,
            listener_open: true,
        }
    }

    /// Whether the async shell should poll the listener for another connection right now.
    #[must_use]
    pub const fn can_accept(&self) -> bool {
        !self.stopping && self.listener_open && self.in_flight < self.limit
    }

    /// Whether shutdown has closed the listener and every in-flight request has finished.
    #[must_use]
    pub const fn is_drained(&self) -> bool {
        !self.listener_open && self.in_flight == 0
    }

    /// Whether shutdown has been requested.
    #[must_use]
    pub const fn stopping(&self) -> bool {
        self.stopping
    }

    /// Whether the listener is still open.
    #[must_use]
    pub const fn listener_open(&self) -> bool {
        self.listener_open
    }

    /// Number of currently executing requests.
    #[must_use]
    pub const fn in_flight(&self) -> usize {
        self.in_flight
    }

    /// Advance the state machine by one event and return the required shell action.
    pub fn step(&mut self, event: AcceptEvent) -> AcceptAction {
        match event {
            AcceptEvent::ConnectionArrived => {
                if self.can_accept() {
                    self.in_flight += 1;
                    AcceptAction::Dispatch
                } else {
                    AcceptAction::Defer
                }
            }
            AcceptEvent::RequestFinished => {
                self.in_flight = self.in_flight.saturating_sub(1);
                if self.is_drained() {
                    AcceptAction::Drained
                } else {
                    AcceptAction::Continue
                }
            }
            AcceptEvent::StopRequested => {
                self.stopping = true;
                let was_open = std::mem::replace(&mut self.listener_open, false);
                if self.is_drained() {
                    AcceptAction::Drained
                } else if was_open {
                    AcceptAction::CloseListener
                } else {
                    AcceptAction::Continue
                }
            }
        }
    }
}
