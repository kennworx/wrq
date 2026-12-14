## 1. Stop drain

- [x] `Runner::note_runner_stop` records the marker on a running attempt; `decide` ends a marked attempt whose containers are gone `error: interrupted by a runner stop`, and a poll that finds them alive clears it.
- [x] The service drains on shutdown within a time budget, marks the running jobs and saves the ledger before it exits.
- [x] Tests: the drain, a stale lock and socket, the ledger after a kill, the decision, and Docker tests of SIGTERM with a running job (siblings survive; containers gone ends interrupted).
- [x] The operator guide says what a stop does.
