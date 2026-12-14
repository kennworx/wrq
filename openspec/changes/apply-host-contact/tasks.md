## 1. Apply the host-contact state machine (issue #161)

- [x] 1.1 Failing tests with a fake runner: silent host marked down, queued jobs placed elsewhere,
  lost contact then `host lost`, a returning host settles a job, a pinned TLA run waits.
- [x] 1.2 Feed answers and ticks into the pool; apply its decisions to the running jobs.
- [x] 1.3 Carry the contact state and the grace left on the job record.
- [x] 1.4 Run clippy, the gate, formatting and strict OpenSpec validation; self-review.
