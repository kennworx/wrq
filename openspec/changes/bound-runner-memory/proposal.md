## Why

Issue #455: the runner's own memory grew by about 200 MB an hour while it was nearly idle (1.4 GiB resident, 2.1 GiB
peak, with 1,427 attempt directories of 569 MB on disk). Measured on the fake Docker: its maintenance pass read every
attempt directory, log included, into one list, so each pass held the memory of all of them; the ledger and the
page's snapshot of it grew with every ended job; and the job list opened every ended job's attempt file on each poll.

## What Changes

- A maintenance pass polls and reads one attempt at a time and keeps only what the sweep and the retention decide by.
- The ledger keeps the newest 500 ended container jobs and drops the older at the next save and at a start. An ended
  TLA or Quint job is never dropped.
- An ended job's log lines are counted once, as it ends (and at a start that finds an ended job without), and the job
  list shows that count without opening the attempt's file.
- A submission's archive is read as a stream, once to check it and once to unpack it, never expanded whole in memory.
- The runner image sets `MALLOC_ARENA_MAX=2`.

## Capabilities

### Modified Capabilities
- `coordinator-api`: the ledger's ended container jobs are bounded; the job list reads no attempt file of an ended job.
- `container-runner`: a maintenance pass holds one attempt's output at a time.

## Impact

`crates/wrq-runner` (`retention.rs`, `model.rs`), `crates/wrq-coordinator` (`model.rs`, `coordinator.rs`, `http.rs`,
`http_logs.rs`, `archive.rs`, `submit.rs`), `docker/runner.Dockerfile`, `docs/pve-operator.md`.

## Non-goals

Moving the ended jobs out of the ledger into the store, so that none is dropped; every poll still reads and saves the
whole attempt file of a running job; the pool's forwarding of an archive (`pool_service.rs`) still reads it whole.
